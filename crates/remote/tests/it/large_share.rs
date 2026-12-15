//! A large share, sent through the real GitHub client to a fake GitHub.
//!
//! The fake answers the REST calls a direct share makes and keeps its
//! repository in a [`MockProvider`], so the commit a share writes is a real
//! one in the same graph the domain was subscribed from. It counts blob and
//! tree calls and the size of each tree body, which is what GitHub's limits
//! on content-creating requests are about: a share of thousands of text
//! files must travel inline in a few tree calls, not as one blob call per
//! file.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use crystalline_core::Sharing;
use crystalline_remote::github::{GitHubProvider, TREE_BATCH_BYTES, TREE_BATCH_ENTRIES};
use crystalline_remote::ops::{
    ProposeOutcome, ShareOptions, declared_reflection_mode, propose, subscribe,
};
use crystalline_remote::progress::{ShareProgress, ShareStep, reporting};
use crystalline_remote::provider::{HeadProbe, OriginSpec, Provider, TreeContent, TreeWrite};
use crystalline_remote::state::{OriginState, ProposedChange};
use crystalline_remote::{RemoteError, git_blob_sha};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::mock::MockProvider;

const REPO: &str = "team/knowledge";

const DIRECT_MANIFEST: &[u8] = b"---\ntype: manifest\ntitle: Brand\npermalink: manifest\nsharing: direct\n---\n\n## Scope\n\n- brand\n\n## When to Use\n\n- brand\n";

fn spec() -> OriginSpec {
    OriginSpec {
        repo: REPO.to_string(),
        subpath: None,
        branch: "main".to_string(),
    }
}

/// One `POST git/trees` the fake answered.
#[derive(Debug, Clone)]
struct TreeCall {
    base_tree: Option<String>,
    entries: usize,
    body_bytes: usize,
    answer: String,
}

/// What the fake saw, besides the repository the mock keeps.
#[derive(Default)]
struct Seen {
    blob_posts: usize,
    tree_calls: Vec<TreeCall>,
    commit_bodies: Vec<Value>,
    ref_updates: usize,
    unknown: Vec<String>,
    /// Answers the fake gives before it serves a request again, one per
    /// request, as a status and the headers GitHub sends with a limit.
    limits: Vec<(StatusCode, Vec<(&'static str, String)>)>,
    /// The message a limit answer carries, "slow down" when unset.
    limit_message: Option<&'static str>,
    /// Requests the fake received, the limited ones included.
    requests: usize,
    /// A share's progress, read as each tree call comes in.
    progress: Option<Arc<ShareProgress>>,
    /// The files the progress counted as sent when each tree call came in.
    sent_at_tree_calls: Vec<usize>,
}

struct Fake {
    mock: Arc<MockProvider>,
    seen: Mutex<Seen>,
}

fn failed(e: RemoteError) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        axum::Json(json!({"message": e.to_string()})),
    )
        .into_response()
}

fn ok(body: Value) -> Response {
    (StatusCode::OK, axum::Json(body)).into_response()
}

fn created(body: Value) -> Response {
    (StatusCode::CREATED, axum::Json(body)).into_response()
}

/// The REST calls a direct share makes, answered from the mock. Anything
/// else is recorded and refused, so a test names the call it did not expect.
async fn handle(
    State(fake): State<Arc<Fake>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (limited, message) = {
        let mut seen = fake.seen.lock().unwrap();
        seen.requests += 1;
        let message = seen.limit_message.unwrap_or("slow down");
        if seen.limits.is_empty() {
            (None, message)
        } else {
            (Some(seen.limits.remove(0)), message)
        }
    };
    if let Some((status, headers)) = limited {
        let mut response = (status, axum::Json(json!({ "message": message }))).into_response();
        for (name, value) in headers {
            response.headers_mut().insert(name, value.parse().unwrap());
        }
        return response;
    }
    let origin = spec();
    let mock = &fake.mock;
    let prefix = format!("/repos/{REPO}");
    let tail = uri.path().strip_prefix(&prefix).unwrap_or("").to_string();
    let json_body = || serde_json::from_slice::<Value>(&body).unwrap();

    if let Some(branch) = tail.strip_prefix("/git/ref/heads/")
        && method == Method::GET
    {
        let mut probe_origin = origin.clone();
        probe_origin.branch = branch.to_string();
        let etag = headers
            .get("if-none-match")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        return match mock.branch_head(&probe_origin, etag.as_deref()).await {
            Ok(HeadProbe::Unchanged) => StatusCode::NOT_MODIFIED.into_response(),
            Ok(HeadProbe::Changed { head, etag }) => {
                let mut response = ok(json!({"object": {"sha": head}}));
                if let Some(etag) = etag {
                    response.headers_mut().insert("etag", etag.parse().unwrap());
                }
                response
            }
            Err(e) => failed(e),
        };
    }
    if tail == "/git/blobs" && method == Method::POST {
        fake.seen.lock().unwrap().blob_posts += 1;
        let body = json_body();
        let content = BASE64.decode(body["content"].as_str().unwrap()).unwrap();
        return match mock.create_blob(&origin, &content).await {
            Ok(sha) => created(json!({"sha": sha})),
            Err(e) => failed(e),
        };
    }
    if let Some(sha) = tail.strip_prefix("/git/commits/")
        && method == Method::GET
    {
        // The mock builds a tree on a commit or on a tree, so the tree of a
        // commit can be named by the commit itself.
        return ok(json!({"sha": sha, "tree": {"sha": sha}}));
    }
    if tail == "/git/trees" && method == Method::POST {
        {
            let mut seen = fake.seen.lock().unwrap();
            if let Some(sent) = seen.progress.as_ref().map(|p| p.files_sent()) {
                seen.sent_at_tree_calls.push(sent);
            }
        }
        let parsed = json_body();
        let writes: Vec<TreeWrite> = parsed["tree"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| TreeWrite {
                path: entry["path"].as_str().unwrap().to_string(),
                write: match (entry.get("content"), entry.get("sha")) {
                    (Some(content), None) => {
                        let content = content.as_str().unwrap().to_string();
                        // GitHub names the blob after the text it got; the
                        // mock works the sha out again and never trusts it.
                        TreeContent::Text {
                            blob_sha: git_blob_sha(content.as_bytes()),
                            content,
                        }
                    }
                    (None, Some(Value::String(sha))) => TreeContent::Blob {
                        blob_sha: sha.clone(),
                    },
                    (None, Some(Value::Null)) => TreeContent::Delete,
                    other => panic!("a tree entry of no known shape: {other:?}"),
                },
            })
            .collect();
        let base_tree = parsed["base_tree"].as_str().map(str::to_string);
        let tree = match &base_tree {
            Some(base) => mock.create_tree(&origin, base, &writes).await,
            None => mock.create_root_tree(&origin, &writes).await,
        };
        return match tree {
            Ok(sha) => {
                fake.seen.lock().unwrap().tree_calls.push(TreeCall {
                    base_tree,
                    entries: writes.len(),
                    body_bytes: body.len(),
                    answer: sha.clone(),
                });
                created(json!({"sha": sha}))
            }
            Err(e) => failed(e),
        };
    }
    if tail == "/git/commits" && method == Method::POST {
        let parsed = json_body();
        fake.seen.lock().unwrap().commit_bodies.push(parsed.clone());
        let parents: Vec<String> = parsed["parents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap().to_string())
            .collect();
        return match mock
            .create_commit(
                &origin,
                parsed["message"].as_str().unwrap(),
                parsed["tree"].as_str().unwrap(),
                &parents,
            )
            .await
        {
            Ok(sha) => created(json!({"sha": sha})),
            Err(e) => failed(e),
        };
    }
    if let Some(branch) = tail.strip_prefix("/git/refs/heads/")
        && method == Method::PATCH
    {
        fake.seen.lock().unwrap().ref_updates += 1;
        let parsed = json_body();
        return match mock
            .update_branch(
                &origin,
                branch,
                parsed["sha"].as_str().unwrap(),
                parsed["force"].as_bool().unwrap_or(false),
            )
            .await
        {
            Ok(()) => ok(json!({"ref": format!("refs/heads/{branch}")})),
            Err(e) => failed(e),
        };
    }
    fake.seen
        .lock()
        .unwrap()
        .unknown
        .push(format!("{method} {}", uri.path()));
    (
        StatusCode::NOT_IMPLEMENTED,
        axum::Json(json!({"message": "not in the fake"})),
    )
        .into_response()
}

/// Starts the fake on an ephemeral localhost port, returning it and a client
/// pointed at it.
async fn serve(mock: Arc<MockProvider>) -> (Arc<Fake>, GitHubProvider) {
    let fake = Arc::new(Fake {
        mock,
        seen: Mutex::new(Seen::default()),
    });
    // Tree bodies run up to the 4 MiB cap and a blob past it, both over
    // axum's default body limit.
    let router = Router::new()
        .fallback(handle)
        .layer(DefaultBodyLimit::disable())
        .with_state(fake.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (
        fake,
        GitHubProvider::new(Some(format!("http://{addr}")), None),
    )
}

fn write(path: &std::path::Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

struct Domain {
    _work: tempfile::TempDir,
    _state: tempfile::TempDir,
    root: std::path::PathBuf,
    state_dir: std::path::PathBuf,
}

/// A direct domain with `existing` files in its repository, subscribed
/// through the mock.
async fn direct_domain(mock: &MockProvider, existing: &BTreeMap<String, Vec<u8>>) -> Domain {
    let mut files = existing.clone();
    files.insert("MANIFEST.md".to_string(), DIRECT_MANIFEST.to_vec());
    let c1 = mock.add_commit(files, None);
    mock.set_branch("main", &c1);
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let root = work.path().join("domain");
    let state_dir = state.path().join("origin");
    subscribe(mock, &spec(), &root, &state_dir, declared_reflection_mode)
        .await
        .expect("subscribe should succeed");
    Domain {
        _work: work,
        _state: state,
        root,
        state_dir,
    }
}

async fn share_direct(provider: &dyn Provider, domain: &Domain) -> ProposeOutcome {
    propose(
        provider,
        &spec(),
        &domain.root,
        "Brand",
        &domain.state_dir,
        ShareOptions {
            sharing: Sharing::Direct,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_share_of_3000_text_files_makes_no_blob_calls_and_few_tree_calls() {
    // 1600 files on the branch: 1400 of them change and 200 are deleted,
    // and 1600 new ones come in, so 3000 files are written.
    let existing: BTreeMap<String, Vec<u8>> = (0..1600)
        .map(|i| {
            (
                format!("notes/old-{i:04}.md"),
                format!("old {i}\n").into_bytes(),
            )
        })
        .collect();
    let mock = Arc::new(MockProvider::new());
    let domain = direct_domain(&mock, &existing).await;
    let mut expected: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for i in 0..1400 {
        let path = format!("notes/old-{i:04}.md");
        let content = format!("---\ntitle: \"Old {i}\"\n---\n\nchanged {i}\n").into_bytes();
        write(&domain.root.join(&path), &content);
        expected.insert(path, content);
    }
    let deleted: Vec<String> = (1400..1600)
        .map(|i| format!("notes/old-{i:04}.md"))
        .collect();
    for path in &deleted {
        std::fs::remove_file(domain.root.join(path)).unwrap();
    }
    for i in 0..1600 {
        let path = format!("notes/new-{i:04}.md");
        // Plain text, Windows line ends and a byte order mark: all three
        // must reach GitHub byte for byte.
        let content = match i % 3 {
            0 => format!("# New {i}\n\nGr\u{fc}\u{df}e and a tab\there.\n"),
            1 => format!("# New {i}\r\n\r\nWindows line ends.\r\n"),
            _ => format!("\u{feff}# New {i}\n\nA byte order mark.\n"),
        }
        .into_bytes();
        write(&domain.root.join(&path), &content);
        expected.insert(path, content);
    }
    assert_eq!(expected.len(), 3000);

    let (fake, provider) = serve(mock.clone()).await;
    let outcome = share_direct(&provider, &domain).await;
    let report = match outcome {
        ProposeOutcome::Committed(report) => report,
        other => panic!("expected Committed, got {other:?}"),
    };

    let seen = fake.seen.lock().unwrap();
    assert!(
        seen.unknown.is_empty(),
        "calls the fake does not serve: {:?}",
        seen.unknown
    );
    assert_eq!(seen.blob_posts, 0, "text needs no blob call");
    let entries = 3000 + deleted.len();
    assert!(
        seen.tree_calls.len() >= entries.div_ceil(TREE_BATCH_ENTRIES),
        "{} tree calls for {entries} entries",
        seen.tree_calls.len()
    );
    assert!(seen.tree_calls.len() <= 5, "{:?}", seen.tree_calls.len());
    assert_eq!(
        seen.tree_calls.iter().map(|c| c.entries).sum::<usize>(),
        entries,
        "every write went out once"
    );
    for call in &seen.tree_calls {
        assert!(call.entries <= TREE_BATCH_ENTRIES, "{call:?}");
        assert!(call.body_bytes < TREE_BATCH_BYTES + 256 * 1024, "{call:?}");
    }
    for pair in seen.tree_calls.windows(2) {
        assert_eq!(pair[1].base_tree.as_deref(), Some(pair[0].answer.as_str()));
    }
    assert_eq!(seen.commit_bodies.len(), 1);
    assert_eq!(seen.ref_updates, 1);
    let last_tree = &seen.tree_calls.last().unwrap().answer;
    assert_eq!(seen.commit_bodies[0]["tree"], last_tree.as_str());

    let tree = mock.commit_tree(&report.sha).unwrap();
    for (path, content) in &expected {
        assert_eq!(tree.get(path), Some(content), "{path}");
    }
    for path in &deleted {
        assert!(!tree.contains_key(path), "{path} was deleted");
    }
    assert_eq!(mock.branch_commit("main").unwrap(), report.sha);
    let crlf = &expected["notes/new-0001.md"];
    assert!(crlf.windows(2).any(|w| w == b"\r\n"));
    assert_eq!(tree.get("notes/new-0001.md"), Some(crlf));
    let bom = &expected["notes/new-0002.md"];
    assert!(bom.starts_with(b"\xef\xbb\xbf"));
    assert_eq!(tree.get("notes/new-0002.md"), Some(bom));

    // The sha the fake gave each text, worked out from what it received,
    // is the one the share sent.
    for call in &seen.tree_calls {
        for (path, sha) in mock.tree_writes(&call.answer).unwrap() {
            let want = expected.get(&path).map(|bytes| git_blob_sha(bytes));
            assert_eq!(sha, want, "{path}");
        }
    }

    // What the share recorded is what the commit carries, blob shas
    // included.
    let state = OriginState::load(&domain.state_dir).unwrap().unwrap();
    let record = state.direct_shares.last().unwrap();
    assert_eq!(record.files.len(), 3200);
    for file in &record.files {
        match file.change {
            ProposedChange::Deleted => assert_eq!(file.blob_sha, None, "{}", file.path),
            _ => assert_eq!(
                file.blob_sha.as_deref(),
                Some(git_blob_sha(&expected[&file.path]).as_str()),
                "{}",
                file.path
            ),
        }
    }
}

/// `count` text writes of `size` bytes each, plus `deletes` deletions.
fn text_writes(count: usize, size: usize, deletes: usize) -> Vec<TreeWrite> {
    let mut writes: Vec<TreeWrite> = (0..count)
        .map(|i| {
            let mut content = format!("file {i}\n");
            content.push_str(&"x".repeat(size.saturating_sub(content.len())));
            TreeWrite {
                path: format!("notes/f-{i:05}.md"),
                write: TreeContent::Text {
                    blob_sha: git_blob_sha(content.as_bytes()),
                    content,
                },
            }
        })
        .collect();
    writes.extend((0..deletes).map(|i| TreeWrite {
        path: format!("notes/gone-{i:05}.md"),
        write: TreeContent::Delete,
    }));
    writes
}

/// A repository holding the files the deletions of [`text_writes`] name.
fn base_commit(mock: &MockProvider, deletes: usize) -> String {
    let files = (0..deletes)
        .map(|i| (format!("notes/gone-{i:05}.md"), b"gone\n".to_vec()))
        .collect();
    mock.add_commit(files, None)
}

/// A share counts a file as sent when the tree call that carried it
/// returned, so a share of many files shows its progress batch by batch.
#[tokio::test]
async fn a_share_counts_its_files_as_each_tree_call_returns() {
    let mock = Arc::new(MockProvider::new());
    let domain = direct_domain(&mock, &BTreeMap::new()).await;
    let files = TREE_BATCH_ENTRIES * 2 + 5;
    for i in 0..files {
        write(
            &domain.root.join(format!("notes/n-{i:05}.md")),
            format!("# Note {i}\n").as_bytes(),
        );
    }
    let (fake, provider) = serve(mock.clone()).await;
    let progress = Arc::new(ShareProgress::default());
    fake.seen.lock().unwrap().progress = Some(progress.clone());

    let outcome = reporting(progress.clone(), share_direct(&provider, &domain)).await;
    assert!(
        matches!(outcome, ProposeOutcome::Committed(_)),
        "{outcome:?}"
    );
    assert_eq!(
        fake.seen.lock().unwrap().sent_at_tree_calls,
        vec![0, TREE_BATCH_ENTRIES, TREE_BATCH_ENTRIES * 2]
    );
    assert_eq!(progress.files_total(), files);
    assert_eq!(progress.files_sent(), files);
    assert_eq!(progress.step(), ShareStep::Committing);
}

#[tokio::test]
async fn batches_chain_their_base_tree() {
    let mock = Arc::new(MockProvider::new());
    let c1 = base_commit(&mock, 300);
    let (fake, provider) = serve(mock.clone()).await;

    let writes = text_writes(2500, 20, 300);
    let tree = provider.create_tree(&spec(), &c1, &writes).await.unwrap();

    {
        let seen = fake.seen.lock().unwrap();
        let calls = &seen.tree_calls;
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert_eq!(calls[0].base_tree.as_deref(), Some(c1.as_str()));
        for pair in calls.windows(2) {
            assert_eq!(pair[1].base_tree.as_deref(), Some(pair[0].answer.as_str()));
        }
        assert_eq!(tree, calls.last().unwrap().answer);
        assert_eq!(seen.blob_posts, 0);
    }

    // The last tree holds every write; a batch boundary lost none.
    let commit = mock
        .create_commit(&spec(), "m", &tree, &[c1])
        .await
        .unwrap();
    let files = mock.commit_tree(&commit).unwrap();
    assert_eq!(files.len(), 2500);
    for write in &writes {
        match &write.write {
            TreeContent::Text { content, .. } => {
                assert_eq!(files.get(&write.path), Some(&content.as_bytes().to_vec()))
            }
            _ => assert!(!files.contains_key(&write.path)),
        }
    }
}

#[tokio::test]
async fn large_texts_split_a_share_on_bytes() {
    let mock = Arc::new(MockProvider::new());
    let c1 = base_commit(&mock, 0);
    let (fake, provider) = serve(mock.clone()).await;

    // Five texts of 1.5 MiB: two fit under the cap, a third does not.
    let writes = text_writes(5, 3 * 1024 * 1024 / 2, 0);
    let tree = provider.create_tree(&spec(), &c1, &writes).await.unwrap();

    let seen = fake.seen.lock().unwrap();
    let entries: Vec<usize> = seen.tree_calls.iter().map(|c| c.entries).collect();
    assert_eq!(entries, vec![2, 2, 1]);
    for call in &seen.tree_calls {
        assert!(call.body_bytes < TREE_BATCH_BYTES + 64 * 1024, "{call:?}");
    }
    assert_eq!(seen.blob_posts, 0);
    assert_eq!(tree, seen.tree_calls.last().unwrap().answer);
}

#[tokio::test]
async fn a_text_larger_than_the_byte_cap_goes_as_a_blob() {
    let mock = Arc::new(MockProvider::new());
    let c1 = base_commit(&mock, 0);
    let (fake, provider) = serve(mock.clone()).await;

    let mut writes = text_writes(1, TREE_BATCH_BYTES + 10, 0);
    writes.extend(text_writes(2, 10, 0).into_iter().map(|mut w| {
        w.path = format!("small/{}", w.path);
        w
    }));
    let tree = provider.create_tree(&spec(), &c1, &writes).await.unwrap();

    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.blob_posts, 1, "the large text went as a blob");
    assert_eq!(seen.tree_calls.len(), 1, "{:?}", seen.tree_calls);
    drop(seen);
    let recorded = mock.tree_writes(&tree).unwrap();
    for (write, (path, sha)) in writes.iter().zip(&recorded) {
        assert_eq!(&write.path, path);
        assert_eq!(write.write.blob_sha(), sha.as_deref(), "{path}");
    }
}

fn retry_after(seconds: u64) -> (StatusCode, Vec<(&'static str, String)>) {
    (
        StatusCode::TOO_MANY_REQUESTS,
        vec![("retry-after", seconds.to_string())],
    )
}

#[tokio::test]
async fn a_secondary_limit_with_a_short_retry_after_is_waited_out() {
    let mock = Arc::new(MockProvider::new());
    let (fake, provider) = serve(mock).await;
    fake.seen.lock().unwrap().limits = vec![retry_after(0), retry_after(0)];
    let started = std::time::Instant::now();
    let sha = provider
        .create_blob(&spec(), b"hello")
        .await
        .expect("a short limit is waited out");
    assert_eq!(sha, git_blob_sha(b"hello"));
    assert_eq!(fake.seen.lock().unwrap().requests, 3);
    // Nothing asked for beyond the jitter, which stays under 1 s a wait.
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
}

#[tokio::test]
async fn a_limit_reset_beyond_two_minutes_fails_at_once_with_the_time() {
    let mock = Arc::new(MockProvider::new());
    let (fake, provider) = serve(mock).await;
    let reset = crystalline_core::time::now().unix_seconds() + 3600;
    fake.seen.lock().unwrap().limits = vec![(
        StatusCode::FORBIDDEN,
        vec![
            ("x-ratelimit-remaining", "0".to_string()),
            ("x-ratelimit-reset", reset.to_string()),
        ],
    )];
    let started = std::time::Instant::now();
    let error = provider.create_blob(&spec(), b"hello").await.unwrap_err();
    match error {
        RemoteError::RateLimited {
            reset: Some(at),
            answer: Some(_),
        } => assert_eq!(at.unix_seconds(), reset),
        other => panic!("expected the limit with its time, got {other:?}"),
    }
    assert_eq!(fake.seen.lock().unwrap().requests, 1);
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[tokio::test]
async fn waits_stop_after_five() {
    let mock = Arc::new(MockProvider::new());
    let (fake, provider) = serve(mock).await;
    fake.seen.lock().unwrap().limits = (0..10).map(|_| retry_after(0)).collect();
    let error = provider.create_blob(&spec(), b"hello").await.unwrap_err();
    assert!(
        matches!(error, RemoteError::RateLimited { .. }),
        "{error:?}"
    );
    // The first try and five retries, then the sixth answer is the error.
    assert_eq!(fake.seen.lock().unwrap().requests, 6);
}

const SECONDARY: &str =
    "You have exceeded a secondary rate limit. Please wait a few minutes before you try again.";

/// GitHub may send a secondary limit as a bare 403 with no wait in its
/// headers; only its message names it. It is waited out like any short
/// limit, and the call then goes through.
#[tokio::test]
async fn a_secondary_limit_without_headers_is_waited_out() {
    let mock = Arc::new(MockProvider::new());
    let (fake, provider) = serve(mock).await;
    let provider = provider.with_secondary_limit_wait(std::time::Duration::ZERO);
    {
        let mut seen = fake.seen.lock().unwrap();
        seen.limit_message = Some(SECONDARY);
        seen.limits = vec![
            (StatusCode::FORBIDDEN, vec![]),
            (StatusCode::TOO_MANY_REQUESTS, vec![]),
        ];
    }
    let sha = provider
        .create_blob(&spec(), b"hello")
        .await
        .expect("a secondary limit is waited out");
    assert_eq!(sha, git_blob_sha(b"hello"));
    assert_eq!(fake.seen.lock().unwrap().requests, 3);
}

/// After the waits the secondary limit is the error: a rate limit that
/// passes, never a refusal of the write.
#[tokio::test]
async fn a_secondary_limit_after_the_waits_is_a_rate_limit() {
    let mock = Arc::new(MockProvider::new());
    let (fake, provider) = serve(mock).await;
    let provider = provider.with_secondary_limit_wait(std::time::Duration::ZERO);
    {
        let mut seen = fake.seen.lock().unwrap();
        seen.limit_message = Some(SECONDARY);
        seen.limits = (0..10).map(|_| (StatusCode::FORBIDDEN, vec![])).collect();
    }
    let before = crystalline_core::time::now();
    let error = provider.create_blob(&spec(), b"hello").await.unwrap_err();
    match &error {
        RemoteError::RateLimited {
            reset: Some(reset),
            answer: Some(answer),
        } => {
            assert!(
                reset.unix_seconds() >= before.unix_seconds() + 59,
                "{reset:?}"
            );
            assert_eq!(answer.status, 403);
            assert_eq!(answer.message, SECONDARY);
        }
        other => panic!("expected a rate limit, got {other:?}"),
    }
    assert!(error.is_temporary(), "{error:?}");
    assert_eq!(fake.seen.lock().unwrap().requests, 6);
}

/// A wait the headers name wins over a secondary-limit body: a long
/// `retry-after` fails at once with GitHub's own reset, as before.
#[tokio::test]
async fn a_named_long_wait_wins_over_a_secondary_limit_body() {
    let mock = Arc::new(MockProvider::new());
    let (fake, provider) = serve(mock).await;
    {
        let mut seen = fake.seen.lock().unwrap();
        seen.limit_message = Some(SECONDARY);
        seen.limits = vec![(
            StatusCode::FORBIDDEN,
            vec![("retry-after", "300".to_string())],
        )];
    }
    let before = crystalline_core::time::now().unix_seconds();
    let started = std::time::Instant::now();
    let error = provider.create_blob(&spec(), b"hello").await.unwrap_err();
    match &error {
        RemoteError::RateLimited {
            reset: Some(reset),
            answer: Some(_),
        } => {
            let ahead = reset.unix_seconds() - before;
            assert!((298..=302).contains(&ahead), "{ahead}");
        }
        other => panic!("expected a rate limit, got {other:?}"),
    }
    assert_eq!(fake.seen.lock().unwrap().requests, 1);
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}
