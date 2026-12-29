//! The GitHub implementation of [`Provider`], built over the GitHub REST and
//! Git Data APIs.
//!
//! Every request carries the standard GitHub REST headers (an explicit API
//! version, the `+json` media type and a `User-Agent`) plus a bearer token
//! when one is configured; [`GitHubProvider`] just carries whatever
//! `Option<String>` it is handed, and stays agnostic of where that token
//! came from. [`auth`] owns getting one (the OAuth device flow, or
//! validating a pasted-in personal access token) and [`crate::token`] owns
//! keeping it between runs.
//!
//! **Compare pagination.** GitHub's own documentation for the compare
//! endpoint says the changed-file list is only ever returned on the first
//! page of a paginated comparison, and is capped at 300 files regardless of
//! paging (paging there walks the *commit* list, not the file list). Older
//! API behavior, other GitHub-compatible forges and any future change could
//! still spread files across pages, so [`GitHubProvider::compare`] follows
//! `page` for as long as a page comes back full; in the documented case that
//! costs at most one harmless extra request, and it is the shape covered by
//! the pagination test in `tests/it/github_client.rs`.

pub mod app;
pub mod app_store;
pub mod auth;
mod types;

use std::ops::Range;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use crystalline_core::metrics;
use crystalline_core::time::{self, Stamp};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Method, Response, StatusCode};
use serde::de::DeserializeOwned;
use tokio::time::Instant;

use crate::error::{GitHubAnswer, RemoteError};
use crate::github::app::{CommitIdentities, CommitIdentity};
use crate::provider::{
    ChangeKind, CompareResult, Feedback, FileCommit, HeadProbe, OpenProposalRef, OriginSpec,
    ProposalHandle, ProposalRequest, ProposalState, Provider, StackInfo, StackMember, TreeContent,
    TreeWrite, UpstreamChange,
};
use types::{
    BlobResponse, CloseProposalRequest, CommitListItem, CommitResponse, CompareFile,
    CompareResponse, CreateBlobRequest, CreateCommitRequest, CreateProposalRequest,
    CreateProposalResponse, CreateRefRequest, CreateTreeRequest, CurrentUserResponse, ErrorBody,
    GitActor, IssueCommentResponse, OpenProposalListItem, ProposalStateResponse, RefResponse,
    RepoResponse, ReviewCommentResponse, ReviewResponse, ShaResponse, StackResponse,
    StackWriteRequest, TreeEntryRequest, UpdateProposalRequest, UpdateRefRequest,
};

/// What a single URL path segment or query value keeps unencoded: the
/// alphanumerics and the RFC 3986 unreserved marks `- . _ ~`. Everything
/// else, `/`, `&`, `?`, `#` and spaces included, is percent-encoded.
const URL_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// The default GitHub REST API base url.
const DEFAULT_API_URL: &str = "https://api.github.com";

/// The API version pinned in every request's `X-GitHub-Api-Version` header.
const API_VERSION: &str = "2022-11-28";

/// How many entries this client asks for per page on every paginated list it
/// walks: the compare endpoint's changed files, the open-proposal list and
/// each of the three feedback channels. 100 is GitHub's documented maximum.
const COMPARE_PER_PAGE: usize = 100;

/// The documented cap on how many changed files the compare endpoint reports
/// for one comparison. Reaching it means there may be more files than shown;
/// callers fall back to a tarball diff against the base snapshot.
const COMPARE_FILES_CAP: usize = 300;

/// The most entries one `POST git/trees` call carries. A tree write with
/// more is sent in batches, each built on the tree the one before returned.
pub const TREE_BATCH_ENTRIES: usize = 1000;

/// The most bytes of inline text one `POST git/trees` call carries, counted
/// as the text appears in the JSON body. A single text larger than this goes
/// as a blob upload instead.
pub const TREE_BATCH_BYTES: usize = 4 * 1024 * 1024;

/// How many attempts a stack write makes in total. GitHub answers 409 while
/// the stack is being modified elsewhere, which is a race rather than a
/// refusal, so the write is retried a bounded number of times before the
/// conflict is handed to the caller.
const STACK_WRITE_ATTEMPTS: usize = 3;

/// How long to wait before each retry of a conflicted stack write, one entry
/// per retry, so `STACK_WRITE_ATTEMPTS` attempts wait at most 750ms in total.
const STACK_WRITE_BACKOFF: [Duration; STACK_WRITE_ATTEMPTS - 1] =
    [Duration::from_millis(250), Duration::from_millis(500)];

/// The per-request timeout. Generous enough for a large tarball download,
/// short enough that a stalled connection is reported as
/// [`RemoteError::Offline`] rather than hanging forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// The HTTP client type [`GitHubProvider::with_client`] takes, named here so
/// a caller holding one needs no direct dependency on the HTTP crate.
pub type HttpClient = reqwest::Client;

/// A [`Provider`] backed by the GitHub REST and Git Data APIs over HTTP.
pub struct GitHubProvider {
    client: reqwest::Client,
    api_url: String,
    token: Option<String>,
    /// Who [`Provider::create_commit`] names as author and committer; `None`
    /// leaves both to GitHub, which records the token's own identity.
    commit: Option<CommitIdentities>,
    /// How long a secondary limit with no wait in its headers is waited
    /// out, [`SECONDARY_LIMIT_WAIT`] unless a test set it shorter.
    secondary_limit_wait: Duration,
}

impl GitHubProvider {
    /// Writes `writes` onto `base` (a tree sha, or `None` for an empty tree)
    /// and returns the sha of the resulting tree.
    ///
    /// Text travels inline in the `content` field, so a share of text files
    /// needs no blob calls. The writes go in batches ([`tree_batches`]): the
    /// first call is built on `base`, each later one on the tree the call
    /// before returned, and the last answer is the result. A text too large
    /// for one batch is uploaded as a blob first.
    async fn write_tree(
        &self,
        origin: &OriginSpec,
        base: Option<String>,
        writes: &[TreeWrite],
    ) -> Result<String, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let mut entries = Vec::with_capacity(writes.len());
        let mut weights = Vec::with_capacity(writes.len());
        // Which entries carry their text inline: each counts as sent when
        // the tree call that carried it returned (`crate::progress`).
        let mut inline = Vec::with_capacity(writes.len());
        for write in writes {
            let (sha, content, weight) = match &write.write {
                TreeContent::Text { content, blob_sha } => {
                    let weight = json_escaped_len(content);
                    if weight > TREE_BATCH_BYTES {
                        let sha = self.create_blob(origin, content.as_bytes()).await?;
                        if &sha != blob_sha {
                            return Err(RemoteError::api(
                                0,
                                format!(
                                    "GitHub stored {} as blob {sha}, not as {blob_sha}",
                                    write.path
                                ),
                            ));
                        }
                        crate::progress::sent(1);
                        (Some(Some(sha)), None, 0)
                    } else {
                        (None, Some(content.clone()), weight)
                    }
                }
                TreeContent::Blob { blob_sha } => (Some(Some(blob_sha.clone())), None, 0),
                TreeContent::Delete => (Some(None), None, 0),
            };
            inline.push(content.is_some());
            entries.push(TreeEntryRequest {
                path: write.path.clone(),
                mode: "100644",
                kind: "blob",
                sha,
                content,
            });
            weights.push(weight);
        }

        let tree_path = format!("/repos/{owner}/{name}/git/trees");
        let mut entries = entries.into_iter();
        let mut base_tree = base;
        for batch in tree_batches(&weights) {
            let carried = inline[batch.clone()].iter().filter(|i| **i).count();
            let body = CreateTreeRequest {
                base_tree: base_tree.take(),
                tree: entries.by_ref().take(batch.len()).collect(),
            };
            let response = self
                .send(self.request(Method::POST, &tree_path).json(&body))
                .await?;
            let response = self.check(response, Some(&origin.repo)).await?;
            let body: ShaResponse = parse_json(response).await?;
            base_tree = Some(body.sha);
            crate::progress::sent(carried);
        }
        // `tree_batches` always yields at least one batch, so a tree came back.
        base_tree.ok_or_else(|| RemoteError::api(0, "no tree was written".to_string()))
    }
}

/// Splits tree entries, given the inline bytes each carries, into the
/// ranges one `POST git/trees` call each sends: at most
/// [`TREE_BATCH_ENTRIES`] entries and at most [`TREE_BATCH_BYTES`] inline
/// bytes per call, in order. An entry over the byte cap on its own still
/// gets a batch of its own. No entries is one empty batch, so a tree is
/// still written.
fn tree_batches(weights: &[usize]) -> Vec<Range<usize>> {
    let mut batches = Vec::new();
    let mut start = 0;
    let mut bytes = 0usize;
    for (index, &weight) in weights.iter().enumerate() {
        if index > start
            && (index - start == TREE_BATCH_ENTRIES
                || bytes.saturating_add(weight) > TREE_BATCH_BYTES)
        {
            batches.push(start..index);
            start = index;
            bytes = 0;
        }
        bytes = bytes.saturating_add(weight);
    }
    if start < weights.len() || batches.is_empty() {
        batches.push(start..weights.len());
    }
    batches
}

/// How many bytes `text` takes as a JSON string body, without its quotes:
/// a quote, a backslash and the short control escapes take two bytes, any
/// other control character six (`\u00XX`), every other byte one.
fn json_escaped_len(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0x00..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

impl GitHubProvider {
    /// Builds a client against `api_url` (default `https://api.github.com`)
    /// carrying `token` as a bearer credential. `token: None` sends
    /// unauthenticated requests, which works against public repositories.
    pub fn new(api_url: Option<String>, token: Option<String>) -> GitHubProvider {
        GitHubProvider::with_client(GitHubProvider::http_client(), api_url, token)
    }

    /// The HTTP client a provider sends through, with the per-request
    /// timeout every GitHub call here runs under.
    ///
    /// Building one loads the platform trust store, which is slow, so a
    /// caller that makes a provider per call (one per repository token)
    /// builds this once and hands a clone to each
    /// [`with_client`](GitHubProvider::with_client). A clone shares the
    /// connection pool.
    pub fn http_client() -> HttpClient {
        reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .expect("the client config here is static and always valid")
    }

    /// [`new`](GitHubProvider::new) over a client the caller already holds,
    /// from [`http_client`](GitHubProvider::http_client).
    pub fn with_client(
        client: HttpClient,
        api_url: Option<String>,
        token: Option<String>,
    ) -> GitHubProvider {
        let api_url = api_url
            .map(|url| url.trim_end_matches('/').to_string())
            .unwrap_or_else(|| DEFAULT_API_URL.to_string());
        GitHubProvider {
            client,
            api_url,
            token,
            commit: None,
            secondary_limit_wait: SECONDARY_LIMIT_WAIT,
        }
    }

    /// Names `identities` as the author and the committer of every commit
    /// this provider creates. Nothing else it sends changes.
    pub fn with_commit_identities(mut self, identities: CommitIdentities) -> GitHubProvider {
        self.commit = Some(identities);
        self
    }

    /// Sets how long a secondary limit that names no wait is waited out
    /// (default [`SECONDARY_LIMIT_WAIT`]). Tests set it to zero so they do
    /// not sit out a real minute.
    pub fn with_secondary_limit_wait(mut self, wait: Duration) -> GitHubProvider {
        self.secondary_limit_wait = wait;
        self
    }

    /// Starts a request against `path` (which must start with `/`),
    /// attaching the standard GitHub headers and the bearer token when one
    /// is configured.
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.request_accepting(method, path, "application/vnd.github+json")
    }

    /// [`request`](GitHubProvider::request) with a different `Accept` media
    /// type, for the endpoints that answer another representation (the raw
    /// bytes of a file). The one `Accept` is set here rather than added
    /// afterwards: a second `.header("Accept", ..)` appends a second value
    /// instead of replacing the first.
    fn request_accepting(
        &self,
        method: Method,
        path: &str,
        accept: &str,
    ) -> reqwest::RequestBuilder {
        let url = format!("{}{path}", self.api_url);
        let mut builder = self
            .client
            .request(method, url)
            .header("Accept", accept)
            .header("X-GitHub-Api-Version", API_VERSION)
            .header("User-Agent", "crystalline");
        if let Some(token) = &self.token {
            builder = builder.bearer_auth(token);
        }
        builder
    }

    /// Sends a request, mapping a transport-level failure (no response at
    /// all: DNS failure, connection refused, a TLS failure, a timeout) to
    /// [`RemoteError::Offline`] with its cause.
    ///
    /// A 403 or 429 that asks for a short wait (see [`short_limit_wait`]) is
    /// waited out and the same request is sent again, at most
    /// [`RATE_LIMIT_WAITS`] times for this one call. Every request in this
    /// provider can be sent again safely: a limit answer means GitHub did
    /// not do the work. A longer limit comes back as the response, which
    /// [`check_response`] turns into [`RemoteError::RateLimited`].
    ///
    /// A secondary limit may come with no wait in its headers at all; only
    /// its message names it (see [`secondary_limit`]). It is waited out for
    /// `secondary_limit_wait`, as GitHub asks: at least a minute.
    async fn send(&self, builder: reqwest::RequestBuilder) -> Result<Response, RemoteError> {
        let mut waits = 0;
        let mut builder = builder;
        loop {
            let again = builder.try_clone();
            let request = builder
                .build()
                .map_err(|e| unreachable(&e, &self.api_url))?;
            let target = request.url().clone();
            let response = execute(&self.client, request, &self.api_url).await?;
            let (response, wait) = match short_limit_wait(&response) {
                Some(wait) => (response, Some(wait)),
                None => {
                    let (response, secondary) = secondary_limit(response).await;
                    (response, secondary.then_some(self.secondary_limit_wait))
                }
            };
            if waits < RATE_LIMIT_WAITS
                && let Some(next) = again
                && let Some(wait) = wait
            {
                waits += 1;
                let wait = wait + jitter();
                let path = target.path();
                tracing::warn!(
                    repo = repo_of_path(path).unwrap_or("-"),
                    wait = ?wait,
                    path,
                    "GitHub asked to wait"
                );
                tokio::time::sleep(wait).await;
                builder = next;
                continue;
            }
            return Ok(response);
        }
    }

    /// Checks a response's status, mapping any non-2xx answer to the
    /// matching [`RemoteError`] variant; see [`check_response`].
    async fn check(&self, response: Response, repo: Option<&str>) -> Result<Response, RemoteError> {
        check_response(response, repo, self.token.is_some(), &self.api_url).await
    }

    /// [`check`](GitHubProvider::check) for an answer the caller expects
    /// to say "already gone", which is then logged at DEBUG ([`Expect`]).
    async fn check_expecting(
        &self,
        response: Response,
        repo: Option<&str>,
        expect: Expect,
    ) -> Result<Response, RemoteError> {
        check_answer(response, repo, self.token.is_some(), &self.api_url, expect).await
    }

    /// Walks every page of a list endpoint that takes no query parameters of
    /// its own, following `page` for as long as a page comes back full.
    ///
    /// The three feedback channels need this rather than a single capped
    /// request: GitHub returns reviews and comments oldest first, so a
    /// proposal with a long thread would drop exactly the newest feedback,
    /// which is the part the consumer keeps.
    ///
    /// There is deliberately no page ceiling, and that is a trust assumption
    /// rather than an oversight: GitHub terminates a listing with a short
    /// page, so the loop ends on real data. A hostile or broken forge that
    /// answered every page full would keep this walking. The exposure is
    /// bounded by who can be an origin - a repository the user pointed this
    /// machine at - and a cap would trade an honest listing for a silently
    /// truncated one on the very repositories that legitimately have long
    /// review threads, which is the failure this function exists to avoid.
    async fn paged_list<T: DeserializeOwned>(
        &self,
        repo: &str,
        path: &str,
    ) -> Result<Vec<T>, RemoteError> {
        let mut out = Vec::new();
        let mut page = 1usize;
        loop {
            let url = format!("{path}?per_page={COMPARE_PER_PAGE}&page={page}");
            let response = self.send(self.request(Method::GET, &url)).await?;
            let response = self.check(response, Some(repo)).await?;
            let items: Vec<T> = parse_json(response).await?;
            let count = items.len();
            out.extend(items);
            if count < COMPARE_PER_PAGE {
                break;
            }
            page += 1;
        }
        Ok(out)
    }

    /// Posts a stack write (creating a stack, or adding layers to one) and
    /// reads the stack it answers with.
    ///
    /// Two answers are read before [`check`](GitHubProvider::check) sees
    /// them. A 409 is GitHub reporting that the stack is being modified
    /// concurrently: the write is retried up to [`STACK_WRITE_ATTEMPTS`]
    /// times with [`STACK_WRITE_BACKOFF`] between the tries, and only a
    /// conflict that survives all of them is surfaced, as an ordinary
    /// [`RemoteError::Api`] carrying GitHub's message.
    ///
    /// A 404 depends on what `path` names, which is what `numbered` says. On
    /// the collection path (`POST /stacks`, creating a stack) it is the forge
    /// saying it has no stack endpoints at all, so it becomes
    /// [`RemoteError::StacksUnsupported`]. On a path carrying a concrete
    /// stack number it means THAT stack is gone - somebody dissolved it on
    /// the website - which says nothing about the forge, so it comes back as
    /// a plain `Api { status: 404 }` for the caller to rebuild from. Reading
    /// the second as the first would stand a whole origin down to the
    /// fallback path over one dissolved stack.
    async fn stack_write(
        &self,
        repo: &str,
        path: &str,
        pull_requests: &[u64],
        numbered: bool,
    ) -> Result<StackInfo, RemoteError> {
        let body = StackWriteRequest {
            pull_requests: pull_requests.to_vec(),
        };
        let mut attempt = 1usize;
        loop {
            let response = self
                .send(self.request(Method::POST, path).json(&body))
                .await?;
            if !numbered && response.status() == StatusCode::NOT_FOUND {
                return Err(RemoteError::StacksUnsupported);
            }
            if response.status() == StatusCode::CONFLICT && attempt < STACK_WRITE_ATTEMPTS {
                tokio::time::sleep(STACK_WRITE_BACKOFF[attempt - 1]).await;
                attempt += 1;
                continue;
            }
            // A numbered path passes no repository to `check`, so its 404
            // stays a 404 rather than becoming `RepoNotFound`.
            let repo = (!numbered).then_some(repo);
            let response = self.check(response, repo).await?;
            let stack: StackResponse = parse_json(response).await?;
            return Ok(map_stack(stack));
        }
    }
}

#[async_trait]
impl Provider for GitHubProvider {
    async fn branch_head(
        &self,
        origin: &OriginSpec,
        etag: Option<&str>,
    ) -> Result<HeadProbe, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/git/ref/heads/{}", origin.branch);
        let mut builder = self.request(Method::GET, &path);
        if let Some(etag) = etag {
            builder = builder.header("If-None-Match", etag);
        }
        let response = self.send(builder).await?;
        if response.status() == StatusCode::NOT_MODIFIED {
            return Ok(HeadProbe::Unchanged);
        }
        let response = self.check(response, Some(&origin.repo)).await?;
        let etag = header(&response, "etag");
        let body: RefResponse = parse_json(response).await?;
        Ok(HeadProbe::Changed {
            head: body.object.sha,
            etag,
        })
    }

    async fn compare(
        &self,
        origin: &OriginSpec,
        base: &str,
        head: &str,
    ) -> Result<CompareResult, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let mut files = Vec::new();
        let mut truncated = false;
        let mut page = 1usize;
        loop {
            let path = format!(
                "/repos/{owner}/{name}/compare/{base}...{head}?per_page={COMPARE_PER_PAGE}&page={page}"
            );
            let response = self.send(self.request(Method::GET, &path)).await?;
            let response = self.check(response, Some(&origin.repo)).await?;
            let body: CompareResponse = parse_json(response).await?;
            let page_files = body.files.unwrap_or_default();
            let page_count = page_files.len();
            for file in page_files {
                files.push(map_compare_file(file));
            }
            if files.len() >= COMPARE_FILES_CAP {
                truncated = true;
                break;
            }
            if page_count < COMPARE_PER_PAGE {
                break;
            }
            page += 1;
        }
        Ok(CompareResult { files, truncated })
    }

    async fn blob(&self, origin: &OriginSpec, sha: &str) -> Result<Vec<u8>, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/git/blobs/{sha}");
        let response = self.send(self.request(Method::GET, &path)).await?;
        let response = self.check(response, Some(&origin.repo)).await?;
        let body: BlobResponse = parse_json(response).await?;
        decode_base64(&body.content)
    }

    async fn read_file(
        &self,
        origin: &OriginSpec,
        reference: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        // Each path segment and the ref are encoded on their own, so a `/`
        // between segments stays a separator while one inside the ref (a
        // `release/x` branch) cannot split the query.
        let encoded_path = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(|segment| utf8_percent_encode(segment, URL_COMPONENT).to_string())
            .collect::<Vec<_>>()
            .join("/");
        let encoded_ref = utf8_percent_encode(reference, URL_COMPONENT);
        let url = format!("/repos/{owner}/{name}/contents/{encoded_path}?ref={encoded_ref}");
        let response = self
            .send(self.request_accepting(Method::GET, &url, "application/vnd.github.raw+json"))
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            // No such file on that ref is an answer: check() would map this
            // 404 to RepoNotFound, so it is read here, as branch_ref does.
            return Ok(None);
        }
        let response = self.check(response, Some(&origin.repo)).await?;
        response
            .bytes()
            .await
            .map(|b| Some(b.to_vec()))
            .map_err(|e| body_cut("the file", e))
    }

    async fn file_commits(
        &self,
        origin: &OriginSpec,
        reference: &str,
        path: &str,
        page: u32,
        per_page: u32,
    ) -> Result<Vec<FileCommit>, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        // Both are query values here, so a `/` is encoded like any other
        // character.
        let reference = utf8_percent_encode(reference, URL_COMPONENT);
        let path = utf8_percent_encode(path, URL_COMPONENT);
        let url = format!(
            "/repos/{owner}/{name}/commits?sha={reference}&path={path}&page={page}&per_page={per_page}"
        );
        let response = self.send(self.request(Method::GET, &url)).await?;
        let response = self.check(response, Some(&origin.repo)).await?;
        let items: Vec<CommitListItem> = parse_json(response).await?;
        Ok(items.into_iter().map(map_file_commit).collect())
    }

    async fn tarball(&self, origin: &OriginSpec, commit: &str) -> Result<Vec<u8>, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/tarball/{commit}");
        let response = self.send(self.request(Method::GET, &path)).await?;
        let response = self.check(response, Some(&origin.repo)).await?;
        response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| body_cut("the tarball", e))
    }

    async fn create_blob(
        &self,
        origin: &OriginSpec,
        content: &[u8],
    ) -> Result<String, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/git/blobs");
        let body = CreateBlobRequest {
            content: BASE64.encode(content),
            encoding: "base64",
        };
        let response = self
            .send(self.request(Method::POST, &path).json(&body))
            .await?;
        let response = self.check(response, Some(&origin.repo)).await?;
        let body: ShaResponse = parse_json(response).await?;
        Ok(body.sha)
    }

    async fn create_tree(
        &self,
        origin: &OriginSpec,
        parent_commit: &str,
        writes: &[TreeWrite],
    ) -> Result<String, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;

        let commit_path = format!("/repos/{owner}/{name}/git/commits/{parent_commit}");
        let response = self.send(self.request(Method::GET, &commit_path)).await?;
        let response = self.check(response, Some(&origin.repo)).await?;
        let commit: CommitResponse = parse_json(response).await?;

        self.write_tree(origin, Some(commit.tree.sha), writes).await
    }

    async fn create_root_tree(
        &self,
        origin: &OriginSpec,
        writes: &[TreeWrite],
    ) -> Result<String, RemoteError> {
        self.write_tree(origin, None, writes).await
    }

    async fn create_commit(
        &self,
        origin: &OriginSpec,
        message: &str,
        tree: &str,
        parents: &[String],
    ) -> Result<String, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/git/commits");
        let actor = |identity: &CommitIdentity| GitActor {
            name: identity.name.clone(),
            email: identity.email.clone(),
        };
        let body = CreateCommitRequest {
            message: message.to_string(),
            tree: tree.to_string(),
            parents: parents.to_vec(),
            author: self.commit.as_ref().map(|c| actor(&c.author)),
            committer: self.commit.as_ref().map(|c| actor(&c.committer)),
        };
        let response = self
            .send(self.request(Method::POST, &path).json(&body))
            .await?;
        let response = self.check(response, Some(&origin.repo)).await?;
        let body: ShaResponse = parse_json(response).await?;
        Ok(body.sha)
    }

    async fn create_branch(
        &self,
        origin: &OriginSpec,
        name: &str,
        commit: &str,
    ) -> Result<(), RemoteError> {
        let (owner, repo_name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{repo_name}/git/refs");
        let body = CreateRefRequest {
            reference: format!("refs/heads/{name}"),
            sha: commit.to_string(),
        };
        let response = self
            .send(self.request(Method::POST, &path).json(&body))
            .await?;
        self.check(response, Some(&origin.repo)).await?;
        Ok(())
    }

    async fn delete_branch(&self, origin: &OriginSpec, name: &str) -> Result<(), RemoteError> {
        let (owner, repo_name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{repo_name}/git/refs/heads/{name}");
        let response = self.send(self.request(Method::DELETE, &path)).await?;
        // GitHub answers 422 "Reference does not exist" for a branch it has
        // already deleted, for example on its own after a merge. The branch
        // is gone, which is what was asked for.
        match self
            .check_expecting(response, Some(&origin.repo), Expect::RefMaybeGone)
            .await
        {
            Ok(_) => Ok(()),
            Err(RemoteError::Api {
                status: 422,
                message,
                ..
            }) if is_reference_gone(&message) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn branch_ref(
        &self,
        origin: &OriginSpec,
        name: &str,
    ) -> Result<Option<String>, RemoteError> {
        let (owner, repo_name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{repo_name}/git/ref/heads/{name}");
        let response = self.send(self.request(Method::GET, &path)).await?;
        if response.status() == StatusCode::NOT_FOUND {
            // A missing share branch is an answer, not a repository problem:
            // check() would map this 404 to RepoNotFound, so it is read here.
            return Ok(None);
        }
        let response = self.check(response, Some(&origin.repo)).await?;
        let body: RefResponse = parse_json(response).await?;
        Ok(Some(body.object.sha))
    }

    async fn update_branch(
        &self,
        origin: &OriginSpec,
        name: &str,
        commit: &str,
        force: bool,
    ) -> Result<(), RemoteError> {
        let (owner, repo_name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{repo_name}/git/refs/heads/{name}");
        let body = UpdateRefRequest {
            sha: commit.to_string(),
            force,
        };
        let response = self
            .send(self.request(Method::PATCH, &path).json(&body))
            .await?;
        if !force && response.status() == StatusCode::UNPROCESSABLE_ENTITY {
            // Read ahead of check(), the way branch_ref reads its 404: the
            // 422 here is an answer with a next step, not an unexpected one.
            let message = error_message(response).await;
            return Err(update_branch_refusal(&message, name, &origin.branch));
        }
        self.check(response, Some(&origin.repo)).await?;
        Ok(())
    }

    fn commit_url(&self, origin: &OriginSpec, sha: &str) -> Option<String> {
        Some(format!(
            "{}/{}/commit/{sha}",
            auth::auth_base(Some(&self.api_url)),
            origin.repo
        ))
    }

    async fn update_proposal(
        &self,
        origin: &OriginSpec,
        number: u64,
        title: Option<&str>,
        body: Option<&str>,
        base: Option<&str>,
    ) -> Result<(), RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/pulls/{number}");
        let body = UpdateProposalRequest {
            title: title.map(str::to_string),
            body: body.map(str::to_string),
            base: base.map(str::to_string),
        };
        let response = self
            .send(self.request(Method::PATCH, &path).json(&body))
            .await?;
        self.check(response, Some(&origin.repo)).await?;
        Ok(())
    }

    async fn close_proposal(&self, origin: &OriginSpec, number: u64) -> Result<(), RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/pulls/{number}");
        let body = CloseProposalRequest { state: "closed" };
        let response = self
            .send(self.request(Method::PATCH, &path).json(&body))
            .await?;
        self.check(response, Some(&origin.repo)).await?;
        Ok(())
    }

    async fn proposal_feedback(
        &self,
        origin: &OriginSpec,
        number: u64,
    ) -> Result<Feedback, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;

        let reviews: Vec<ReviewResponse> = self
            .paged_list(
                &origin.repo,
                &format!("/repos/{owner}/{name}/pulls/{number}/reviews"),
            )
            .await?;
        let review_comments: Vec<ReviewCommentResponse> = self
            .paged_list(
                &origin.repo,
                &format!("/repos/{owner}/{name}/pulls/{number}/comments"),
            )
            .await?;
        let issue_comments: Vec<IssueCommentResponse> = self
            .paged_list(
                &origin.repo,
                &format!("/repos/{owner}/{name}/issues/{number}/comments"),
            )
            .await?;

        Ok(build_feedback(reviews, review_comments, issue_comments))
    }

    async fn list_open_proposals(
        &self,
        origin: &OriginSpec,
    ) -> Result<Vec<OpenProposalRef>, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let mut out = Vec::new();
        let mut page = 1usize;
        loop {
            let path = format!(
                "/repos/{owner}/{name}/pulls?state=open&per_page={COMPARE_PER_PAGE}&page={page}"
            );
            let response = self.send(self.request(Method::GET, &path)).await?;
            let response = self.check(response, Some(&origin.repo)).await?;
            let items: Vec<OpenProposalListItem> = parse_json(response).await?;
            let count = items.len();
            for item in items {
                out.push(OpenProposalRef {
                    number: item.number,
                    url: item.html_url,
                    branch: item.head.reference,
                    head_sha: item.head.sha,
                    base: item.base.reference,
                    head_repo: item.head.repo.map(|repo| repo.full_name),
                });
            }
            if count < COMPARE_PER_PAGE {
                break;
            }
            page += 1;
        }
        Ok(out)
    }

    async fn create_proposal(
        &self,
        origin: &OriginSpec,
        req: &ProposalRequest,
    ) -> Result<ProposalHandle, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/pulls");
        let body = CreateProposalRequest {
            title: req.title.clone(),
            body: req.body.clone(),
            head: req.branch.clone(),
            base: req.base_branch.clone(),
        };
        let response = self
            .send(self.request(Method::POST, &path).json(&body))
            .await?;
        let response = self.check(response, Some(&origin.repo)).await?;
        let body: CreateProposalResponse = parse_json(response).await?;
        Ok(ProposalHandle {
            number: body.number,
            url: body.html_url,
        })
    }

    async fn proposal_state(
        &self,
        origin: &OriginSpec,
        number: u64,
    ) -> Result<ProposalState, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/pulls/{number}");
        let response = self.send(self.request(Method::GET, &path)).await?;
        let response = self.check(response, Some(&origin.repo)).await?;
        let body: ProposalStateResponse = parse_json(response).await?;
        let merged = body.merged.unwrap_or(false) || body.merged_at.is_some();
        Ok(if merged {
            ProposalState::Merged
        } else if body.state == "open" {
            ProposalState::Open
        } else {
            ProposalState::Declined
        })
    }

    async fn current_user(&self) -> Result<String, RemoteError> {
        let response = self.send(self.request(Method::GET, "/user")).await?;
        let response = self.check(response, None).await?;
        let body: CurrentUserResponse = parse_json(response).await?;
        Ok(body.login)
    }

    async fn default_branch(&self, repo: &str) -> Result<String, RemoteError> {
        let (owner, name) = split_repo(repo)?;
        let path = format!("/repos/{owner}/{name}");
        let response = self.send(self.request(Method::GET, &path)).await?;
        let response = self.check(response, Some(repo)).await?;
        let body: RepoResponse = parse_json(response).await?;
        Ok(body.default_branch)
    }

    async fn list_stacks(
        &self,
        origin: &OriginSpec,
        pull_request: Option<u64>,
    ) -> Result<Vec<StackInfo>, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = match pull_request {
            Some(number) => format!("/repos/{owner}/{name}/stacks?pull_request={number}"),
            None => format!("/repos/{owner}/{name}/stacks"),
        };
        let response = self.send(self.request(Method::GET, &path)).await?;
        if response.status() == StatusCode::NOT_FOUND {
            // A forge that does not serve stacks answers 404 on this path:
            // that is an answer about the forge, not a repository problem,
            // so it is read here before check() maps it to RepoNotFound.
            return Err(RemoteError::StacksUnsupported);
        }
        let response = self.check(response, Some(&origin.repo)).await?;
        let stacks: Vec<StackResponse> = parse_json(response).await?;
        Ok(stacks.into_iter().map(map_stack).collect())
    }

    async fn create_stack(
        &self,
        origin: &OriginSpec,
        pull_requests: &[u64],
    ) -> Result<StackInfo, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/stacks");
        self.stack_write(&origin.repo, &path, pull_requests, false)
            .await
    }

    async fn extend_stack(
        &self,
        origin: &OriginSpec,
        stack_number: u64,
        pull_requests: &[u64],
    ) -> Result<StackInfo, RemoteError> {
        let (owner, name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{name}/stacks/{stack_number}/add");
        self.stack_write(&origin.repo, &path, pull_requests, true)
            .await
    }

    async fn dissolve_stack(
        &self,
        origin: &OriginSpec,
        stack_number: u64,
    ) -> Result<(), RemoteError> {
        let (owner, repo_name) = split_repo(&origin.repo)?;
        let path = format!("/repos/{owner}/{repo_name}/stacks/{stack_number}/unstack");
        let response = self.send(self.request(Method::POST, &path)).await?;
        // GitHub answers 204 when every member left the stack and 200 with
        // whatever remains when some member could not be released (a queued
        // merge holds it). Both mean the request was carried out, and this
        // client has nothing to do with the remainder, so the body is
        // deliberately not read.
        //
        // The path names a concrete stack, so a 404 means that stack is gone
        // rather than that the forge has no stacks - and a dissolve of
        // something already dissolved is a dissolve that is done. Passing no
        // repository to `check` keeps it a 404 instead of `RepoNotFound`, and
        // every caller reads it as done, so it is logged at DEBUG only.
        self.check_expecting(response, None, Expect::MaybeGone)
            .await?;
        Ok(())
    }
}

/// The longest wait GitHub may ask for that a call sits out instead of
/// failing.
const RATE_LIMIT_WAIT_MAX: Duration = Duration::from_secs(120);

/// How many times one provider call waits out a limit before the limit is
/// the error.
const RATE_LIMIT_WAITS: u32 = 5;

/// How long a secondary limit that names no wait is waited out. GitHub
/// asks for at least one minute.
pub const SECONDARY_LIMIT_WAIT: Duration = Duration::from_secs(60);

/// Whether GitHub's message names a secondary rate limit, in any case.
fn is_secondary_limit(message: &str) -> bool {
    message.to_lowercase().contains("secondary rate limit")
}

/// Whether GitHub's message says a ref does not exist, in any case.
fn is_reference_gone(message: &str) -> bool {
    message.to_lowercase().contains("reference does not exist")
}

/// Whether `response` is a secondary limit that names no wait in its
/// headers: a 403 or 429 whose message names the limit. The body has to
/// be read to tell, so the response is handed back rebuilt with the same
/// status, headers, extensions and body (at most
/// [`SECONDARY_LIMIT_BODY_MAX`] bytes of it). An answer whose headers name
/// a wait is left whole: that wait decides.
async fn secondary_limit(response: Response) -> (Response, bool) {
    let status = response.status();
    if status != StatusCode::FORBIDDEN && status != StatusCode::TOO_MANY_REQUESTS {
        return (response, false);
    }
    // A wait the headers name wins: it and the wait rule decide, and a long
    // one fails at once with GitHub's own reset.
    if header(&response, "retry-after").is_some()
        || header(&response, "x-ratelimit-remaining").as_deref() == Some("0")
    {
        return (response, false);
    }
    let version = response.version();
    let headers = response.headers().clone();
    let mut extensions = response.extensions().clone();
    if extensions.get::<SentPath>().is_none() {
        extensions.insert(SentPath(response.url().path().to_string()));
    }
    let body = read_capped(response, SECONDARY_LIMIT_BODY_MAX).await;
    let secondary = is_secondary_limit(&String::from_utf8_lossy(&body));
    let mut rebuilt = http::Response::new(body);
    *rebuilt.status_mut() = status;
    *rebuilt.version_mut() = version;
    *rebuilt.headers_mut() = headers;
    *rebuilt.extensions_mut() = extensions;
    (Response::from(rebuilt), secondary)
}

/// The most bytes of an error body [`secondary_limit`] reads. GitHub's
/// error bodies are far smaller; the rest of a larger one is dropped.
const SECONDARY_LIMIT_BODY_MAX: usize = 64 * 1024;

/// Reads `response`'s body up to `max` bytes. A read that fails keeps what
/// came before it.
async fn read_capped(mut response: Response, max: usize) -> Vec<u8> {
    let mut body = Vec::new();
    while body.len() < max {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let room = max - body.len();
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            Ok(None) | Err(_) => break,
        }
    }
    body
}

/// The wait a rate-limit answer asks for, when it is a limit and the wait is
/// at most [`RATE_LIMIT_WAIT_MAX`]. `retry-after` (seconds) wins over
/// `x-ratelimit-reset` (a Unix time), as GitHub documents. Anything else,
/// including a longer wait, is `None` and goes to [`check_response`].
fn short_limit_wait(response: &Response) -> Option<Duration> {
    let status = response.status();
    if status != StatusCode::FORBIDDEN && status != StatusCode::TOO_MANY_REQUESTS {
        return None;
    }
    let remaining = header(response, "x-ratelimit-remaining");
    let retry_after = header(response, "retry-after");
    if remaining.as_deref() != Some("0") && retry_after.is_none() {
        return None;
    }
    let seconds = match retry_after.as_deref().and_then(|v| v.parse::<i64>().ok()) {
        Some(seconds) => seconds,
        None => {
            let reset = header(response, "x-ratelimit-reset")?.parse::<i64>().ok()?;
            reset.saturating_sub(time::now().unix_seconds())
        }
    };
    let wait = Duration::from_secs(u64::try_from(seconds).unwrap_or(0));
    (wait <= RATE_LIMIT_WAIT_MAX).then_some(wait)
}

/// Up to one second of random delay, so callers that were limited together
/// do not all come back together.
fn jitter() -> Duration {
    let mut bytes = [0u8; 2];
    getrandom::fill(&mut bytes).expect("the OS CSPRNG is available");
    Duration::from_millis(u64::from(u16::from_le_bytes(bytes)) % 1000)
}

/// The `owner/name` of a `/repos/{owner}/{name}/...` path, for the log.
fn repo_of_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/repos/")?;
    let end = rest
        .match_indices('/')
        .nth(1)
        .map_or(rest.len(), |(i, _)| i);
    Some(&rest[..end])
}

/// Checks a response's status, mapping any non-2xx answer to the matching
/// [`RemoteError`] variant. `repo` names the repository for endpoints scoped
/// to one, so a 404 there becomes [`RemoteError::RepoNotFound`]; endpoints
/// with no single repository in scope (`current_user`) pass `None` and a 404
/// falls through to the generic [`RemoteError::Api`]. `authenticated` says
/// whether the request carried a credential, which decides what a 401 means;
/// `api_url` is the API base the request went to.
///
/// Shared by [`GitHubProvider`] and the GitHub App client
/// ([`app::GithubApp`]), so both read GitHub's answers the same way.
pub(crate) async fn check_response(
    response: Response,
    repo: Option<&str>,
    authenticated: bool,
    api_url: &str,
) -> Result<Response, RemoteError> {
    check_answer(response, repo, authenticated, api_url, Expect::Found).await
}

/// What a caller expects of a request it checks with [`check_answer`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expect {
    /// Every error answer is logged at WARN.
    Found,
    /// A 404 is an answer the caller handles, so it is logged at DEBUG.
    /// Every other error answer is still logged at WARN.
    MaybeGone,
    /// A 422 "Reference does not exist" is a ref that is already gone,
    /// which the caller handles, so it is logged at DEBUG. Every other
    /// error answer is still logged at WARN.
    RefMaybeGone,
}

tokio::task_local! {
    /// Set while a background job runs that keeps its own record of
    /// failures (see [`answers_logged_quietly`]).
    static ANSWERS_LOGGED_QUIETLY: ();
}

/// Runs `job` with its GitHub error answers logged at DEBUG instead of WARN.
///
/// For a background job that writes its own WARN when it starts failing,
/// an hourly reminder and an INFO when it recovers (the origin poll and the
/// Reflection backup): that line carries GitHub's status, message and
/// request id, so a WARN for every answer of every poll would only repeat
/// it. The scope is the job's own task: work it spawns logs as usual.
pub async fn answers_logged_quietly<F: std::future::Future>(job: F) -> F::Output {
    ANSWERS_LOGGED_QUIETLY.scope((), job).await
}

/// Whether the current task runs inside [`answers_logged_quietly`].
fn answers_are_quiet() -> bool {
    ANSWERS_LOGGED_QUIETLY.try_with(|_| ()).is_ok()
}

/// [`check_response`], with the caller saying whether a 404 is an expected
/// answer. Every error answer is logged once, as `GitHub answered an error`
/// with GitHub's status, message and request id, and the error carries the
/// same facts.
pub(crate) async fn check_answer(
    response: Response,
    repo: Option<&str>,
    authenticated: bool,
    api_url: &str,
    expect: Expect,
) -> Result<Response, RemoteError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    // Every header is read while the response is whole: the body is
    // consumed exactly once, and every mapping below needs GitHub's
    // message.
    let facts = AnswerFacts::read(&response);
    let retry_after = header(&response, "retry-after");
    let reset_at = header(&response, "x-ratelimit-reset");
    let sso_header = header(&response, "x-github-sso");
    let message = error_message(response).await;
    let expected = match expect {
        Expect::Found => false,
        Expect::MaybeGone => status == StatusCode::NOT_FOUND,
        Expect::RefMaybeGone => {
            status == StatusCode::UNPROCESSABLE_ENTITY && is_reference_gone(&message)
        }
    };
    if expected {
        facts.log_quietly(&message);
    } else {
        facts.log(&message);
    }
    let answer = facts.answer(message.clone());

    if status == StatusCode::UNAUTHORIZED {
        return Err(if authenticated {
            RemoteError::AuthExpired {
                answer: Some(answer),
            }
        } else {
            RemoteError::NotConnected
        });
    }

    if (status == StatusCode::FORBIDDEN || status == StatusCode::TOO_MANY_REQUESTS)
        && (facts.ratelimit_remaining.as_deref() == Some("0") || retry_after.is_some())
    {
        return Err(RemoteError::RateLimited {
            reset: parse_reset(reset_at.as_deref(), retry_after.as_deref()),
            answer: Some(answer),
        });
    }

    // A secondary limit may name no wait at all; GitHub asks for at least a
    // minute.
    if (status == StatusCode::FORBIDDEN || status == StatusCode::TOO_MANY_REQUESTS)
        && is_secondary_limit(&message)
    {
        return Err(RemoteError::RateLimited {
            reset: Some(time::now().saturating_add(time::saturating_seconds(
                SECONDARY_LIMIT_WAIT.as_secs() as i64,
            ))),
            answer: Some(answer),
        });
    }

    if status == StatusCode::NOT_FOUND
        && let Some(repo) = repo
    {
        return Err(RemoteError::RepoNotFound {
            repo: repo.to_string(),
            answer: Some(answer),
        });
    }

    if status == StatusCode::FORBIDDEN
        && let Some(policy) =
            organization_policy_error(api_url, repo, sso_header.as_deref(), &message)
    {
        return Err(policy);
    }

    Err(RemoteError::Api {
        status: answer.status,
        message: answer.message,
        request_id: answer.request_id,
    })
}

/// The method a request was sent with, kept on its response so the log
/// line of an error answer can name it.
#[derive(Clone)]
struct SentMethod(Method);

/// The URL path a request was sent to, kept on its response for the same
/// log line: a response rebuilt after its body was read has no URL.
#[derive(Clone)]
struct SentPath(String);

/// What the headers of an error answer say, read before its body is.
pub(crate) struct AnswerFacts {
    method: String,
    /// The URL path, never the query string.
    path: String,
    status: u16,
    request_id: Option<String>,
    ratelimit_remaining: Option<String>,
    ratelimit_resource: Option<String>,
}

impl AnswerFacts {
    /// Reads the facts of `response`.
    pub(crate) fn read(response: &Response) -> Self {
        AnswerFacts {
            method: response
                .extensions()
                .get::<SentMethod>()
                .map_or_else(|| "-".to_string(), |sent| sent.0.to_string()),
            path: response
                .extensions()
                .get::<SentPath>()
                .map_or_else(|| response.url().path().to_string(), |sent| sent.0.clone()),
            status: response.status().as_u16(),
            request_id: header(response, "x-github-request-id"),
            ratelimit_remaining: header(response, "x-ratelimit-remaining"),
            ratelimit_resource: header(response, "x-ratelimit-resource"),
        }
    }

    /// The one WARN line of an error answer. GitHub's message goes in
    /// `github_message`: `message` is the field a log line's own text is
    /// kept in, and a second one would replace it in the JSON log.
    pub(crate) fn log(&self, message: &str) {
        if answers_are_quiet() {
            tracing::debug!(
                method = %self.method,
                path = %self.path,
                status = self.status,
                github_message = %message,
                github_request_id = self.request_id.as_deref().unwrap_or("-"),
                ratelimit_remaining = self.ratelimit_remaining.as_deref().unwrap_or("-"),
                ratelimit_resource = self.ratelimit_resource.as_deref().unwrap_or("-"),
                "GitHub answered an error"
            );
            return;
        }
        tracing::warn!(
            method = %self.method,
            path = %self.path,
            status = self.status,
            github_message = %message,
            github_request_id = self.request_id.as_deref().unwrap_or("-"),
            ratelimit_remaining = self.ratelimit_remaining.as_deref().unwrap_or("-"),
            ratelimit_resource = self.ratelimit_resource.as_deref().unwrap_or("-"),
            "GitHub answered an error"
        );
    }

    /// The same line at DEBUG, for an answer the caller expects.
    fn log_quietly(&self, message: &str) {
        tracing::debug!(
            method = %self.method,
            path = %self.path,
            status = self.status,
            github_message = %message,
            github_request_id = self.request_id.as_deref().unwrap_or("-"),
            "GitHub answered an expected error"
        );
    }

    /// The answer an error carries.
    pub(crate) fn answer(&self, message: String) -> GitHubAnswer {
        GitHubAnswer {
            status: self.status,
            message,
            request_id: self.request_id.clone(),
        }
    }
}

/// Sends `request` on `client` and keeps its method on the response. A
/// failure with no answer at all is [`RemoteError::Offline`] with its
/// cause (see [`unreachable`]); a redirect that was refused (more than one
/// hop) did get an answer, so it is a [`RemoteError::Api`] instead.
///
/// Each call is one measured request. Its time ends when the headers of the
/// answer are here, after any redirect: the body is read later or never. For a
/// request whose caller stopped waiting see [`SLOW_WHEN_DROPPED`].
pub(crate) async fn execute(
    client: &reqwest::Client,
    request: reqwest::Request,
    api_url: &str,
) -> Result<Response, RemoteError> {
    let method = request.method().clone();
    let measured = metrics::on().then(|| Measured::from_now(&request));
    let answer = client.execute(request).await;
    if let Some(measured) = measured {
        measured.end(&answer);
    }
    let mut response = answer.map_err(|e| {
        if e.is_redirect() {
            // A refused redirect did get an answer, so it is no transport
            // failure.
            RemoteError::api(301, "GitHub redirected the request more than once")
        } else {
            unreachable(&e, api_url)
        }
    })?;
    response.extensions_mut().insert(SentMethod(method));
    Ok(response)
}

/// A request that is dropped before its answer counts as a timeout from this
/// time on. The callers that limit their wait give up after 5 or 10 seconds,
/// and their limit may start a little before the request itself: whoever
/// leaves after 4 seconds, GitHub was slow. One dropped earlier says nothing
/// about GitHub and is not measured.
const SLOW_WHEN_DROPPED: Duration = Duration::from_secs(4);

/// A request on its way, recorded once: when it ends, or when it is dropped
/// before that.
struct Measured {
    method: Method,
    host: String,
    started: Instant,
    ended: bool,
}

impl Measured {
    fn from_now(request: &reqwest::Request) -> Self {
        Measured {
            method: request.method().clone(),
            host: request.url().host_str().unwrap_or_default().to_string(),
            started: Instant::now(),
            ended: false,
        }
    }

    fn record(&self, outcome: Result<u16, &'static str>) {
        let elapsed = self.started.elapsed();
        metrics::github_request(self.method.as_str(), &self.host, outcome, elapsed);
    }

    /// Records the request and, when it was answered, what the answer says is
    /// left of the rate limit.
    fn end(mut self, answer: &Result<Response, reqwest::Error>) {
        self.ended = true;
        let outcome = answer
            .as_ref()
            .map(|response| response.status().as_u16())
            .map_err(failure_kind);
        self.record(outcome);
        if let Ok(response) = answer
            && let Some(resource) = header(response, "x-ratelimit-resource")
            && let Some(remaining) = header(response, "x-ratelimit-remaining")
            && let Ok(remaining) = remaining.parse()
        {
            metrics::github_rate_limit(&resource, remaining);
        }
    }
}

impl Drop for Measured {
    fn drop(&mut self) {
        // A panic is no timeout, however long the request took.
        let gave_up = !self.ended && !std::thread::panicking();
        if gave_up && self.started.elapsed() >= SLOW_WHEN_DROPPED {
            self.record(Err("timeout"));
        }
    }
}

/// How a request failed, for the metrics. A connection that timed out is a
/// timeout.
fn failure_kind(error: &reqwest::Error) -> &'static str {
    if error.is_redirect() {
        "redirect"
    } else if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else {
        "_OTHER"
    }
}

/// Builds and sends `builder` the way [`execute`] does. `fallback_url`
/// names the host when the request could not even be built.
pub(crate) async fn send_request(
    builder: reqwest::RequestBuilder,
    fallback_url: &str,
) -> Result<Response, RemoteError> {
    let (client, request) = builder.build_split();
    let request = request.map_err(|e| unreachable(&e, fallback_url))?;
    execute(&client, request, fallback_url).await
}

/// The [`RemoteError::Offline`] of a request that got no answer, logged once
/// at WARN as `GitHub unreachable`. The host comes from the request, else
/// from `fallback_url`. The cause is the error's source chain: the error's
/// own text names the whole URL, query string included, so it is never
/// used.
pub(crate) fn unreachable(error: &reqwest::Error, fallback_url: &str) -> RemoteError {
    let host = error
        .url()
        .and_then(host_of)
        .or_else(|| {
            reqwest::Url::parse(fallback_url)
                .ok()
                .as_ref()
                .and_then(host_of)
        })
        .unwrap_or_else(|| "GitHub".to_string());
    let cause = transport_cause(error);
    tracing::warn!(host = %host, cause = %cause, "GitHub unreachable");
    RemoteError::offline(host, cause)
}

/// The host of `url`, with its port when it has one.
fn host_of(url: &reqwest::Url) -> Option<String> {
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// The source chain of a transport error, joined with `: `, with a line
/// repeated by the next one left out. A chain with nothing in it is named
/// by the error's kind.
fn transport_cause(error: &reqwest::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut source = std::error::Error::source(error);
    while let Some(err) = source {
        let text = err.to_string();
        if !text.is_empty() && !parts.iter().any(|part| part.contains(&text)) {
            parts.push(text);
        }
        source = err.source();
    }
    if !parts.is_empty() {
        return parts.join(": ");
    }
    if error.is_timeout() {
        "the request timed out".to_string()
    } else if error.is_connect() {
        "the connection failed".to_string()
    } else if error.is_builder() {
        "the request could not be built".to_string()
    } else if error.is_body() {
        "the request body could not be sent".to_string()
    } else {
        "the request failed".to_string()
    }
}

/// Splits `repo` (`owner/name`) into its two halves. `OriginSpec.repo` is
/// always built this way upstream; this only guards against a malformed
/// value reaching the client rather than validating user input.
fn split_repo(repo: &str) -> Result<(&str, &str), RemoteError> {
    repo.split_once('/').ok_or_else(|| {
        RemoteError::api(
            0,
            format!("'{repo}' is not an owner/name GitHub repository"),
        )
    })
}

/// Whether `segment` is one GitHub allows in an owner or a repository name:
/// letters, digits, `-`, `_` and `.`, never empty and never `.` or `..` on
/// their own (a real name is never exactly that, and refusing it here closes
/// the one segment `..` could otherwise smuggle through the character
/// allowlist).
fn valid_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Validate a caller-supplied `repo` as `owner/name` before it reaches this
/// module's own url building (`split_repo` above splits on the first `/`
/// only, and `URL_COMPONENT` keeps `.` unescaped), so every surface that
/// takes a repository from a caller - the JSON API's team-domain create and
/// domain-name peek, the `add_domain` MCP tool, the CLI's `domain add
/// --origin` - answers a caller-fault refusal for `a/b/../../user` rather
/// than letting it reach a GitHub API path that normalizes across a segment
/// nobody named. Exactly one slash, and each side a single valid segment.
///
/// [`RemoteError::Refused`] is every caller-fault classifier's own class
/// (`crate::error`'s doc comment; `mcp::to_error` and the JSON API's
/// `From<EngineError>` both answer it 422/`invalid_params`), so a caller
/// converts this with a plain `.map_err` rather than matching variants of
/// its own.
pub fn validate_repo(repo: &str) -> Result<(), RemoteError> {
    let mut segments = repo.split('/');
    match (segments.next(), segments.next(), segments.next()) {
        (Some(owner), Some(name), None)
            if valid_repo_segment(owner) && valid_repo_segment(name) =>
        {
            Ok(())
        }
        _ => Err(RemoteError::Refused(format!(
            "'{repo}' is not a valid repository: expected owner/name, letters, digits, '-', \
             '_' and '.' only in each, and exactly one slash"
        ))),
    }
}

/// Validate a caller-supplied repository-relative `path` before it reaches
/// this module's own url building: no leading slash (which would read as
/// absolute once joined onto the `contents/` route), no backslash or `%`
/// character (a caller's escape attempt this module's own percent-encoding
/// would otherwise re-encode rather than refuse), and no segment that is
/// empty, `.` or `..` (each a way to say "no real path component" rather
/// than name one, `..` being the one that climbs out of the subtree this
/// surface may read).
///
/// An empty path, or one that is nothing but a TRAILING slash
/// (`"domains/eng/"`), names the repository root: trimmed away before the
/// segment check runs, so a caller who types the folder name the way a shell
/// completion or a form field leaves it does not meet a refusal that "" or a
/// trailing `/` never used to trigger. The leading-slash check runs on the
/// untrimmed path first and on its own, so a bare `"/"` (all trailing slashes,
/// nothing else) is still refused rather than trimmed down to the same empty
/// string a genuinely empty path answers to; a slash in the MIDDLE of the
/// path is likewise still a real, empty segment and still refused.
pub fn validate_repo_path(path: &str) -> Result<(), RemoteError> {
    let refusal = || {
        RemoteError::Refused(format!(
            "'{path}' is not a valid path within the repository: no leading slash, no \
             backslash, no '%' character, and no '.', '..' or empty segment"
        ))
    };
    if path.starts_with('/') {
        return Err(refusal());
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(());
    }
    let bad_segment = |segment: &str| segment.is_empty() || segment == "." || segment == "..";
    let bad =
        trimmed.contains('\\') || trimmed.contains('%') || trimmed.split('/').any(bad_segment);
    if bad {
        return Err(refusal());
    }
    Ok(())
}

/// The lowercased marker GitHub's SAML refusal body carries: "Resource
/// protected by organization SAML enforcement. You must grant your OAuth
/// token access to this organization."
const SAML_ENFORCEMENT_MARKER: &str = "saml enforcement";

/// GitHub's own words for a refused fast-forward, matched case-insensitively:
/// the body of the 422 a `PATCH .../git/refs/heads/{branch}` without `force`
/// comes back with when the branch has moved on.
const NOT_FAST_FORWARD_MARKER: &str = "not a fast forward";

/// The lowercased marker GitHub's OAuth App restriction body carries:
/// "Although you appear to have the correct authorization credentials, the
/// `<org>` organization has enabled OAuth App access restrictions, meaning
/// that data access to third-parties is limited."
const OAUTH_RESTRICTION_MARKER: &str = "oauth app access restrictions";

/// The org placeholder used when neither the SSO url nor the repository in
/// scope names one, so the message still reads as a sentence.
const UNNAMED_ORG: &str = "this";

/// Classifies a 403 as one of the two organization-policy refusals, or as
/// nothing in particular.
///
/// Both are 403s that the collaborator advice is wrong for: the token is
/// fine and the account's repository access is beside the point. Single
/// sign-on is the one the person clears alone, by authorizing the app for
/// the organization; an OAuth App restriction needs an organization owner.
/// Anything else stays a plain [`RemoteError::Api`] carrying GitHub's own
/// words.
fn organization_policy_error(
    api_url: &str,
    repo: Option<&str>,
    sso_header: Option<&str>,
    message: &str,
) -> Option<RemoteError> {
    let lowered = message.to_lowercase();
    // `X-GitHub-SSO: partial-results; organizations=...` is a different
    // answer - some results were served and some were filtered - so only
    // the `required` form counts as a refusal on its own.
    let sso_required = sso_header.is_some_and(|value| {
        value
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("required")
    });

    if sso_required || lowered.contains(SAML_ENFORCEMENT_MARKER) {
        let header_url = sso_header.and_then(sso_url);
        let org = header_url
            .as_deref()
            .and_then(org_from_sso_url)
            .or_else(|| repo.and_then(repo_owner))
            .unwrap_or_else(|| UNNAMED_ORG.to_string());
        let url = header_url
            .unwrap_or_else(|| auth::authorized_apps_url(&auth::auth_base(Some(api_url))));
        return Some(RemoteError::SsoAuthorizationRequired { org, url });
    }

    if lowered.contains(OAUTH_RESTRICTION_MARKER) {
        return Some(RemoteError::OauthAppRestricted {
            org: repo
                .and_then(repo_owner)
                .unwrap_or_else(|| UNNAMED_ORG.to_string()),
        });
    }

    None
}

/// What a 422 from `PATCH .../git/refs/heads/{branch}` without `force`
/// means: the branch moved (retryable, [`RemoteError::NotFastForward`]) or a
/// branch rule refused the push ([`RemoteError::BranchProtected`], carrying
/// the forge's sentence). Only `update_branch` reads a 422 ahead of `check`;
/// every other write keeps the generic `Api` answer.
///
/// The rule reading is for the connected branch alone. A share branch takes
/// the same 422 when its own head moved, and that is the fast-forward answer
/// on every branch; but `BranchProtected` carries the way out "share as
/// a proposal", which is no way out on a `crystalline/share-*` branch of a
/// share that already is one. Any other 422 there stays
/// the generic `Api` answer `check` would have made of it.
fn update_branch_refusal(message: &str, branch: &str, connected: &str) -> RemoteError {
    if message.to_lowercase().contains(NOT_FAST_FORWARD_MARKER) {
        return RemoteError::NotFastForward {
            branch: branch.to_string(),
        };
    }
    if branch != connected {
        return RemoteError::api(
            StatusCode::UNPROCESSABLE_ENTITY.as_u16(),
            message.to_string(),
        );
    }
    RemoteError::BranchProtected {
        branch: branch.to_string(),
        message: message.to_string(),
    }
}

/// Pulls the `url=` value out of an `X-GitHub-SSO` header. GitHub sends
/// `required; url=https://github.com/orgs/<org>/sso?authorization_request=...`;
/// the value ends at the next parameter separator or whitespace. A quoted
/// value is a legitimate way to write a header parameter, so the quotes come
/// off rather than travelling into the url the person is told to open.
fn sso_url(header_value: &str) -> Option<String> {
    let (_, rest) = header_value.split_once("url=")?;
    let url = rest
        .split(|c: char| c == ';' || c.is_whitespace())
        .next()?
        .trim()
        .trim_matches('"');
    (!url.is_empty()).then(|| url.to_string())
}

/// Reads the organization out of an SSO url path, `/orgs/<org>/sso`.
fn org_from_sso_url(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("/orgs/")?;
    let org = rest.split(['/', '?', '#']).next()?;
    (!org.is_empty()).then(|| org.to_string())
}

/// The owner half of an `owner/name` repository, when there is one.
fn repo_owner(repo: &str) -> Option<String> {
    let owner = repo.split('/').next()?.trim();
    (!owner.is_empty()).then(|| owner.to_string())
}

/// Reads a response header as a plain string, if present and valid UTF-8.
fn header(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/// Resolves a rate limit reset time: `x-ratelimit-reset` is a Unix epoch
/// timestamp, `retry-after` is a delta in seconds from now. The former is
/// preferred when both are present. A delta too large for a date is held at
/// the latest (or, negative, the earliest) instant.
fn parse_reset(ratelimit_reset: Option<&str>, retry_after: Option<&str>) -> Option<Stamp> {
    if let Some(epoch) = ratelimit_reset.and_then(|value| value.parse::<i64>().ok()) {
        return Stamp::from_unix(epoch, 0);
    }
    let delta = retry_after.and_then(|value| value.parse::<i64>().ok())?;
    Some(time::now().saturating_add(time::saturating_seconds(delta)))
}

/// Reads a non-2xx response body and extracts a human-readable message: the
/// `message` field of GitHub's usual JSON error shape when present, else the
/// raw body trimmed to a reasonable length, else a placeholder.
async fn error_message(response: Response) -> String {
    let text = match response.text().await {
        Ok(text) => text,
        Err(_) => return "no error message provided".to_string(),
    };
    if let Ok(ErrorBody {
        message: Some(message),
    }) = serde_json::from_str::<ErrorBody>(&text)
    {
        return message;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "no error message provided".to_string()
    } else {
        trimmed.chars().take(500).collect()
    }
}

/// Parses a successful response's JSON body, mapping a malformed body (an
/// answer this client did not expect) to [`RemoteError::Api`].
async fn parse_json<T: DeserializeOwned>(response: Response) -> Result<T, RemoteError> {
    let status = response.status().as_u16();
    response.json::<T>().await.map_err(|e| {
        RemoteError::api(
            status,
            format!("could not parse the response body: {}", error_text(e)),
        )
    })
}

/// A body read that broke off: status 0, this client's word for an answer
/// it could not use, so it counts as a fault and not as a refusal.
fn body_cut(what: &str, error: reqwest::Error) -> RemoteError {
    RemoteError::api(
        0,
        format!("could not read {what} response body: {}", error_text(error)),
    )
}

/// The text of a reqwest error without its URL, with its source chain.
/// reqwest's own text names the final URL after redirects, query string
/// included, and a download GitHub redirects to carries a token there.
pub(crate) fn error_text(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !cause_text.is_empty() && !text.contains(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        source = cause.source();
    }
    text
}

/// Decodes a base64 blob body as GitHub sends it: wrapped with embedded
/// newlines every so many characters.
fn decode_base64(content: &str) -> Result<Vec<u8>, RemoteError> {
    let stripped: String = content.chars().filter(|c| !c.is_whitespace()).collect();
    BASE64.decode(stripped).map_err(|e| {
        RemoteError::api(
            0,
            format!("GitHub returned content that does not decode as base64: {e}"),
        )
    })
}

fn map_file_commit(item: CommitListItem) -> FileCommit {
    let author = item.commit.author.unwrap_or_default();
    FileCommit {
        sha: item.sha,
        at: author.date.unwrap_or_default(),
        author_name: author.name,
        message: item.commit.message,
    }
}

/// Maps one compare-endpoint file entry to the forge-neutral [`UpstreamChange`].
/// `blob_sha` is `None` for a removal even though GitHub still reports a
/// `sha` on that entry, matching [`UpstreamChange::blob_sha`]'s documented
/// meaning of "the blob sha of the new content".
fn map_compare_file(file: CompareFile) -> UpstreamChange {
    let removed = file.status == "removed";
    let kind = match file.status.as_str() {
        "added" => ChangeKind::Added,
        "removed" => ChangeKind::Removed,
        "renamed" => ChangeKind::Renamed {
            previous: file.previous_filename.unwrap_or_default(),
        },
        // "modified" is the common case; GitHub also uses "changed" for a
        // handful of situations (for example a mode-only change) that this
        // client treats the same way.
        _ => ChangeKind::Modified,
    };
    UpstreamChange {
        path: file.filename,
        kind,
        blob_sha: if removed { None } else { Some(file.sha) },
    }
}

/// Maps one stack, as GitHub reports it, to the forge-neutral [`StackInfo`].
/// Member order is GitHub's own: bottom layer first, which is the order every
/// caller here relies on.
fn map_stack(stack: StackResponse) -> StackInfo {
    StackInfo {
        number: stack.number,
        open: stack.open,
        members: stack
            .pull_requests
            .into_iter()
            .map(|member| StackMember {
                number: member.number,
                state: member.state,
                head_sha: member.head.sha,
            })
            .collect(),
    }
}

/// Folds the three feedback channels into the forge-neutral [`Feedback`].
///
/// Review state: the last reported non-empty state per reviewer wins, "last"
/// meaning last in `reviews` rather than by any timestamp - GitHub returns
/// reviews in chronological order, and this trusts that array order rather
/// than re-sorting on `submitted_at`, which is optional on the wire. A bare
/// COMMENTED event with no body does not displace an earlier verdict, then
/// any reviewer at CHANGES_REQUESTED makes the whole state
/// "changes_requested", else any APPROVED makes it "approved", else any
/// COMMENTED makes it "commented". Review bodies become items only when
/// non-empty; comments by the connected user are kept - they are part of the
/// thread, and filtering them would hide half the conversation.
fn build_feedback(
    reviews: Vec<ReviewResponse>,
    review_comments: Vec<ReviewCommentResponse>,
    issue_comments: Vec<IssueCommentResponse>,
) -> Feedback {
    use std::collections::BTreeMap;
    let mut latest: BTreeMap<String, String> = BTreeMap::new();
    let mut items = Vec::new();
    for review in &reviews {
        let login = review
            .user
            .as_ref()
            .map(|u| u.login.clone())
            .unwrap_or_default();
        let meaningful = matches!(
            review.state.as_str(),
            "APPROVED" | "CHANGES_REQUESTED" | "COMMENTED"
        );
        let body_empty = review.body.as_deref().unwrap_or("").trim().is_empty();
        if meaningful && !(review.state == "COMMENTED" && body_empty) {
            latest.insert(login.clone(), review.state.clone());
        }
        if !body_empty {
            items.push(crate::state::FeedbackItem {
                author: login,
                body: review.body.clone().unwrap_or_default(),
                path: None,
                line: None,
                submitted_at: review.submitted_at.clone().unwrap_or_default(),
                kind: crate::state::FeedbackKind::Review,
            });
        }
    }
    let review_state = if latest.values().any(|s| s == "CHANGES_REQUESTED") {
        Some("changes_requested".to_string())
    } else if latest.values().any(|s| s == "APPROVED") {
        Some("approved".to_string())
    } else if latest.values().any(|s| s == "COMMENTED") {
        Some("commented".to_string())
    } else {
        None
    };
    for comment in review_comments {
        items.push(crate::state::FeedbackItem {
            author: comment.user.map(|u| u.login).unwrap_or_default(),
            body: comment.body,
            path: comment.path,
            line: comment.line,
            submitted_at: comment.created_at.unwrap_or_default(),
            kind: crate::state::FeedbackKind::ReviewComment,
        });
    }
    for comment in issue_comments {
        items.push(crate::state::FeedbackItem {
            author: comment.user.map(|u| u.login).unwrap_or_default(),
            body: comment.body,
            path: None,
            line: None,
            submitted_at: comment.created_at.unwrap_or_default(),
            kind: crate::state::FeedbackKind::Comment,
        });
    }
    Feedback {
        review_state,
        items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three wire shapes of a tree entry: a blob names its sha, a
    /// deletion sends `"sha": null`, and inline text sends `content` with no
    /// `sha` key at all, since a null one beside it would delete the path.
    #[test]
    fn a_tree_entry_has_three_wire_shapes() {
        let entry = |sha, content| TreeEntryRequest {
            path: "a.md".to_string(),
            mode: "100644",
            kind: "blob",
            sha,
            content,
        };
        assert_eq!(
            serde_json::to_value(entry(Some(Some("b10b".to_string())), None)).unwrap(),
            serde_json::json!({"path": "a.md", "mode": "100644", "type": "blob", "sha": "b10b"})
        );
        assert_eq!(
            serde_json::to_value(entry(Some(None), None)).unwrap(),
            serde_json::json!({"path": "a.md", "mode": "100644", "type": "blob", "sha": null})
        );
        assert_eq!(
            serde_json::to_value(entry(None, Some("hi\n".to_string()))).unwrap(),
            serde_json::json!({"path": "a.md", "mode": "100644", "type": "blob", "content": "hi\n"})
        );
    }

    #[test]
    fn tree_batches_split_on_entries_and_on_bytes() {
        assert_eq!(tree_batches(&[]), vec![0..0]);
        assert_eq!(tree_batches(&[1, 2, 3]), vec![0..3]);
        assert_eq!(
            tree_batches(&vec![10; 2 * TREE_BATCH_ENTRIES + 1]),
            vec![
                0..TREE_BATCH_ENTRIES,
                TREE_BATCH_ENTRIES..2 * TREE_BATCH_ENTRIES,
                2 * TREE_BATCH_ENTRIES..2 * TREE_BATCH_ENTRIES + 1
            ]
        );
        let half = TREE_BATCH_BYTES / 2;
        assert_eq!(
            tree_batches(&[half, half, 1, half]),
            vec![0..2, 2..4],
            "exactly the cap fits, one byte more starts a new call"
        );
        assert_eq!(
            tree_batches(&[0, TREE_BATCH_BYTES + 1, 0]),
            vec![0..1, 1..2, 2..3],
            "an entry over the cap goes alone"
        );
    }

    #[test]
    fn the_byte_cap_counts_text_as_the_json_body_carries_it() {
        assert_eq!(json_escaped_len("abc"), 3);
        assert_eq!(json_escaped_len("a\nb"), 4);
        assert_eq!(json_escaped_len("\"\\\t"), 6);
        assert_eq!(json_escaped_len("\u{1}"), 6);
        assert_eq!(json_escaped_len("\u{e4}"), 2, "UTF-8 is sent as it is");
        for text in [
            "plain",
            "line\n\"quoted\"\t\\",
            "\u{0}\u{1f}\u{7f}",
            "Gr\u{fc}\u{df}e",
        ] {
            let json = serde_json::to_string(text).unwrap();
            assert_eq!(json_escaped_len(text), json.len() - 2, "{text:?}");
        }
    }

    /// GitHub.com's REST base, which `auth_base` maps to `https://github.com`
    /// and `authorized_apps_url` to the page below.
    const API: &str = "https://api.github.com";

    /// A `Retry-After` too large for a date is held at the latest instant,
    /// and a negative one at the earliest, instead of panicking the request.
    #[test]
    fn a_huge_retry_after_is_held_instead_of_panicking() {
        for huge in ["300000000000", "9223372036854775807"] {
            assert_eq!(parse_reset(None, Some(huge)), Some(Stamp::LATEST), "{huge}");
        }
        assert_eq!(
            parse_reset(None, Some("-9223372036854775808")),
            Some(Stamp::EARLIEST)
        );
        let soon = parse_reset(None, Some("60")).unwrap();
        assert!(soon > time::now() && soon < time::now() + time::seconds(120));
        assert_eq!(parse_reset(None, Some("soon")), None);
    }

    /// The applications page every fallback lands on for [`API`].
    const APPS_PAGE: &str = "https://github.com/settings/connections/applications";

    /// GitHub's SAML refusal body, verbatim.
    const SAML_BODY: &str = "Resource protected by organization SAML enforcement. \
         You must grant your OAuth token access to this organization.";

    /// GitHub's OAuth App restriction body, verbatim apart from the org name.
    const OAUTH_RESTRICTION_BODY: &str = "Although you appear to have the correct authorization credentials, the `acme` \
         organization has enabled OAuth App access restrictions, meaning that data access \
         to third-parties is limited.";

    /// `X-GitHub-SSO: partial-results; organizations=...` is GitHub reporting
    /// that some organizations were filtered OUT of an answer it did serve,
    /// not that this request was refused. Only the `required` form is a
    /// refusal, so this header on its own must classify nothing: relaxing the
    /// check to `sso_header.is_some()` would turn every partially served list
    /// into a single sign-on error naming an organization the caller never
    /// asked about.
    #[test]
    fn a_partial_results_sso_header_is_not_a_refusal() {
        let classified = organization_policy_error(
            API,
            Some("acme/brand-knowledge"),
            Some("partial-results; organizations=21955855,20582480"),
            "Not Found",
        );
        assert!(classified.is_none(), "{classified:?}");
    }

    /// A 403 with neither marker nor header stays unclassified, so the caller
    /// falls through to the plain `Api` error carrying GitHub's own words.
    #[test]
    fn an_unrelated_403_body_classifies_nothing() {
        let classified = organization_policy_error(
            API,
            Some("acme/brand-knowledge"),
            None,
            "Resource not accessible by personal access token",
        );
        assert!(classified.is_none(), "{classified:?}");
    }

    /// GitHub's own sentence for a refused fast-forward maps to the retryable
    /// variant, case-insensitively; every other 422 on the connected branch is
    /// a branch rule, carried verbatim.
    #[test]
    fn a_422_on_update_branch_is_a_fast_forward_refusal_or_a_branch_rule() {
        match update_branch_refusal("Update is not a fast forward", "main", "main") {
            RemoteError::NotFastForward { branch } => assert_eq!(branch, "main"),
            other => panic!("{other:?}"),
        }
        match update_branch_refusal("update is NOT A FAST FORWARD", "main", "main") {
            RemoteError::NotFastForward { .. } => {}
            other => panic!("{other:?}"),
        }
        for rule in [
            "Required status check \"ci\" is expected.",
            "At least 1 approving review is required by reviewers with write access.",
            "Changes must be made through a pull request.",
            "Repository rule violations found for refs/heads/main.",
        ] {
            match update_branch_refusal(rule, "main", "main") {
                RemoteError::BranchProtected { branch, message } => {
                    assert_eq!(branch, "main");
                    assert_eq!(message, rule);
                }
                other => panic!("{other:?}"),
            }
        }
        let text = update_branch_refusal(
            "Changes must be made through a pull request.",
            "main",
            "main",
        )
        .to_string();
        assert!(
            text.starts_with(
                "The branch main does not accept direct commits from you (Changes must be made through a pull request.)."
            ),
            "{text}"
        );
        assert!(text.contains("as_proposal: true"), "{text}");
    }

    /// A proposal domain's share branch is not the branch the `sharing`
    /// policy is about: a rules 422 there would tell a share that already
    /// is a proposal to share as a proposal, so it stays the generic
    /// answer. The fast-forward reading is the same on every branch, since a
    /// share branch that moved is exactly what it says.
    #[test]
    fn a_rules_422_on_a_share_branch_is_not_a_protected_connected_branch() {
        match update_branch_refusal(
            "Repository rule violations found for refs/heads/crystalline/share-eng-1.",
            "crystalline/share-eng-1",
            "main",
        ) {
            RemoteError::Api {
                status, message, ..
            } => {
                assert_eq!(status, 422);
                assert!(message.contains("Repository rule violations"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        match update_branch_refusal(
            "Update is not a fast forward",
            "crystalline/share-eng-1",
            "main",
        ) {
            RemoteError::NotFastForward { branch } => {
                assert_eq!(branch, "crystalline/share-eng-1");
            }
            other => panic!("{other:?}"),
        }
    }

    /// The browser page for a commit sits under the forge's own host, which
    /// the API base names: github.com for the public API, the server itself
    /// for a GitHub Enterprise Server `/api/v3` base.
    #[test]
    fn commit_url_is_the_browser_page_under_the_api_base() {
        let origin = OriginSpec {
            repo: "acme/knowledge".to_string(),
            subpath: None,
            branch: "main".to_string(),
        };
        let provider = GitHubProvider::new(None, None);
        assert_eq!(
            provider.commit_url(&origin, "9f2c1a7"),
            Some("https://github.com/acme/knowledge/commit/9f2c1a7".to_string())
        );
        let ghes = GitHubProvider::new(Some("https://github.example.com/api/v3".to_string()), None);
        assert_eq!(
            ghes.commit_url(&origin, "9f2c1a7"),
            Some("https://github.example.com/acme/knowledge/commit/9f2c1a7".to_string())
        );
    }

    /// Endpoints with no repository in scope (`current_user`) pass `None`,
    /// and GitHub does not always name the organization either. The message
    /// still has to read as a sentence, so both variants fall back to the
    /// literal `this` rather than rendering an empty name.
    #[test]
    fn an_unnamed_organization_falls_back_to_the_literal_this() {
        match organization_policy_error(API, None, None, SAML_BODY) {
            Some(RemoteError::SsoAuthorizationRequired { org, url }) => {
                assert_eq!(org, UNNAMED_ORG);
                assert_eq!(url, APPS_PAGE);
            }
            other => panic!("expected SsoAuthorizationRequired, got {other:?}"),
        }
        match organization_policy_error(API, None, None, OAUTH_RESTRICTION_BODY) {
            Some(RemoteError::OauthAppRestricted { org }) => assert_eq!(org, UNNAMED_ORG),
            other => panic!("expected OauthAppRestricted, got {other:?}"),
        }
    }

    /// The header is a trigger on its own, and it does not have to carry a
    /// url: a bare `required` still refuses, with the organization read off
    /// the repository and the applications page standing in for the url
    /// GitHub did not send.
    #[test]
    fn a_required_header_with_no_url_still_refuses_and_names_the_apps_page() {
        match organization_policy_error(API, Some("acme/brand-knowledge"), Some("required"), "") {
            Some(RemoteError::SsoAuthorizationRequired { org, url }) => {
                assert_eq!(org, "acme");
                assert_eq!(url, APPS_PAGE);
            }
            other => panic!("expected SsoAuthorizationRequired, got {other:?}"),
        }
    }

    /// A header parameter may legitimately arrive quoted. GitHub sends this
    /// one bare, but a quoted value must not reach the message with its
    /// quotes still attached, where it would break the link the person is
    /// meant to open.
    #[test]
    fn a_quoted_header_url_is_unquoted() {
        assert_eq!(
            sso_url("required; url=\"https://github.com/orgs/acme/sso?authorization_request=abc\"")
                .as_deref(),
            Some("https://github.com/orgs/acme/sso?authorization_request=abc")
        );
    }

    /// The organization comes off the url path, whatever rides behind it.
    #[test]
    fn the_org_is_read_from_the_sso_url_path() {
        assert_eq!(
            org_from_sso_url("https://github.com/orgs/acme-enterprise/sso?authorization_request=x")
                .as_deref(),
            Some("acme-enterprise")
        );
        assert_eq!(org_from_sso_url("https://github.com/settings"), None);
    }

    /// Every surface that takes a repository from a caller shares this one
    /// check, so its rules are pinned here rather than through any one of
    /// them: exactly one slash, both sides a real GitHub-legal segment.
    #[test]
    fn validate_repo_accepts_owner_name_and_refuses_everything_else() {
        for good in ["acme/kb", "my.repo/name", "a-b_c/d.e", ".github/actions"] {
            assert!(validate_repo(good).is_ok(), "{good}");
        }
        for bad in [
            "acme/kb/../../secret",
            "acme",
            "acme/kb/extra",
            "../acme/kb",
            "acme/..",
            "ac me/kb",
            "acme/.",
            "/kb",
            "acme/",
            "",
        ] {
            assert!(validate_repo(bad).is_err(), "{bad}");
        }
    }

    /// The path validator rejects every way N1 named to say "no real path
    /// component" - an empty or a `.`/`..` segment - and every way a caller
    /// could try to smuggle one past a naive check: a leading slash, a raw
    /// backslash and a literal `%` (which this module's own encoder would
    /// otherwise re-encode rather than treat as already-escaped). A middle
    /// slash still makes a real, empty segment and is still refused.
    #[test]
    fn validate_repo_path_rejects_traversal_and_smuggled_separators() {
        for good in ["domains/eng", "a", "a.b/c-d_e"] {
            assert!(validate_repo_path(good).is_ok(), "{good}");
        }
        for bad in [
            "/etc/passwd",
            "../../secret",
            "domains/../../secret",
            "a\\b",
            "a%b",
            "a/./b",
            "a//b",
            ".",
            "..",
            // A bare `/`, or one with more slashes behind it, is not the same
            // as an empty path: the leading-slash check runs on it before the
            // trailing slashes are trimmed away, so it is refused rather than
            // silently read as the repository root.
            "/",
            "///",
        ] {
            assert!(validate_repo_path(bad).is_err(), "{bad:?}");
        }
    }

    /// An empty path, or one that is nothing but a trailing slash, names the
    /// repository root and is accepted: both used to work before the traversal guard
    /// above tightened the rule, and a form field or a shell-completed folder
    /// name commonly ends in either shape.
    #[test]
    fn validate_repo_path_accepts_empty_and_trailing_slash_as_the_repo_root() {
        for good in ["", "domains/eng/", "a/"] {
            assert!(validate_repo_path(good).is_ok(), "{good:?}");
        }
    }
}
