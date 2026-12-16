//! Owner-private domains and the gate to the connected sources.
//!
//! A domain is owner-private when only the machine owner reads it: it is a
//! local domain (registered here, not a copy a connected server hides, not
//! a mount, not virtual on a shared database), it has no GitHub origin (an
//! origin backs its Reflection up to a repository others read), and no
//! account other than the instance admins has any right on it, while the
//! anonymous tier and the open MCP tier reach nothing on it. On this
//! machine an instance admin stands in for the owner. Only a page of such a
//! domain, written by the owner, may draw on the domains a connected server
//! serves ([`Engine::may_reach_mounts`]).
//!
//! An agent of the loops (`Scope::Agent`) reads every private domain, the
//! owner-private ones included: only an admin creates one, so that is access
//! an admin delegated. [`caller_is_owner`] still refuses an agent.

use std::time::Duration;

use crystalline_remote::{ForwardedAgent, RemoteFailure, SourceRecord};

use super::reflection::EngramFact;
use super::*;
use crate::scope::{PageReaders, Scope};

/// The most facts one `engram_facts` answer carries; past it the answer is
/// cut and says `truncated`.
pub const FACTS_CAP: usize = 5000;

/// The remote tool that answers the facts of a server's engrams.
const FACTS_TOOL: &str = "engram_facts";

/// How much longer than the deadline a facts call is waited for before it
/// is given up here: the request's own limit normally ends it first.
const FACTS_GRACE: Duration = Duration::from_millis(500);

/// A domain a connected server serves, by that server ([`SourceRecord::key`],
/// lowercased authority plus path) and its name there. It stays the same
/// while the local name the mount gives it changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct MountedKey {
    pub server: String,
    pub remote: String,
}

/// What one call wants of one mounted domain: the permalinks its pages cite
/// and the folder globs its `## Covers` names.
#[derive(Debug, Clone, Default)]
pub(crate) struct Wanted {
    pub permalinks: BTreeSet<String>,
    pub folders: BTreeSet<String>,
}

/// What the connected servers answered about the engrams one call wants.
#[derive(Debug, Default)]
pub(crate) struct RemoteFacts {
    /// Per mounted domain, its engrams by permalink; `None` when its server
    /// was not reached, was too old or is not connected.
    pub facts: HashMap<MountedKey, Option<HashMap<String, EngramFact>>>,
    /// The page address template each server that answered gave, by server key.
    pub templates: HashMap<String, String>,
    /// One sentence per server that did not answer.
    pub notes: Vec<String>,
    /// Per mounted domain whose server did not answer: the source's name and
    /// why, so a caller that must not go on without it can say which.
    pub failures: HashMap<MountedKey, (String, RemoteFailure)>,
    /// The mounted domains whose answer was cut at [`FACTS_CAP`], with the
    /// source's name: an engram missing from such an answer may be there all
    /// the same.
    pub truncated: HashMap<MountedKey, String>,
    /// Per server too old to apply a run's read limit (before 0.39.0), by
    /// its name: the sentence the run is told.
    pub older_runs: HashMap<String, String>,
}

/// The facts of the engrams a write cites on connected servers, every
/// server having answered.
#[derive(Debug, Default)]
pub(crate) struct MountedSourceFacts {
    /// Per mounted domain, its cited engrams by permalink.
    pub facts: HashMap<MountedKey, HashMap<String, EngramFact>>,
    /// The mounted domains whose answer was cut, with the source's name.
    pub cut: HashMap<MountedKey, String>,
    /// The mounted domains whose server did not answer (it cannot be
    /// reached, or took the call and did not answer in time), with the
    /// refusal a source new to its section gets. One the section already
    /// stores keeps its stored checksum.
    pub unanswered: HashMap<MountedKey, String>,
}

/// Why a write that cites engrams of a connected server is not written when
/// `source` (the connected source's name) did not report them: it cannot be
/// reached, it took the call and did not answer in time, it is too old to
/// report engrams, or it answered with an error.
pub(crate) fn unanswered_refusal(source: &str, failure: &RemoteFailure) -> String {
    match failure {
        failure if failure.is_unreachable() => unreachable_refusal(source),
        RemoteFailure::Slow { .. } => {
            format!("{source} did not answer in time; the page was not written - try again")
        }
        RemoteFailure::Refused(text) if text.ends_with(crystalline_remote::NOT_REMOTE) => {
            format!("{}; the page was not written", older_server_note(source))
        }
        failure => format!(
            "{source} {}; the page was not written - try again",
            crystalline_remote::missing_from(source, failure).reason
        ),
    }
}

/// Why a dismiss of a covered folder of a connected server dismisses
/// nothing when `source` did not report it.
pub(crate) fn unanswered_dismiss(source: &str, failure: &RemoteFailure) -> String {
    match failure {
        failure if failure.is_unreachable() => {
            format!("{source} cannot be reached right now; nothing is dismissed")
        }
        RemoteFailure::Slow { .. } => {
            format!("{source} did not answer in time; nothing is dismissed")
        }
        RemoteFailure::Refused(text) if text.ends_with(crystalline_remote::NOT_REMOTE) => {
            format!("{}; nothing is dismissed", older_server_note(source))
        }
        failure => format!(
            "{source} {}; nothing is dismissed",
            crystalline_remote::missing_from(source, failure).reason
        ),
    }
}

/// Why a write is not written when `source` could not be reached at all.
fn unreachable_refusal(source: &str) -> String {
    format!("{source} cannot be reached right now; the page was not written - try again")
}

/// Why a write is not written when `source` cut its answer short and a cited
/// engram is not in it.
pub(crate) fn cut_answer_refusal(source: &str) -> String {
    format!("{source} could not report all cited engrams; the page was not written - try again")
}

/// The release a connected server needs to report its engrams and keep
/// to a run's read limit: the one that added both.
pub(crate) const REMOTE_REPORTS_SINCE: &str = "0.39.0";

/// The note for a server that refused `engram_facts` as off its allow-list:
/// it is older than 0.39.0.
fn older_server_note(source: &str) -> String {
    format!(
        "{source} runs an older Crystalline and cannot report its engrams; update it to {REMOTE_REPORTS_SINCE}"
    )
}

/// What a run is told of the mounted domain `local` from `source`, a
/// server too old to apply the run's read limit (before 0.39.0).
pub fn older_server_run_sentence(local: &str, source: &str) -> String {
    format!(
        "'{local}' comes from {source}, which runs an older Crystalline; this run may not reach it until it runs {REMOTE_REPORTS_SINCE}"
    )
}

/// What a Reflection read or queue says once per server that did not report
/// the engrams its pages cite (`failures`), or cut its answer short
/// (`truncated`): the sources stay, shown as unavailable, and the reader
/// learns that their state is unknown, not gone.
pub(crate) fn reflection_notes(answer: &RemoteFacts) -> Vec<String> {
    reflection_notes_citing(answer, |_| true)
}

/// [`reflection_notes`] where only the mounted domains `cites` names had
/// engrams cited: a cut answer for any other domain was asked for folders
/// alone, and its caller says so in its own words.
pub(crate) fn reflection_notes_citing(
    answer: &RemoteFacts,
    cites: impl Fn(&MountedKey) -> bool,
) -> Vec<String> {
    let mut notes: BTreeMap<String, String> = BTreeMap::new();
    for (source, failure) in answer.failures.values() {
        let note = match failure {
            failure if failure.is_unreachable() => format!(
                "{source} cannot be reached right now; its sources show as unavailable until it answers."
            ),
            RemoteFailure::Slow { .. } => format!(
                "{source} did not answer in time; its sources show as unavailable until it answers."
            ),
            RemoteFailure::Refused(text) if text.ends_with(crystalline_remote::NOT_REMOTE) => {
                older_server_note(source)
            }
            RemoteFailure::Refused(text) if text == crystalline_remote::RUN_LIMIT_NOT_APPLIED => {
                answer
                    .older_runs
                    .get(source)
                    .cloned()
                    .unwrap_or_else(|| older_server_note(source))
            }
            failure => format!(
                "{source} {}; its sources show as unavailable until it answers.",
                crystalline_remote::missing_from(source, failure).reason
            ),
        };
        notes.entry(source.clone()).or_insert(note);
    }
    for (_, source) in answer.truncated.iter().filter(|(key, _)| cites(key)) {
        notes.entry(source.clone()).or_insert_with(|| {
            format!(
                "{source} could not report all cited engrams; the ones it left out show as unavailable."
            )
        });
    }
    notes.into_values().collect()
}

/// The facts rows of an `engram_facts` answer, by permalink; `None` when the
/// answer has no facts list.
fn facts_of(data: &Value) -> Option<HashMap<String, EngramFact>> {
    let rows = data.get("facts")?.as_array()?;
    let text = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_string();
    Some(
        rows.iter()
            .filter_map(|row| {
                let permalink = row["permalink"].as_str()?.to_string();
                let checksum = row["checksum"].as_str()?.to_string();
                let fact = EngramFact {
                    permalink: permalink.clone(),
                    title: text(row, "title"),
                    status: text(row, "status"),
                    checksum,
                    mtime: row["mtime"].as_i64().unwrap_or_default(),
                };
                Some((permalink, fact))
            })
            .collect(),
    )
}

/// Whether `scope` is the machine owner: a stdio session or a command
/// (`Scope::Unrestricted`), or an instance admin, who stands in for the
/// owner on this machine.
pub fn caller_is_owner(scope: &Scope) -> bool {
    matches!(scope, Scope::Unrestricted | Scope::User { admin: true, .. })
}

/// The condition a domain fails that keeps it from being owner-private
/// ([`Engine::not_owner_private`]): what a refusal, a `## Covers` finding
/// and `configure` with a domain name to the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotOwnerPrivate {
    /// It is not a domain registered here.
    Unknown,
    /// It has a GitHub origin, so people read it there.
    Origin,
    /// A connected server serves a domain under the same name.
    Connected,
    /// It lives in a database other instances share.
    SharedStore,
    /// The accounts store cannot be read, so its readers are not known.
    ReadersUnknown,
    /// This instance has accounts, and the domain is shared with all of them.
    Shared,
    /// An account that is no instance admin may read it.
    Member(String),
    /// Anyone may read it without signing in.
    Anonymous,
}

impl NotOwnerPrivate {
    /// The reason in one plain sentence, with the command that fixes it
    /// where one does: `accounts` are the accounts that command may name
    /// as the domain's owner ([`Engine::owner_accounts`]), one command per
    /// account, one per line.
    pub fn sentence(&self, domain: &str, accounts: &[String]) -> String {
        match self {
            NotOwnerPrivate::Unknown => format!("'{domain}' is not a registered domain"),
            NotOwnerPrivate::Origin => format!(
                "'{domain}' has a GitHub origin, so others read it there; a personal domain has no origin"
            ),
            NotOwnerPrivate::Connected => {
                format!("a connected server serves a domain named '{domain}'")
            }
            NotOwnerPrivate::SharedStore => {
                format!("'{domain}' lives in a database other instances share")
            }
            NotOwnerPrivate::ReadersUnknown => {
                "the accounts store cannot be read, so who reads it is not known".to_string()
            }
            NotOwnerPrivate::Shared => {
                let command = |account: &str| {
                    format!("crystalline domain visibility {domain} private --owner {account}")
                };
                let commands = match accounts {
                    [] => format!("Make it private with: {}", command("<account>")),
                    [account] => format!("Make it private with: {}", command(account)),
                    accounts => format!(
                        "Make it private with one of these, one per admin account:\n{}",
                        accounts
                            .iter()
                            .map(|account| command(account))
                            .collect::<Vec<_>>()
                            .join("\n")
                    ),
                };
                format!(
                    "this instance has accounts, and '{domain}' is shared with all of them; once it is private, the other accounts lose the domain and the instance admins keep it. {commands}"
                )
            }
            NotOwnerPrivate::Member(other) => format!(
                "the account '{other}' may read '{domain}'; only you and the instance admins may"
            ),
            NotOwnerPrivate::Anonymous => {
                format!("'{domain}' can be read without signing in")
            }
        }
    }
}

/// The account a command names as a domain's owner for `scope`: the
/// signed-in account, or `None` for the machine owner, who has none here.
pub fn owner_account(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::User { account, .. } => Some(account),
        _ => None,
    }
}

// Why the reads of a page do not ask the connected servers, each as the
// end of a sentence: what `Engine::why_mounts_not_asked` answers.
const NOT_OWNER_WHY: &str = "only the machine owner's reads ask connected servers";
const DOOR_WHY: &str = "this session does not reach connected servers";
/// Why a run does not ask a connected server for a mounted domain its
/// limit does not admit.
pub(crate) const RUN_WHY: &str = "this run may not read connected domains";
const NO_SERVERS_WHY: &str = "no server is connected here";

impl Engine {
    /// Whether `domain` is a local domain only the owner (and the instance admins) may reach.
    pub async fn owner_private(&self, domain: &str) -> Result<bool> {
        Ok(self.not_owner_private(domain).await?.is_none())
    }

    /// Why `domain` is not owner-private, or `None` when it is: the first
    /// condition it fails, checked in the order [`Engine::owner_private`]
    /// checks them.
    pub async fn not_owner_private(&self, domain: &str) -> Result<Option<NotOwnerPrivate>> {
        // An entry that cannot be read is no owner's: fail closed.
        let Ok(entry) = self.domain_entry(domain) else {
            return Ok(Some(NotOwnerPrivate::Unknown));
        };
        if !self.knows_domain(domain) {
            return Ok(Some(NotOwnerPrivate::Unknown));
        }
        if entry.origin.is_some() {
            return Ok(Some(NotOwnerPrivate::Origin));
        }
        if self.shadowed_domains().contains(domain)
            || self
                .sources()
                .is_some_and(|sources| sources.holder_of(domain).is_some())
        {
            return Ok(Some(NotOwnerPrivate::Connected));
        }
        if entry.is_virtual() && self.store_is_shared().await {
            return Ok(Some(NotOwnerPrivate::SharedStore));
        }
        let Some(access) = self.domain_access.get() else {
            // No accounts store: the machine owner is the only reader. One
            // that could not be opened, or appeared later, fails closed.
            return Ok(self
                .readers_unknown()
                .map(|_| NotOwnerPrivate::ReadersUnknown));
        };
        let internal = |e: anyhow::Error| EngineError::Internal(e.to_string());
        if !access.has_private_record(domain).await.map_err(internal)? {
            return Ok(Some(NotOwnerPrivate::Shared));
        }
        let Some(mut accounts) = access.readers_of(domain).await.map_err(internal)? else {
            return Ok(Some(NotOwnerPrivate::Shared));
        };
        match access.page_readers(domain).await.map_err(internal)? {
            PageReaders::Everyone => return Ok(Some(NotOwnerPrivate::Anonymous)),
            PageReaders::Accounts(readers) => accounts.extend(readers),
        }
        let mut accounts: Vec<String> = accounts.into_iter().collect();
        accounts.sort();
        for account in accounts {
            if !access.account_is_admin(&account).await.map_err(internal)? {
                return Ok(Some(NotOwnerPrivate::Member(account)));
            }
        }
        // The anonymous tier, and the open MCP tier, which is anonymous
        // outside the domains GitHub governs.
        let anonymous = access
            .visibility(&Scope::Anonymous)
            .await
            .map_err(internal)?;
        if anonymous.screen().admits(domain) {
            return Ok(Some(NotOwnerPrivate::Anonymous));
        }
        let agent = self
            .config
            .read()
            .unwrap()
            .github_agent_identity()
            .map(str::to_string);
        if let Some(agent) = agent {
            let open_tier = access
                .open_tier_visibility(&agent)
                .await
                .map_err(internal)?;
            if open_tier.screen().admits(domain) {
                return Ok(Some(NotOwnerPrivate::Anonymous));
            }
        }
        Ok(None)
    }

    /// The accounts a command may name as a domain's owner for `scope`:
    /// the signed-in account, or for the machine owner, who has none here,
    /// every enabled instance admin, sorted. Empty without an accounts store.
    pub async fn owner_accounts(&self, scope: &Scope) -> Vec<String> {
        if let Some(account) = owner_account(scope) {
            return vec![account.to_string()];
        }
        match self.domain_access.get() {
            Some(access) => access.admin_accounts().await.unwrap_or_default(),
            None => Vec::new(),
        }
    }

    /// Whether a write by `scope` into `page_domain` may reach the domains a connected server serves.
    pub async fn may_reach_mounts(&self, page_domain: &str, scope: &Scope) -> Result<bool> {
        Ok(self
            .why_not_reach_mounts(page_domain, scope)
            .await?
            .is_none())
    }

    /// Why `scope` may not reach the domains a connected server serves
    /// from a page of `page_domain`, as the end of a sentence; `None` when
    /// it may ([`Engine::may_reach_mounts`]).
    async fn why_not_reach_mounts(
        &self,
        page_domain: &str,
        scope: &Scope,
    ) -> Result<Option<String>> {
        if self.sources().is_none() {
            return Ok(Some(NO_SERVERS_WHY.to_string()));
        }
        if !caller_is_owner(scope) {
            return Ok(Some(NOT_OWNER_WHY.to_string()));
        }
        // A limited request reaches them only when its limit admits some
        // (`read_limit::Limit::mounts`): a run whose every domain is
        // owner-private. Which of them it reaches is asked per mounted
        // domain ([`Engine::mount_admitted`]). `lifted` admits none.
        if !crate::read_limit::admits_mounts() {
            return Ok(Some(RUN_WHY.to_string()));
        }
        Ok((!self.owner_private(page_domain).await?).then(|| {
            format!(
                "only a page in a domain only you read asks them, and '{page_domain}' is not one"
            )
        }))
    }

    /// Why a read of `page_domain`'s Reflection by `scope`, through a door
    /// that `reaches_mounts` or not, does not ask the connected servers, as
    /// the end of a sentence; `None` when it does ([`Engine::asks_mounts`]).
    pub(crate) async fn why_mounts_not_asked(
        &self,
        page_domain: &str,
        scope: &Scope,
        reaches_mounts: bool,
    ) -> Result<Option<String>> {
        if caller_is_owner(scope) && !reaches_mounts {
            return Ok(Some(DOOR_WHY.to_string()));
        }
        self.why_not_reach_mounts(page_domain, scope).await
    }

    /// The name this machine connected the server `server` (a
    /// [`SourceRecord::key`]) under; the key itself when it is not
    /// connected any more.
    pub(crate) fn server_name(&self, server: &str) -> String {
        self.sources()
            .and_then(|sources| {
                sources
                    .records()
                    .into_iter()
                    .find(|record| record.key() == server)
                    .map(|record| record.name)
            })
            .unwrap_or_else(|| server.to_string())
    }

    /// Whether the current request may read the mounted domain `key` on
    /// its server: always without a read limit, and under one only when
    /// the limit admits this machine's name for it.
    pub(crate) fn mount_admitted(&self, key: &MountedKey) -> bool {
        if crate::read_limit::current().is_none() {
            return true;
        }
        self.mounted_local(key)
            .is_some_and(|local| crate::read_limit::admits_mount(&local))
    }

    /// The limit to forward with a call to the connected server `source`
    /// (its name here): `None` without a read limit, else the server's own
    /// names of the mounted domains from it the limit admits, which may be
    /// none.
    pub(crate) fn forwarded_run_limit(&self, source: &str) -> Option<Vec<String>> {
        let limit = crate::read_limit::current()?;
        let admitted = limit.mounts.clone().unwrap_or_default();
        let sources = self.sources()?;
        let table = sources.table();
        let mut names: Vec<String> = table
            .of_source(source)
            .filter(|mount| admitted.contains(&mount.local))
            .map(|mount| mount.remote.clone())
            .collect();
        names.sort();
        Some(names)
    }

    /// The key of the mounted domain this machine calls `local`, from the
    /// current mount table; `None` when no connected server mounts it.
    pub(crate) fn mounted_key(&self, local: &str) -> Option<MountedKey> {
        let sources = self.sources()?;
        let table = sources.table();
        let mount = table.mount(local)?;
        let record = sources.record(&mount.source)?;
        Some(MountedKey {
            server: record.key(),
            remote: mount.remote.clone(),
        })
    }

    /// The facts of the engrams `sources` cite on connected servers, asked
    /// of every server in one [`Engine::remote_facts`] call by permalink. A
    /// server that does not answer refuses the write, in one sentence that
    /// says why ([`unanswered_refusal`]); no write waits longer than
    /// `remote.deadline_ms` for it.
    pub(crate) async fn mounted_source_facts<'a>(
        &self,
        scope: &Scope,
        sources: impl Iterator<Item = &'a super::sources::NamedSource>,
    ) -> Result<MountedSourceFacts> {
        let mut wanted: BTreeMap<MountedKey, Wanted> = BTreeMap::new();
        // The local name the writer used, per mounted domain.
        let mut spelled: BTreeMap<MountedKey, String> = BTreeMap::new();
        for source in sources {
            if let Some(key) = source.mounted_key() {
                if let Some(mount) = &source.mount {
                    spelled.entry(key.clone()).or_insert_with(|| mount.clone());
                }
                wanted
                    .entry(key)
                    .or_default()
                    .permalinks
                    .insert(source.permalink.clone());
            }
        }
        if wanted.is_empty() {
            return Ok(MountedSourceFacts::default());
        }
        let mut answer = self.remote_facts(&wanted).await;
        let mut out = MountedSourceFacts {
            cut: std::mem::take(&mut answer.truncated),
            ..MountedSourceFacts::default()
        };
        for key in wanted.keys() {
            match answer.facts.remove(key).flatten() {
                Some(facts) => {
                    out.facts.insert(key.clone(), facts);
                }
                None => {
                    return Err(match answer.failures.get(key) {
                        Some((source, failure))
                            if failure.is_unreachable()
                                || matches!(failure, RemoteFailure::Slow { .. }) =>
                        {
                            out.unanswered
                                .insert(key.clone(), unanswered_refusal(source, failure));
                            continue;
                        }
                        Some((source, failure)) => {
                            EngineError::Refused(unanswered_refusal(source, failure))
                        }
                        // Its server was disconnected since the names were
                        // resolved: the mount is gone, so the name is
                        // refused as one this machine does not know, in the
                        // words resolving it would have used.
                        None => {
                            let name = spelled.get(key).unwrap_or(&key.remote);
                            let hidden = self.hidden_for(scope).await?;
                            self.unknown_domain(name, &hidden)
                        }
                    });
                }
            }
        }
        Ok(out)
    }

    /// The connected servers' facts of the engrams `sources` cite there (a
    /// source with a `server`, or one [`Engine::source_mount`] reads
    /// through a mount), asked in one [`Engine::remote_facts`] call
    /// by permalink. No such source asks nothing.
    pub(crate) async fn cited_remote_facts<'a>(
        &self,
        sources: impl Iterator<Item = &'a crystalline_core::reflection::SourceRef>,
    ) -> RemoteFacts {
        self.cited_and_covered_remote_facts(sources, std::iter::empty())
            .await
    }

    /// [`Engine::cited_remote_facts`] with the folder globs a pact's
    /// `## Covers` names on each mounted domain in the same call, so a
    /// build asks every server once.
    pub(crate) async fn cited_and_covered_remote_facts<'a, 'b>(
        &self,
        sources: impl Iterator<Item = &'a crystalline_core::reflection::SourceRef>,
        folders: impl Iterator<Item = (&'b MountedKey, &'b Vec<String>)>,
    ) -> RemoteFacts {
        let mut wanted: BTreeMap<MountedKey, Wanted> = BTreeMap::new();
        for (key, globs) in folders {
            wanted
                .entry(key.clone())
                .or_default()
                .folders
                .extend(globs.iter().cloned());
        }
        let mut table = None;
        for src in sources {
            // A source from before its domain was connected is asked of
            // the mount's server ([`Engine::source_mount`]).
            if table.is_none() && src.server.is_none() && src.domain.is_some() {
                table = Some(self.name_table_now().await);
            }
            let key = match &table {
                Some(table) => self.source_mount(table, src),
                None => super::sources::mounted_key_of(src),
            };
            if let Some(key) = key {
                wanted
                    .entry(key)
                    .or_default()
                    .permalinks
                    .insert(src.engram.clone());
            }
        }
        if wanted.is_empty() {
            return RemoteFacts::default();
        }
        self.remote_facts(&wanted).await
    }

    /// Whether a read or a queue of `page_domain`'s Reflection by `scope`,
    /// through a door that `reaches_mounts`
    /// ([`crate::scope::ReflectionCaller::reaches_mounts`]), asks the
    /// connected servers for the engrams its pages cite there.
    pub(crate) async fn asks_mounts(
        &self,
        page_domain: &str,
        scope: &Scope,
        reaches_mounts: bool,
    ) -> Result<bool> {
        Ok(self
            .why_mounts_not_asked(page_domain, scope, reaches_mounts)
            .await?
            .is_none())
    }

    /// The page address template of the connected server `server` (a
    /// [`SourceRecord::key`]) as its host folder keeps it; `None` when it is
    /// not connected or has never answered a facts call.
    pub(crate) fn kept_web_template(&self, server: &str) -> Option<String> {
        let sources = self.sources()?;
        let record = sources.records().into_iter().find(|r| r.key() == server)?;
        crystalline_remote::read_web_template(&record.host_dir(sources.remote_dir()))
    }

    /// The name this machine gives the mounted domain `key` now; `None`
    /// when its server is not connected or no longer mounts it.
    pub(crate) fn mounted_local(&self, key: &MountedKey) -> Option<String> {
        let sources = self.sources()?;
        let table = sources.table();
        sources
            .records()
            .iter()
            .filter(|record| record.key() == key.server)
            .find_map(|record| {
                table
                    .of_source(&record.name)
                    .find(|mount| mount.remote == key.remote)
                    .map(|mount| mount.local.clone())
            })
    }

    /// Ask the connected servers for the facts of the engrams `wanted`
    /// names: one `engram_facts` call per mounted domain, all at once, each
    /// within `remote.deadline_ms`. A server that answers has its page
    /// address template kept in its host folder; one that does not leaves
    /// its domains `None`, the kept template as it was, and one note. A
    /// server that is not connected leaves its domains `None` with no note
    /// and no failure.
    pub(crate) async fn remote_facts(&self, wanted: &BTreeMap<MountedKey, Wanted>) -> RemoteFacts {
        let mut out = RemoteFacts::default();
        let Some(sources) = self.sources() else {
            out.facts = wanted.keys().map(|key| (key.clone(), None)).collect();
            return out;
        };
        let deadline = Duration::from_millis(self.config.read().unwrap().remote_deadline_ms());
        let records = sources.records();
        // A run asks only the mounted domains its limit admits; the rest
        // are left `None` with no note, as a server that is not connected
        // is, and its limit goes with every call.
        let calls = wanted.iter().map(|(key, want)| {
            let record: Option<SourceRecord> = records
                .iter()
                .find(|r| r.key() == key.server)
                .filter(|_| self.mount_admitted(key))
                .cloned();
            let run_limit = record
                .as_ref()
                .and_then(|record| self.forwarded_run_limit(&record.name));
            let sources = sources.clone();
            async move {
                let record = record?;
                let args = json!({
                    "domain": key.remote,
                    "permalinks": want.permalinks,
                    "folders": want.folders,
                });
                let agent = ForwardedAgent {
                    run_limit,
                    ..ForwardedAgent::default()
                };
                let call = sources.forward(&record.name, FACTS_TOOL, args, &agent, deadline);
                let answer = tokio::time::timeout(deadline + FACTS_GRACE, call)
                    .await
                    .unwrap_or_else(|_| {
                        Err(RemoteFailure::TimedOut {
                            source: record.name.clone(),
                            url: record.url.clone(),
                            after: deadline,
                        })
                    });
                Some((record, answer))
            }
        });
        let answers = futures::future::join_all(calls).await;
        // One note per server, however many of its domains were asked for.
        let mut notes: BTreeMap<String, String> = BTreeMap::new();
        for (key, answer) in wanted.keys().zip(answers) {
            let Some((record, answer)) = answer else {
                out.facts.insert(key.clone(), None);
                continue;
            };
            let failure = match answer {
                Ok(data) => match facts_of(&data) {
                    Some(facts) => {
                        if data["truncated"].as_bool() == Some(true) {
                            out.truncated.insert(key.clone(), record.name.clone());
                        }
                        if let Some(template) =
                            data["web_url_template"].as_str().filter(|t| !t.is_empty())
                        {
                            if !out.templates.contains_key(&key.server) {
                                let host = record.host_dir(sources.remote_dir());
                                let _ = crystalline_remote::write_web_template(&host, template);
                            }
                            out.templates
                                .insert(key.server.clone(), template.to_string());
                        }
                        out.facts.insert(key.clone(), Some(facts));
                        continue;
                    }
                    None => RemoteFailure::Refused("the answer has no facts".to_string()),
                },
                Err(failure) => failure,
            };
            out.facts.insert(key.clone(), None);
            let note = match &failure {
                RemoteFailure::Refused(text) if text.ends_with(crystalline_remote::NOT_REMOTE) => {
                    older_server_note(&record.name)
                }
                RemoteFailure::Refused(text)
                    if text == crystalline_remote::RUN_LIMIT_NOT_APPLIED =>
                {
                    let sentence = older_server_run_sentence(
                        &self
                            .mounted_local(key)
                            .unwrap_or_else(|| key.remote.clone()),
                        &record.name,
                    );
                    out.older_runs
                        .entry(record.name.clone())
                        .or_insert_with(|| sentence.clone());
                    sentence
                }
                _ => crystalline_remote::missing_note(&crystalline_remote::missing_from(
                    &record.name,
                    &failure,
                )),
            };
            notes.entry(record.name.clone()).or_insert(note);
            out.failures
                .insert(key.clone(), (record.name.clone(), failure));
        }
        out.notes = notes.into_values().collect();
        out
    }

    /// [`Engine::remote_facts`] by local mount names, answered as JSON:
    /// `{ facts: { local: null | { permalink: { title, status, checksum,
    /// mtime } } }, templates, notes, locals: { local: mounted_local } }`,
    /// so a test can call it from outside the crate.
    #[doc(hidden)]
    #[cfg(any(test, feature = "testing"))]
    pub async fn remote_facts_by_local(&self, wanted: &[(&str, &[&str], &[&str])]) -> Value {
        let mut asked = BTreeMap::new();
        let mut locals = serde_json::Map::new();
        let mut facts = serde_json::Map::new();
        for (local, permalinks, folders) in wanted {
            let Some(key) = self.mounted_key(local) else {
                facts.insert(local.to_string(), Value::Null);
                locals.insert(local.to_string(), Value::Null);
                continue;
            };
            locals.insert(local.to_string(), json!(self.mounted_local(&key)));
            asked.insert(
                key,
                Wanted {
                    permalinks: permalinks.iter().map(|p| p.to_string()).collect(),
                    folders: folders.iter().map(|f| f.to_string()).collect(),
                },
            );
        }
        let answer = self.remote_facts(&asked).await;
        for (key, found) in &answer.facts {
            let local = self
                .mounted_local(key)
                .unwrap_or_else(|| key.remote.clone());
            let value = found.as_ref().map_or(Value::Null, |found| {
                found
                    .iter()
                    .map(|(permalink, f)| {
                        (
                            permalink.clone(),
                            json!({
                                "title": f.title,
                                "status": f.status,
                                "checksum": f.checksum,
                                "mtime": f.mtime,
                            }),
                        )
                    })
                    .collect::<serde_json::Map<_, _>>()
                    .into()
            });
            facts.insert(local, value);
        }
        json!({
            "facts": facts,
            "templates": answer.templates,
            "notes": answer.notes,
            "locals": locals,
        })
    }

    /// The facts of the engrams of `domain` a connected machine asks for: those
    /// `permalinks` name and those a `folders` glob matches (`*` and `?` stay
    /// inside one folder, `**` crosses folders). Answered as
    /// `{ domain, facts: [{ permalink, title, status, checksum, mtime }], truncated }`,
    /// sorted by permalink and cut at [`FACTS_CAP`]. A domain `scope` may not
    /// read is the unknown-domain error; the MANIFEST and the reflections
    /// are never listed.
    pub async fn engram_facts_for(
        &self,
        domain: &str,
        permalinks: &[String],
        folders: &[String],
        scope: &Scope,
    ) -> Result<Value> {
        self.engram_facts_inner(domain, permalinks, folders, scope, FACTS_CAP)
            .await
    }

    /// [`Engine::engram_facts_for`] with the cap spelled out, so a test need
    /// not write [`FACTS_CAP`] engrams.
    #[doc(hidden)]
    #[cfg(any(test, feature = "testing"))]
    pub async fn engram_facts_capped(
        &self,
        domain: &str,
        permalinks: &[String],
        folders: &[String],
        scope: &Scope,
        cap: usize,
    ) -> Result<Value> {
        self.engram_facts_inner(domain, permalinks, folders, scope, cap)
            .await
    }

    async fn engram_facts_inner(
        &self,
        domain: &str,
        permalinks: &[String],
        folders: &[String],
        scope: &Scope,
        cap: usize,
    ) -> Result<Value> {
        self.require_domain(domain, scope).await?;
        let mut globs = globset::GlobSetBuilder::new();
        for folder in folders {
            let glob = globset::GlobBuilder::new(folder)
                .literal_separator(true)
                .build()
                .map_err(|e| EngineError::Invalid(format!("'{folder}' is not a glob: {e}")))?;
            globs.add(glob);
        }
        let globs = globs
            .build()
            .map_err(|e| EngineError::Invalid(format!("the folder globs do not compile: {e}")))?;
        let mut facts: BTreeMap<String, EngramFact> = BTreeMap::new();
        if let Some(id) = self.reader().domain_id(domain).await? {
            if !permalinks.is_empty() {
                facts.extend(self.cited_facts(id, permalinks.to_vec()).await?);
            }
            if !folders.is_empty() {
                let listed = self.engram_facts(id, domain).await?;
                facts.extend(listed.into_iter().filter(|(p, _)| globs.is_match(p)));
            }
        }
        // The MANIFEST is no engram row, so only the reflections folder needs
        // leaving out. It is the file's path that says so: with Reflection off
        // a file there is indexed as an engram under any `permalink:` it sets.
        // Both backends fold case in the prefix filter, as `is_under_reflections`
        // does, so `Reflections/` is found too.
        if !facts.is_empty() {
            let hidden: HashSet<String> = self
                .reader()
                .list_engrams(domain, Some("reflections/"), None)
                .await?
                .into_iter()
                .filter(|d| crystalline_core::reflection::is_under_reflections(&d.path))
                .map(|d| d.permalink)
                .collect();
            facts.retain(|p, _| !hidden.contains(p));
        }
        let truncated = facts.len() > cap;
        let facts: Vec<Value> = facts
            .into_values()
            .take(cap)
            .map(|f| {
                json!({
                    "permalink": f.permalink,
                    "title": f.title,
                    "status": f.status,
                    "checksum": f.checksum,
                    "mtime": f.mtime,
                })
            })
            .collect();
        Ok(json!({ "domain": domain, "facts": facts, "truncated": truncated }))
    }
}
