//! The history of a page: the commits of one engram on the tracked branch,
//! or of one Reflection page on the backup branch, the text of one of them
//! beside the one before, and bringing an old text back.
//!
//! **Rights first.** Every verb here reads the page as it is now, for this
//! caller, through the verb that shows it. Who may not read it gets that
//! verb's own answer, before the cache or GitHub is asked anything. An old
//! Reflection text comes without the page's record (who changed it, when and
//! from which sources), for everybody.
//!
//! **Few calls.** A list costs one call, a version at most two reads and one
//! more list. What was read stays in memory ([`cache`]) for every reader.
//! Only a commit from this page's own list is ever read, so an open proposal
//! or another branch cannot be opened through here.
//!
//! A reader never sees what GitHub answered about the repository: the reason
//! goes to the log, and the answer is a sentence.

use std::future::Future;

use crystalline_core::reflection as r;
use crystalline_remote::backup_message::{self, SOMEONE};
use crystalline_remote::changes::matches_base_as_lf;
use crystalline_remote::provider::FileCommit;
use crystalline_remote::reflections_backup as backup;
use crystalline_remote::state::OriginState;

use self::cache::{ListKey, Row, Rows, Text, TextKey};
use super::backup_editors::{public_name, shows_login};
use super::reflection::ReflectionAccess;
use super::*;
use crate::params::ReadParams;
use crate::scope::{ReflectionCaller, ReflectionRight, Scope};

mod cache;
mod changes;
mod restore;
mod version;

pub(crate) use cache::HistoryCache;

/// How many commits one page of the list holds.
const PER_PAGE: u32 = 20;

/// The longest first line of a message that is shown, in characters.
const MAX_MESSAGE: usize = 300;

const SIGN_IN: &str = "the history of a page is for people who are signed in; sign in to see it";
const NO_VERSION: &str = "no such version of this page";
const NOT_NOW: &str = "GitHub does not answer right now, so the history of this page cannot be shown; try again in a few minutes. The page itself is not affected.";
const UNREADABLE: &str = "The history of this page cannot be read from GitHub. The page itself is not affected. An admin finds the reason in the server's log.";

const HELD: &str = "The page is not in the backup on GitHub, because it cites a domain fewer people may read. Settle its sources, and the next backup takes it along.";

const HELD_UNREADABLE: &str = "The page is not in the backup on GitHub, because its frontmatter cannot be read in full and may hide a source. Correct it in the page's file, and the next backup takes the page along.";

/// Which page's history.
#[derive(Debug, Clone, Copy)]
pub enum HistoryPage<'a> {
    /// An engram, by its permalink.
    Engram(&'a str),
    /// A Reflection page, by its path inside the Reflection.
    Reflection(&'a str),
}

/// The page as this caller reads it now.
struct Page {
    domain: String,
    kind: Kind,
}

enum Kind {
    Engram {
        /// The path below the domain root.
        path: String,
        permalink: String,
        status: String,
        /// What this caller reads: their own draft where they have one.
        content: String,
        checksum: String,
        /// The text is somebody else's draft that was shared with them.
        granted: bool,
    },
    Reflection {
        inner: String,
        access: ReflectionAccess,
        /// The file as stored.
        text: String,
    },
}

/// Where the history of a page is.
struct Track {
    origin: OriginSpec,
    /// The page's path in the repository.
    path: String,
    /// The commit the list starts at; `None` when nothing is there yet.
    reference: Option<String>,
    /// Whether that commit holds the page. When it does not, the newest
    /// commit of the list is the one that took the page away.
    present: bool,
    /// Whether the page differs from what that commit holds.
    newer_here: bool,
}

/// Whether `caller` is a person who is signed in: nobody else gets a history.
fn reads_history(caller: &ReflectionCaller) -> bool {
    matches!(caller.scope, Scope::User { .. } | Scope::Unrestricted)
        && !caller.author.agent
        && !caller.open_tier
}

impl Engine {
    /// Whether [`Engine::page_history`] answers `caller` with a connected
    /// history for a page of `domain` that they may read. From what this
    /// server knows, without a call to GitHub or a question to the index, so
    /// a listing can ask it for every row.
    pub fn offers_history(&self, domain: &str, caller: &ReflectionCaller) -> bool {
        reads_history(caller)
            && !self.mounted_for(domain, caller)
            && self.has_history(domain).unwrap_or(false)
    }

    /// Whether the pages of `domain` have a history: GitHub is switched on
    /// here and the domain is connected to it.
    fn has_history(&self, domain: &str) -> Result<bool> {
        let enabled = self.config.read().unwrap().github_enabled();
        Ok(enabled && self.domain_has_origin(domain)?)
    }

    /// Whether `domain` is one of the owner's on a connected server.
    fn mounted_for(&self, domain: &str, caller: &ReflectionCaller) -> bool {
        caller.reaches_mounts
            && caller_is_owner(&caller.scope)
            && self.mounted_key(domain).is_some()
    }

    /// Page `n` (from 1) of the versions of `page`, newest first.
    pub async fn page_history(
        &self,
        domain: &str,
        page: HistoryPage<'_>,
        n: u32,
        caller: &ReflectionCaller,
    ) -> Result<Value> {
        let page = self.history_page(domain, page, caller).await?;
        let Some((page, track)) = self.history_track(page)? else {
            return Ok(json!({ "connected": false, "versions": [], "more": false }));
        };
        let n = n.max(1);
        let mut versions = Vec::new();
        let mut more = false;
        if track.reference.is_some() {
            let list = self.history_rows(&page, &track, n).await?;
            more = list.full;
            let links = page.shows_links();
            let mut known = HashMap::new();
            for (index, row) in list.rows.iter().enumerate() {
                if !self.is_version(&track, n, index, row) {
                    continue;
                }
                let authors = match &page.kind {
                    Kind::Engram { .. } => self.commit_authors(row, &mut known).await,
                    Kind::Reflection { .. } => row.editors.clone(),
                };
                let server_backup =
                    matches!(page.kind, Kind::Reflection { .. }) && authors.is_empty();
                versions.push(json!({
                    "commit": row.sha,
                    "at": (!row.at.is_empty()).then_some(&row.at),
                    "authors": authors,
                    "server_backup": server_backup,
                    "message": row.message,
                    "url": row.url.as_ref().filter(|_| links),
                }));
            }
        }
        let mut answer = json!({ "connected": true, "versions": versions, "more": more });
        match &page.kind {
            Kind::Engram { .. } => answer["newer_here"] = json!(track.newer_here),
            // That a page waits here says something about its sources, so
            // only who settles them learns it.
            Kind::Reflection {
                inner,
                access,
                text,
            } if access.right >= ReflectionRight::Curate => {
                let held = self
                    .reflection_backup_held_back(&page.domain)
                    .contains(inner);
                answer["newer_here"] = json!(track.newer_here);
                // A file that is not UTF-8 is held back too, and no reader
                // gets this far with it.
                let why = if r::provenance_unreadable(text) {
                    HELD_UNREADABLE
                } else {
                    HELD
                };
                answer["held"] = json!(held.then_some(why));
            }
            Kind::Reflection { .. } => {}
        }
        Ok(answer)
    }

    /// `page` as `caller` reads it now, or the refusal its own read gives.
    /// `None` for the owner's page on a connected server, whose history is
    /// not here.
    async fn history_page(
        &self,
        domain: &str,
        page: HistoryPage<'_>,
        caller: &ReflectionCaller,
    ) -> Result<Option<Page>> {
        // Before anything is looked up, so these words are the same for a
        // page, a missing page and a domain nobody registered.
        if !reads_history(caller) {
            return Err(EngineError::Forbidden(SIGN_IN.into()));
        }
        if self.mounted_for(domain, caller) {
            return Ok(None);
        }
        match page {
            HistoryPage::Engram(identifier) => {
                let p = ReadParams {
                    identifier: identifier.to_string(),
                    domain: Some(domain.to_string()),
                    share_link: None,
                    include_images: None,
                };
                let read = boxed(|| self.read_engram_stored(&p, &caller.scope)).await?;
                let field = |key: &str| read[key].as_str().unwrap_or_default().to_string();
                Ok(Some(Page {
                    domain: field("domain"),
                    kind: Kind::Engram {
                        path: field("path"),
                        permalink: field("permalink"),
                        status: field("status"),
                        content: field("content"),
                        checksum: field("checksum"),
                        granted: read.get("draft_owner").is_some(),
                    },
                }))
            }
            HistoryPage::Reflection(inner) => {
                let (access, text) = self.stored_reflection(domain, inner, caller).await?;
                Ok(Some(Page {
                    domain: domain.to_string(),
                    kind: Kind::Reflection {
                        inner: inner.to_string(),
                        access,
                        text,
                    },
                }))
            }
        }
    }

    /// Where the history of `page` is, from what this server knows without a
    /// call. `None` when the domain has none: it is not connected to GitHub.
    fn history_track(&self, page: Option<Page>) -> Result<Option<(Page, Track)>> {
        let Some(page) = page else { return Ok(None) };
        if !self.has_history(&page.domain)? {
            return Ok(None);
        }
        let (origin, _root, state_dir) = self.origin_spec_for_domain(&page.domain)?;
        let subpath = subpath(&origin);
        let track = match &page.kind {
            Kind::Engram { path, content, .. } => {
                let state =
                    OriginState::load(&state_dir).map_err(|e| self.history_refusal(e.into()))?;
                let repo_path = ops::to_repo_relative(path, subpath);
                let Some(state) = state else {
                    return Ok(Some((page, Track::empty(origin, repo_path, false))));
                };
                let stamp = state.files.get(path);
                let same = stamp.is_some_and(|stamp| {
                    stamp.sha256 == sha256_hex(content.as_bytes())
                        || matches_base_as_lf(&state_dir, path, stamp, content.as_bytes())
                });
                Track {
                    path: repo_path,
                    present: stamp.is_some(),
                    newer_here: !same,
                    reference: Some(state.base_commit).filter(|sha| !sha.is_empty()),
                    origin,
                }
            }
            Kind::Reflection {
                inner,
                access,
                text,
            } => {
                // As the backup names it: with the folder as it is spelled
                // on disk.
                let rel = slash_rel(&access.root, &access.abs(inner));
                let path = ops::to_repo_relative(&rel, subpath);
                let state = backup::load(&state_dir);
                let kept = state.files.get(&path);
                Track {
                    present: kept.is_some(),
                    newer_here: kept != Some(&sha256_hex(text.as_bytes())),
                    reference: state.head,
                    path,
                    origin,
                }
            }
        };
        Ok(Some((page, track)))
    }

    /// Whether the commit at `index` of list page `n` is a version of the
    /// page. One that took the page away is not: the newest one is known
    /// from what this server knows, an older one once it was read.
    fn is_version(&self, track: &Track, n: u32, index: usize, row: &Row) -> bool {
        let newest = n == 1 && index == 0;
        !(newest && !track.present)
            && self.history.text(&track.text_key(&row.sha)) != Some(Text::Absent)
    }

    /// Page `n` of the list, from memory or with one call.
    async fn history_rows(&self, page: &Page, track: &Track, n: u32) -> Result<Arc<Rows>> {
        let Some(reference) = track.reference.clone() else {
            return Err(EngineError::NotFound(NO_VERSION.into()));
        };
        let key = ListKey {
            domain: page.domain.clone(),
            repo: track.origin.repo.clone(),
            subpath: subpath(&track.origin).map(str::to_string),
            path: track.path.clone(),
            reference: reference.clone(),
            page: n,
        };
        if let Some(kept) = self.history.list(&key) {
            return Ok(kept);
        }
        let provider = self.history_provider()?;
        let commits = self
            .ask_github(provider.file_commits(&track.origin, &reference, &track.path, n, PER_PAGE))
            .await?;
        let rows = Arc::new(Rows {
            full: commits.len() >= PER_PAGE as usize,
            rows: commits
                .into_iter()
                .map(|commit| page.row(track, provider.as_ref(), commit))
                .collect(),
        });
        self.history.keep_list(key, rows.clone());
        Ok(rows)
    }

    /// The author of an engram's commit, by the name git has or the GitHub
    /// login, as the app names who shared a change. A login of this server
    /// is shown only for an account that chose a name to be known by, and an
    /// address never. `known` holds the names asked for already.
    async fn commit_authors(&self, row: &Row, known: &mut HashMap<String, String>) -> Vec<String> {
        let Some(author) = row.author_name.as_ref().or(row.author_login.as_ref()) else {
            return Vec::new();
        };
        if let Some(shown) = known.get(author) {
            return vec![shown.clone()];
        }
        let shown = if self.is_nameless_login(author).await {
            SOMEONE.to_string()
        } else {
            public_name(author)
        };
        known.insert(author.clone(), shown.clone());
        vec![shown]
    }

    /// Whether `name` is the login of an account here that has no display
    /// name. When the accounts cannot be read, it might be.
    async fn is_nameless_login(&self, name: &str) -> bool {
        let login = backup_message::clean_name(name);
        let login = login.trim_start_matches('@');
        // No login holds a space, and most names of people do.
        if login.is_empty() || login.contains(char::is_whitespace) {
            return false;
        }
        let Some(access) = self.domain_access.get() else {
            return false;
        };
        match access.account_contact(login).await {
            Ok(Some(account)) => shows_login(&account.display, login),
            Ok(None) => false,
            Err(e) => {
                tracing::warn!(error = %e, "an author's name could not be checked; showing nobody");
                true
            }
        }
    }

    /// The connection to GitHub, unless a rate limit pauses it.
    fn history_provider(&self) -> Result<Arc<dyn Provider>> {
        if let Some(until) = self.origin_poller.rate_limited_until()
            && until > time::now()
        {
            return Err(rate_limited(until));
        }
        self.resolve_origin_provider()
            .map_err(|e| self.history_refusal(e))
    }

    async fn ask_github<T>(
        &self,
        call: impl Future<Output = std::result::Result<T, RemoteError>>,
    ) -> Result<T> {
        call.await.map_err(|e| self.history_refusal(e.into()))
    }

    /// What a reader is told about `error`. GitHub's own words can name the
    /// repository and the account, so they go to the log only.
    fn history_refusal(&self, error: EngineError) -> EngineError {
        tracing::warn!(error = %error, "the history of a page could not be read from GitHub");
        match error {
            EngineError::Remote(RemoteError::RateLimited { reset, .. }) => {
                let until = reset.unwrap_or_else(|| time::now() + time::hours(1));
                self.origin_poller.set_rate_limited_until(Some(until));
                rate_limited(until)
            }
            EngineError::Remote(
                RemoteError::Offline { .. }
                | RemoteError::Api {
                    status: 500..=599, ..
                },
            ) => EngineError::Busy(NOT_NOW.into()),
            _ => EngineError::Refused(UNREADABLE.into()),
        }
    }
}

impl Page {
    /// The checksum a restore is compared with: the page as it is now.
    fn checksum(&self) -> String {
        match &self.kind {
            Kind::Engram { checksum, .. } => checksum.clone(),
            Kind::Reflection { text, .. } => sha256_hex(text.as_bytes()),
        }
    }

    /// Whether the reader gets the links to GitHub. They name the
    /// repository, which holds the engrams this reader may not read.
    fn shows_links(&self) -> bool {
        match &self.kind {
            Kind::Engram { .. } => true,
            Kind::Reflection { access, .. } => access.engrams_visible,
        }
    }

    /// What the list keeps of `commit`.
    ///
    /// A message is shown for an engram of a domain that is a whole
    /// repository: elsewhere it can speak of a folder that is no part of the
    /// domain. A backup's message names other pages, so only the names on
    /// this page's own line are taken from it. They are text: whoever can
    /// push to the branch can write any.
    fn row(&self, track: &Track, provider: &dyn Provider, commit: FileCommit) -> Row {
        let (message, editors) = match &self.kind {
            Kind::Engram { .. } if subpath(&track.origin).is_none() => {
                let first = commit.message.lines().next().unwrap_or_default().trim();
                let first: String = first.chars().take(MAX_MESSAGE).collect();
                (Some(first).filter(|m| !m.is_empty()), Vec::new())
            }
            Kind::Engram { .. } => (None, Vec::new()),
            Kind::Reflection { .. } => {
                let mut editors: Vec<String> = Vec::new();
                for name in backup_message::editors_of(&commit.message, &track.path) {
                    let name = public_name(&name);
                    if !editors.contains(&name) {
                        editors.push(name);
                    }
                }
                (None, editors)
            }
        };
        Row {
            url: provider.commit_url(&track.origin, &commit.sha),
            sha: commit.sha,
            at: commit.at,
            author_name: commit.author_name.filter(|name| !name.trim().is_empty()),
            author_login: commit.author_login,
            message,
            editors,
        }
    }
}

impl Track {
    fn empty(origin: OriginSpec, path: String, newer_here: bool) -> Track {
        Track {
            origin,
            path,
            reference: None,
            present: false,
            newer_here,
        }
    }

    fn text_key(&self, commit: &str) -> TextKey {
        TextKey {
            repo: self.origin.repo.clone(),
            path: self.path.clone(),
            commit: commit.to_string(),
        }
    }
}

/// The folder of the repository the domain is, `None` for all of it.
fn subpath(origin: &OriginSpec) -> Option<&str> {
    origin
        .subpath
        .as_deref()
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty())
}

fn rate_limited(until: Stamp) -> EngineError {
    EngineError::Remote(RemoteError::RateLimited {
        reset: Some(until),
        answer: None,
    })
}
