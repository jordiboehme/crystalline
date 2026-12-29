//! Reflection sources from other domains: how a write names one, the facts
//! a page's sources are held against, and what a reader may see of them.
//!
//! A source with no `domain` is an engram of the page's own domain, as
//! every source was before; one with a `domain` names another domain by its
//! canonical name. Its facts are read with one seek per cited permalink in
//! that domain, never a scan of it. A domain that cannot be checked here
//! (not registered on this instance, or a local copy a connected server
//! hides) makes its sources `unavailable`, never `missing`.

use crystalline_core::names::NameTable;
use crystalline_core::reflection as r;

use crystalline_core::config::{BackupSources, CiteShared};

use super::personal::{MountedKey, RemoteFacts};
use super::reflection::EngramFact;
use super::*;
use crate::scope::{ReaderFacts, Scope};

/// Which decision a reach check serves: the rule every write and the queue
/// share, what the Reflection backup leaves out, or what an unattended run
/// may read. They differ only under `reflection.backup_sources: hold_back`,
/// where the GitHub half no longer refuses a write but still keeps the page
/// out of the backup, and still narrows what a run reads: a run's thread
/// answers, unsourced sentences and engram writes reach the backup too,
/// and nothing holds them back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The rule: a write, the queue's `source_too_wide`.
    Rule,
    /// The Reflection backup: which pages it holds back.
    Backup,
    /// The unattended read limit (`Engine::read_limit_for`).
    ReadLimit,
}

/// What a queue item says about sources in a domain the caller cannot
/// open. One sentence whatever their state, so the item tells nothing of
/// them but that they need a person who may open their domain.
pub(crate) const HIDDEN_SOURCE_NOTE: &str = "a source in a domain you cannot open has changed";

/// What a write is refused with when it names a source in a domain fewer
/// people may read than the page's domain ([`Engine::readers_cover`]). The
/// writer may open that domain (the refusal for one it may not comes first
/// and is an unknown domain's), so naming the source tells it nothing new.
/// It asks for the text to go too: the rule sees only the sources a write
/// names, so a writer that drops the source and keeps what it drew from it
/// is not caught.
pub(crate) const TOO_WIDE_REFUSAL: &str = "this source is in a domain fewer people may read than this page's domain; leave out the source and every sentence drawn from it, since the check sees only named sources, or write that text on a page in that domain instead";

/// What a write is refused with when its page is in a domain connected to
/// GitHub and the source is in one that is not (a local or a virtual
/// domain), under `reflection.backup_sources: refuse`: the page is backed
/// up to the repository, whose readers are not the accounts here, so
/// personal knowledge would reach a repository.
pub(crate) const NOT_ON_GITHUB_REFUSAL: &str = "this source is in a domain that is not shared through GitHub, and this page is backed up to a GitHub repository while reflection.backup_sources is refuse; leave out the source and every sentence drawn from it, or cite it from a page in that domain instead";

/// Whether every reader of a repository whose readers are `page` also
/// reads one whose readers are `source`: a public source repository is read
/// by everybody; a public page repository is read by everybody, which a
/// private source repository never is, and an internal one by members of
/// its enterprise the listing does not name; else each collaborator of the
/// page's repository must be one of the source's. The two sides are counted
/// apart, each so that it never covers more than it should: the page by
/// everybody its listing names, a role this instance reads as no access
/// included, and the source by those with read or more only. An internal
/// source counts its listed readers only, for the same reason.
pub(crate) fn repository_covers(page: &RepoReaders, source: &RepoReaders) -> bool {
    if source.public {
        return true;
    }
    !page.public && !page.internal && page.listed_ids.is_subset(&source.github_ids)
}

/// How this instance knows who reads a GitHub repository
/// ([`Engine::repository_reach`]).
pub(crate) enum RepositoryReach {
    /// No GitHub App: repositories' readers are not compared.
    NoApp,
    /// An App may be there but its listings cannot be asked: nothing is
    /// covered.
    Unknown,
    /// The governor's cached listings.
    Known(Arc<GithubGovernor>),
}

/// What a write is refused with when it names a source in another domain
/// on a stack that could not open its accounts store: who reads which
/// domain is unknown there, so the check fails closed.
pub(crate) const UNKNOWN_READERS_REFUSAL: &str = "who may read each domain is unknown here because the accounts store could not be read, so a source outside this page's domain is refused until it can; remove that source and the text drawn from it, or try again once the accounts store is back";

/// What a `source_too_wide` item says to a caller who may open every
/// domain the item is about.
pub(crate) const TOO_WIDE_NOTE: &str = "this section cites a domain fewer people may read than this page's domain, or (while reflection.backup_sources is refuse) one not shared through GitHub, or one on a GitHub repository not every reader of this page's repository may read, while this page is backed up there, so its text reaches people who may not read that domain; remove that source and the text drawn from it. The page stays as it is until a curator does";

/// Why a source reads `unavailable`: what every answer that shows the
/// state names as its `reason`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unavailable {
    /// No local domain and no mount here go by the source's domain name.
    NotRegistered,
    /// Its domain comes from the connected server `server` (by its connect
    /// name), and this read did not ask it: `why`, from
    /// [`Engine::why_mounts_not_asked`] or a run's limit.
    NotAsked { server: String, why: String },
    /// Its server did not answer: `why`, in a few words.
    NoAnswer { server: String, why: String },
    /// Its server cut its answer short and left this engram out.
    Cut { server: String },
}

impl Unavailable {
    /// The reason's code: `not_registered`, `not_asked`, `no_answer` or `cut`.
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Unavailable::NotRegistered => "not_registered",
            Unavailable::NotAsked { .. } => "not_asked",
            Unavailable::NoAnswer { .. } => "no_answer",
            Unavailable::Cut { .. } => "cut",
        }
    }

    /// The reason in one plain sentence about the domain shown as `domain`.
    pub(crate) fn sentence(&self, domain: &str) -> String {
        match self {
            Unavailable::NotRegistered => format!("{domain} is not registered here"),
            Unavailable::NotAsked { server, why } => {
                format!("{domain} comes from {server}, which is not asked here: {why}")
            }
            Unavailable::NoAnswer { server, why } => {
                format!("{domain} comes from {server}, which did not answer ({why})")
            }
            Unavailable::Cut { server } => {
                format!("{domain} comes from {server}, which could not report all cited engrams")
            }
        }
    }
}

/// What a `source_unavailable` item says to a caller who may open the
/// domain shown as `domain`: why its sources cannot be checked, and what
/// to do with them.
pub(crate) fn unavailable_note(domain: &str, why: &Unavailable) -> String {
    match why {
        Unavailable::NotRegistered => format!(
            "{}; keep these sources while it may come back, or drop one by writing its section's sources without it",
            why.sentence(domain)
        ),
        _ => format!("{}; keep these sources", why.sentence(domain)),
    }
}

/// Why a server that did not report a cited engram did not, in a few
/// words. Fixed words per kind of failure: nothing a server wrote is
/// copied into it, because an agent reads it.
fn no_answer_why(failure: &crystalline_remote::RemoteFailure) -> String {
    use crystalline_remote::RemoteFailure as F;
    let secs = |after: &std::time::Duration| format!("{:.1} s", after.as_secs_f64());
    match failure {
        F::Unreachable { detail, .. } => detail.clone(),
        F::TimedOut { after, .. } => format!("it could not be reached within {}", secs(after)),
        F::Slow { after, .. } => {
            format!("it took the call and gave no answer within {}", secs(after))
        }
        F::SignInAgain { url } => format!(
            "it needs a new sign-in: crystalline connect {}",
            without_userinfo(url)
        ),
        F::TokenRefused { .. } => {
            "it refused the token from CRYSTALLINE_REMOTE_TOKEN, which needs a new one".to_string()
        }
        F::Expired { .. } => "its access needs renewing".to_string(),
        F::Credential(_) => "its saved sign-in could not be used here".to_string(),
        F::Refused(text) if text.ends_with(crystalline_remote::NOT_REMOTE) => {
            format!(
                "it runs an older Crystalline; update it to {}",
                super::personal::REMOTE_REPORTS_SINCE
            )
        }
        F::Refused(text) if text == crystalline_remote::RUN_LIMIT_NOT_APPLIED => {
            "it runs an older Crystalline that cannot keep to this run's limit".to_string()
        }
        F::Starting { .. } => "this process was still starting; the next call asks it".to_string(),
        F::Status { status, .. } => format!("it answered with HTTP status {status}"),
        _ => "it answered with an error".to_string(),
    }
}

/// A server's address without a user or password in it, for a note an
/// agent reads. An address that does not parse is shown as it is: it
/// carried nothing a parser could find.
fn without_userinfo(address: &str) -> String {
    match url::Url::parse(address) {
        Ok(mut parsed) if !parsed.username().is_empty() || parsed.password().is_some() => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.to_string().trim_end_matches('/').to_string()
        }
        _ => address.to_string(),
    }
}

/// The facts a set of sources is held against: the page's own domain's,
/// per other domain (by the name a source stores) its cited engrams'
/// facts, or `None` when that domain cannot be checked here, and per
/// domain a connected server serves ([`MountedKey`]) what that server
/// answered, or `None` when it was not asked or did not answer.
#[derive(Debug, Default)]
pub(crate) struct SourceFacts {
    /// The page's own domain, by permalink.
    pub own: HashMap<String, EngramFact>,
    foreign: HashMap<String, Option<HashMap<String, EngramFact>>>,
    /// The page's domain by its local name.
    own_domain: String,
    /// Each stored domain name by the local name this instance registers it
    /// under, for every name that resolves here.
    local: HashMap<String, String>,
    /// Per mounted domain a source names, the facts its server answered.
    mounted: HashMap<MountedKey, Option<HashMap<String, EngramFact>>>,
    /// The mounted domains whose answer was cut: an engram missing from it
    /// may be there all the same.
    cut: HashSet<MountedKey>,
    /// Per mounted domain, the name a reader sees it by here.
    mounted_shown: HashMap<MountedKey, String>,
    /// The page address template of each server (by key) that has one.
    templates: HashMap<String, String>,
    /// Each stored domain name of a source with no `server` that no local
    /// domain here answers for and a mount does: the mounted domain it is
    /// read as. Written while that domain was a local one, the source is
    /// asked of its server, and stored in the connected form by the next
    /// write that stores its section ([`Engine::connect_stored_sources`]).
    remounted: HashMap<String, MountedKey>,
    /// Per mounted domain whose server's answer holds no facts, why.
    why: HashMap<MountedKey, Unavailable>,
}

/// The mounted domain `src` names, for a source a connected server serves.
pub(crate) fn mounted_key_of(src: &r::SourceRef) -> Option<MountedKey> {
    Some(MountedKey {
        server: src.server.clone()?,
        remote: src.domain.clone()?,
    })
}

impl SourceFacts {
    /// The mounted domain `src` is read as: a connected source's, or the
    /// mount a source from before its domain was connected is read through.
    fn key_of(&self, src: &r::SourceRef) -> Option<MountedKey> {
        mounted_key_of(src).or_else(|| {
            if src.server.is_some() {
                return None;
            }
            self.remounted.get(src.domain.as_deref()?).cloned()
        })
    }

    /// Say `why` for every mounted domain no server was asked about: the
    /// caller did not ask ([`Engine::why_mounts_not_asked`]).
    pub(crate) fn not_asked_because(&mut self, why: &str) {
        for reason in self.why.values_mut() {
            if let Unavailable::NotAsked { why: said, .. } = reason
                && said.is_empty()
            {
                *said = why.to_string();
            }
        }
    }

    /// The engram `src` names, when its domain was read (or its server
    /// answered) and holds it.
    pub(crate) fn fact(&self, src: &r::SourceRef) -> Option<&EngramFact> {
        if let Some(key) = self.key_of(src) {
            return self.mounted.get(&key)?.as_ref()?.get(&src.engram);
        }
        // A connected source without a domain is no source of this page's.
        if src.server.is_some() {
            return None;
        }
        match src.domain.as_deref() {
            None => self.own.get(&src.engram),
            Some(domain) => self.foreign.get(domain)?.as_ref()?.get(&src.engram),
        }
    }

    /// The name a reader reaches `src`'s domain by on this instance, when it
    /// is not the page's own domain: the local name the stored (canonical)
    /// name resolves to, or the stored name when it resolves to nothing
    /// here. `None` for a source of the page's own domain. What every
    /// answer shows and links by, since routes and every domain verb take
    /// the local name; the canonical one stays in the stored record. A
    /// connected source shows by the name its mount has here now, or, when
    /// nothing mounts it any more, as "<remote> on <server>".
    pub(crate) fn shown_domain<'a>(&'a self, src: &'a r::SourceRef) -> Option<&'a str> {
        let stored = src.domain.as_deref()?;
        if let Some(key) = self.key_of(src) {
            return Some(self.mounted_shown.get(&key).map_or(stored, String::as_str));
        }
        let shown = self.local.get(stored).map_or(stored, String::as_str);
        (shown != self.own_domain).then_some(shown)
    }

    /// The local name of `src`'s domain when it is another domain than the
    /// page's and can be checked here: the domain whose readers
    /// [`Engine::readers_cover`] is asked about. `None` for a source of the
    /// page's own domain, for one whose domain cannot be checked here,
    /// whose readers nobody here knows, and for a connected source, whose
    /// domain is no local one whatever its name.
    pub(crate) fn checked_domain(&self, src: &r::SourceRef) -> Option<&str> {
        let stored = src.domain.as_deref()?;
        if src.server.is_some() || !matches!(self.foreign.get(stored), Some(Some(_))) {
            return None;
        }
        let local = self.local.get(stored)?;
        (*local != self.own_domain).then_some(local.as_str())
    }

    /// Whether `src` is in a domain that cannot be checked here: a local
    /// one that is not registered, or a connected one whose server was not
    /// asked or did not answer. An engram a cut answer leaves out is
    /// unavailable too, never missing.
    pub(crate) fn unavailable(&self, src: &r::SourceRef) -> bool {
        self.unavailable_why(src).is_some()
    }

    /// Why `src` is unavailable ([`SourceFacts::unavailable`]); `None` when
    /// it can be checked.
    pub(crate) fn unavailable_why(&self, src: &r::SourceRef) -> Option<Unavailable> {
        if let Some(key) = self.key_of(src) {
            return match self.mounted.get(&key) {
                Some(Some(facts)) => (self.cut.contains(&key) && !facts.contains_key(&src.engram))
                    .then(|| {
                        self.why.get(&key).cloned().unwrap_or(Unavailable::Cut {
                            server: key.server.clone(),
                        })
                    }),
                _ => Some(
                    self.why
                        .get(&key)
                        .cloned()
                        .unwrap_or(Unavailable::NotRegistered),
                ),
            };
        }
        if src.server.is_some() {
            return Some(Unavailable::NotRegistered);
        }
        let domain = src.domain.as_deref()?;
        (!matches!(self.foreign.get(domain), Some(Some(_)))).then_some(Unavailable::NotRegistered)
    }

    /// The page address of a connected source on its server, when the
    /// server's address template is known here.
    pub(crate) fn web_url(&self, src: &r::SourceRef) -> Option<String> {
        let key = self.key_of(src)?;
        let template = self.templates.get(&key.server)?;
        Some(crate::web_url::fill_engram_template(
            template,
            &key.remote,
            &src.engram,
        ))
    }
}

/// What one reader may see of the sources of another domain: the sources
/// of a domain the reader may read engrams in (knowledge Read, the
/// `hidden_for` rule), and for a reader with no restriction every source.
/// The page's own sources are the caller's `engrams_visible` to decide. A
/// connected source is seen only by the machine owner through a door that
/// reaches the connected servers (`mounted_visible`).
pub(crate) struct SourceSight {
    /// `None`: the reader sees every domain, also one not registered here.
    hidden: Option<HashSet<String>>,
    table: Arc<NameTable>,
    /// Whether the reader sees the sources a connected server serves.
    mounted_visible: bool,
    /// Under a read limit, the mounted domains it admits, as (server key,
    /// the server's name for the domain): a connected source of any other
    /// is not seen. `None` without a limit.
    admitted: Option<HashSet<(String, String)>>,
    /// Each mount name no local domain here answers for, with its mounted
    /// domain as (server key, the server's name): a source with no
    /// `server` stored under such a name was written while its domain was
    /// local, and is seen as a connected source is, besides by a reader
    /// with no restriction.
    remounted: HashMap<String, (String, String)>,
}

impl SourceSight {
    /// Whether the reader may see `src`. A domain name that resolves to no
    /// registered domain is seen only by a reader with no restriction, so a
    /// name no rights decision covers is never shown to anyone else. A
    /// connected source is never matched against a local domain's name.
    pub(crate) fn sees(&self, src: &r::SourceRef) -> bool {
        if let Some(server) = &src.server {
            return self.mounted_visible
                && self.admitted.as_ref().is_none_or(|admitted| {
                    src.domain
                        .as_ref()
                        .is_some_and(|remote| admitted.contains(&(server.clone(), remote.clone())))
                });
        }
        let Some(domain) = src.domain.as_deref() else {
            return true;
        };
        if self.hidden.is_some()
            && let Some(key) = self.remounted.get(domain)
        {
            return self.mounted_visible
                && self
                    .admitted
                    .as_ref()
                    .is_none_or(|admitted| admitted.contains(key));
        }
        match &self.hidden {
            None => true,
            Some(hidden) => self
                .table
                .resolve(domain)
                .is_some_and(|local| !hidden.contains(local)),
        }
    }

    /// `text` with the sources this reader may not see taken out of its
    /// `reflection:` block; the text as it is when there are none. What
    /// `read_reflection` answers as `markdown`, so the raw block never names
    /// a domain or an engram the reader may not see.
    pub(crate) fn shown_text(&self, text: &str) -> String {
        let mut prov = r::read_provenance(text);
        let mut cut = false;
        for record in prov.values_mut() {
            let before = record.sources.len();
            record.sources.retain(|src| self.sees(src));
            cut |= record.sources.len() != before;
        }
        if !cut {
            return text.to_string();
        }
        r::write_provenance(text, &prov)
            .unwrap_or_else(|_| super::reflection::without_provenance(text))
    }
}

/// One entry of a write's `sources`, resolved.
#[derive(Debug, Clone)]
pub(crate) struct NamedSource {
    /// The name the record stores: `None` for the page's own domain, else
    /// the domain's canonical name.
    pub domain: Option<String>,
    pub permalink: String,
    /// Whether the page may carry this source only because a person shares
    /// it on purpose ([`super::disclosure`]): its domain is one fewer
    /// people may read, or (under `reflection.backup_sources: refuse`) one
    /// not shared through GitHub while the page is backed up there.
    pub disclose: bool,
    /// The connected server the engram lives on ([`super::personal::MountedKey`]),
    /// for a source in a domain that server serves; then `domain` is the
    /// server's own name for it.
    pub server: Option<String>,
    /// The local name the writer named a connected source's domain by: how
    /// a refusal names it.
    pub mount: Option<String>,
}

impl NamedSource {
    /// How a refusal names the source: the permalink, or the address (a
    /// connected source's by the local name the writer used).
    pub(crate) fn said(&self) -> String {
        match self.mount.as_ref().or(self.domain.as_ref()) {
            None => self.permalink.clone(),
            Some(domain) => format!(
                "{}{domain}/{}",
                crystalline_core::address::SCHEME,
                self.permalink
            ),
        }
    }

    /// The mounted domain a connected source names.
    pub(crate) fn mounted_key(&self) -> Option<super::personal::MountedKey> {
        Some(super::personal::MountedKey {
            server: self.server.clone()?,
            remote: self.domain.clone()?,
        })
    }

    /// The record this source becomes, with `checksum`.
    pub(crate) fn source_ref(&self, checksum: &str) -> r::SourceRef {
        r::SourceRef {
            domain: self.domain.clone(),
            server: self.server.clone(),
            engram: self.permalink.clone(),
            checksum: checksum.to_string(),
        }
    }
}

impl Engine {
    /// What `scope` may see of other domains' sources, through a door that
    /// `reaches_mounts` or not ([`crate::scope::ReflectionCaller::reaches_mounts`]):
    /// a connected source only the machine owner sees, and only through
    /// such a door, so an instance admin over MCP on HTTP or a connected
    /// machine's call sees none.
    pub(crate) async fn source_sight(
        &self,
        scope: &Scope,
        reaches_mounts: bool,
    ) -> Result<SourceSight> {
        let hidden = self.hidden_domains(scope).await?.map(|mut hidden| {
            hidden.extend(self.shadowed_domains());
            hidden
        });
        let table = self.name_table_now().await;
        let remounted = self
            .sources()
            .map(|sources| {
                sources
                    .table()
                    .mounts
                    .iter()
                    .filter(|mount| self.checkable_domain(&table, &mount.local).is_none())
                    .filter_map(|mount| {
                        let key = self.mounted_key(&mount.local)?;
                        Some((mount.local.clone(), (key.server, key.remote)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(SourceSight {
            hidden,
            table,
            remounted,
            mounted_visible: reaches_mounts && super::personal::caller_is_owner(scope),
            admitted: crate::read_limit::current().map(|limit| {
                limit
                    .mounts
                    .iter()
                    .flatten()
                    .filter_map(|local| self.mounted_key(local))
                    .map(|key| (key.server, key.remote))
                    .collect()
            }),
        })
    }

    /// The registered local domain a stored source domain names, when it can
    /// be checked here: a name that resolves to a domain this instance
    /// registered and a connected server does not hide.
    pub(super) fn checkable_domain(&self, table: &NameTable, name: &str) -> Option<String> {
        let local = table.resolve(name)?;
        (self.knows_domain(local) && !self.shadowed_domains().contains(local))
            .then(|| local.to_string())
    }

    /// The mounted domain a stored source is read as, by the name table
    /// `table`: a connected source's own (`server` set), or, for a source
    /// with a `domain` and no `server` whose name no local domain here
    /// answers for ([`Engine::checkable_domain`] is `None`: not registered,
    /// or shadowed) but a mount here goes by, that mount's. Such a source
    /// was written while its domain was a local one. `None` for any other.
    pub(crate) fn source_mount(&self, table: &NameTable, src: &r::SourceRef) -> Option<MountedKey> {
        if let Some(key) = mounted_key_of(src) {
            return Some(key);
        }
        if src.server.is_some() {
            return None;
        }
        let name = src.domain.as_deref()?;
        if self.checkable_domain(table, name).is_some() {
            return None;
        }
        self.mounted_key(name)
    }

    /// Store every source in `prov` that [`Engine::source_mount`] reads
    /// through a mount in the connected form: `server` set and `domain` the
    /// server's name for it, the checksum kept. What every write that
    /// stores a section's sources again does (a write, a settle, a
    /// reconciled record), so a page written while a domain was local
    /// follows it to its server.
    pub(crate) async fn connect_stored_sources(&self, prov: &mut r::Provenance) {
        let legacy = |src: &r::SourceRef| src.server.is_none() && src.domain.is_some();
        if !prov
            .values()
            .any(|record| record.sources.iter().any(legacy))
        {
            return;
        }
        let table = self.name_table_now().await;
        for record in prov.values_mut() {
            for src in record.sources.iter_mut().filter(|src| legacy(src)) {
                if let Some(key) = self.source_mount(&table, src) {
                    src.server = Some(key.server);
                    src.domain = Some(key.remote);
                }
            }
            // One engram stored in both forms is one source.
            let mut seen: Vec<(Option<String>, Option<String>, String)> = Vec::new();
            record.sources.retain(|src| {
                let id = (src.domain.clone(), src.server.clone(), src.engram.clone());
                if seen.contains(&id) {
                    return false;
                }
                seen.push(id);
                true
            });
        }
    }

    /// `reflection.cite_shared` as this engine reads it now.
    pub(crate) fn cite_shared(&self) -> CiteShared {
        self.config.read().unwrap().reflection_cite_shared()
    }

    /// `reflection.backup_sources` as this engine reads it now.
    pub(crate) fn backup_sources(&self) -> BackupSources {
        self.config.read().unwrap().reflection_backup_sources()
    }

    /// Whether the GitHub half of the reach rule ([`Engine::leaves_repository`])
    /// counts for `reach`: for every decision under `refuse`, for the backup
    /// and the read limit under `hold_back`, and never under `full`.
    pub(crate) fn repository_half_counts(&self, reach: Reach) -> bool {
        match self.backup_sources() {
            BackupSources::Refuse => true,
            BackupSources::HoldBack => reach != Reach::Rule,
            BackupSources::Full => false,
        }
    }

    /// Whether a page of domain `page` may carry text drawn from domain
    /// `source` (both local names): whether every reader of the page may
    /// read text drawn from `source` anyway. Two halves: the accounts here,
    /// whose rule and whose idea of a reader are
    /// [`crate::scope::DomainAccess::readers_cover`]'s (with
    /// `reflection.cite_shared`), and, under `reflection.backup_sources:
    /// refuse` only, the page's GitHub repository, whose backup branch its
    /// readers on GitHub read ([`Engine::leaves_repository`]). What the
    /// backup leaves out is [`Engine::readers_cover_in`] with
    /// [`Reach::Backup`].
    ///
    /// It never looks at who asks: the machine owner, who reads every
    /// domain, is held to it too, since the page's readers are the ones the
    /// text reaches. Every serving stack (the daemon, with or without its
    /// HTTP surface, and the embedded stdio stack) installs a resolver
    /// before it answers anything. One that tried and could not open the
    /// accounts store fails closed: no other domain is covered. Only an
    /// engine that never tried (a one-shot command or a test engine, where
    /// no accounts store is in play) answers that every page covers every
    /// domain.
    pub(crate) async fn readers_cover(&self, page: &str, source: &str) -> Result<bool> {
        self.readers_cover_in(page, source, Reach::Rule).await
    }

    /// [`Engine::readers_cover`] for `reach`: the GitHub half counts as
    /// [`Engine::repository_half_counts`] says.
    pub(crate) async fn readers_cover_in(
        &self,
        page: &str,
        source: &str,
        reach: Reach,
    ) -> Result<bool> {
        self.readers_cover_from(&mut ReaderFacts::default(), page, source, reach)
            .await
    }

    /// [`Engine::readers_cover_in`] with what the accounts store says taken
    /// from `facts` and read into it, for a question that compares many
    /// domains ([`crate::scope::DomainAccess::readers_cover_from`]). The
    /// GitHub half is asked per pair: it answers from the governor's memory.
    pub(crate) async fn readers_cover_from(
        &self,
        facts: &mut ReaderFacts,
        page: &str,
        source: &str,
        reach: Reach,
    ) -> Result<bool> {
        if self.repository_half_counts(reach) && self.leaves_repository(page, source).await? {
            return Ok(false);
        }
        let Some(access) = self.domain_access.get() else {
            // Failed closed: a stack that could not open its accounts store
            // knows no reader, so no other domain is covered.
            return Ok(self.readers_unknown().is_none());
        };
        access
            .readers_cover_from(facts, page, source, self.cite_shared())
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))
    }

    /// Whether `domain` is connected to GitHub, so its Reflection is backed
    /// up to its repository.
    pub(crate) fn on_github(&self, domain: &str) -> bool {
        self.repository_of(domain).is_some()
    }

    /// The GitHub repository `domain` is connected to, when it is.
    pub(crate) fn repository_of(&self, domain: &str) -> Option<String> {
        self.domain_entry(domain)
            .ok()
            .and_then(|entry| entry.origin.map(|origin| origin.repo))
    }

    /// Whether a page of `page` citing `source` (both local names) would
    /// carry text into the GitHub repository `page` is backed up to that
    /// some reader of that repository may not read in `source`. A page is
    /// backed up to its repository's `crystalline/reflections` branch, which
    /// every reader of the repository on GitHub reads, with an account here
    /// or without one. So, for a page on GitHub:
    ///
    /// * a source not on GitHub (a local or a virtual domain) leaves it;
    /// * a source on the same repository (two domains on one repository)
    ///   does not: one repository has one set of readers;
    /// * without a GitHub App nobody here knows a repository's readers, and
    ///   any two connected domains count as alike, as they always did;
    /// * with one, the source must be on a public repository, or the page's
    ///   repository must be private and each of its collaborators with read
    ///   or more a collaborator of the source's repository too. Both come
    ///   from the governor's cached listing ([`GithubGovernor::repository_readers`]),
    ///   never a request per check. A listing that is not known (GitHub down
    ///   past the stale window, the App not installed on either repository,
    ///   an App that cannot be used) leaves it: the check fails closed.
    ///
    /// A page not on GitHub never leaves anything: it has no backup branch.
    pub(crate) async fn leaves_repository(&self, page: &str, source: &str) -> Result<bool> {
        let Some(page_repo) = self.repository_of(page) else {
            return Ok(false);
        };
        let Some(source_repo) = self.repository_of(source) else {
            return Ok(true);
        };
        if page_repo.eq_ignore_ascii_case(&source_repo) {
            return Ok(false);
        }
        let governor = match self.repository_reach() {
            RepositoryReach::NoApp => return Ok(false),
            RepositoryReach::Unknown => return Ok(true),
            RepositoryReach::Known(governor) => governor,
        };
        let Some(page_readers) = governor.repository_readers(page).await else {
            return Ok(true);
        };
        let Some(source_readers) = governor.repository_readers(source).await else {
            return Ok(true);
        };
        Ok(!repository_covers(&page_readers, &source_readers))
    }

    /// Whether a GitHub App decides who reads a repository here, and how
    /// that is known: [`RepositoryReach::NoApp`] only when this instance
    /// positively has none (no App is configured, or the origins are served
    /// by a test provider). An App that may be saved and is still loading,
    /// or one present without a governor, is [`RepositoryReach::Unknown`].
    pub(crate) fn repository_reach(&self) -> RepositoryReach {
        let app = match self.github_app_slot_settled() {
            Some(super::github_app::AppSlot::Absent) => false,
            Some(_) => true,
            None => self.github_app_maybe_saved(),
        };
        if !app {
            return RepositoryReach::NoApp;
        }
        match self.github_governor.get() {
            Some(governor) => RepositoryReach::Known(governor.clone()),
            None => RepositoryReach::Unknown,
        }
    }

    /// Why nobody here knows who reads which domain, when that is so: no
    /// resolver is installed, and either the accounts store could not be
    /// opened, or none was there at the start and one is there now.
    pub(super) fn readers_unknown(&self) -> Option<String> {
        if self.domain_access.get().is_some() {
            return None;
        }
        if let Some(why) = self.domain_access_unavailable.get() {
            return Some(why.clone());
        }
        self.domain_access_absent
            .get()
            .filter(|path| path.exists())
            .map(|_| {
                "the accounts store was created after this server started; restart it".to_string()
            })
    }

    /// The entries of a write's `sources`, each resolved: a bare permalink
    /// is the page's own, and so is an address whose domain (in any
    /// spelling) is the page's. Another domain must be one `scope` may read
    /// engrams in; one it may not see, one nobody registered here and one a
    /// connected server serves (but see below) are refused with the bytes an
    /// unknown domain gets, naming the spelling the writer used, so a private domain's
    /// existence never shows. Then it must be one every reader of the page
    /// may read ([`Engine::readers_cover`]), whoever writes: a page never
    /// carries text drawn from a domain fewer people may read. That check
    /// comes second, so its refusal only ever names a domain the writer may
    /// open.
    ///
    /// With `may_disclose` (a person confirmed this write, see
    /// [`super::disclosure`]) a source that breaks that second check is not
    /// refused but marked [`NamedSource::disclose`]. A domain in `shared`
    /// (local names the writer shared on this page already) passes it. A stack that does not
    /// know who reads which domain refuses either way: nobody can confirm
    /// what nobody can see.
    ///
    /// A domain a connected server serves, named by its local mount name, is
    /// resolved to that server's domain when the door reaches mounts
    /// (`reaches_mounts`, [`crate::scope::ReflectionCaller::reaches_mounts`])
    /// and the page may draw on them ([`Engine::may_reach_mounts`]); the
    /// reach checks are skipped, since only the owner reads such a page.
    /// Otherwise it gets the unknown-domain refusal, as before.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn resolve_source_names<'a>(
        &self,
        own: &str,
        scope: &Scope,
        names: impl Iterator<Item = &'a String>,
        may_disclose: bool,
        shared: &HashSet<String>,
        reaches_mounts: bool,
    ) -> Result<HashMap<String, NamedSource>> {
        let mut out = HashMap::new();
        let mut context: Option<(Arc<NameTable>, HashSet<String>)> = None;
        // Worked out once, and only for a name a connected server serves.
        let mut mounts_open: Option<bool> = None;
        for name in names {
            if out.contains_key(name) {
                continue;
            }
            let (spelled, permalink) =
                match r::parse_source_name(name).map_err(EngineError::Invalid)? {
                    r::SourceName::Own(permalink) => {
                        out.insert(
                            name.clone(),
                            NamedSource {
                                domain: None,
                                permalink,
                                disclose: false,
                                server: None,
                                mount: None,
                            },
                        );
                        continue;
                    }
                    r::SourceName::Address { domain, permalink } => (domain, permalink),
                };
            if context.is_none() {
                context = Some((self.name_table_now().await, self.hidden_for(scope).await?));
            }
            let (table, hidden) = context.as_ref().expect("filled above");
            let Some(local) = table
                .resolve(&spelled)
                .filter(|local| self.knows_domain(local) && !hidden.contains(*local))
            else {
                if let Some(key) = reaches_mounts
                    .then(|| self.mounted_key(&spelled))
                    .flatten()
                    .filter(|key| self.mount_admitted(key))
                {
                    let open = match mounts_open {
                        Some(open) => open,
                        None => *mounts_open.insert(self.may_reach_mounts(own, scope).await?),
                    };
                    if open {
                        out.insert(
                            name.clone(),
                            NamedSource {
                                domain: Some(key.remote),
                                permalink,
                                disclose: false,
                                server: Some(key.server),
                                mount: Some(spelled),
                            },
                        );
                        continue;
                    }
                    // The machine owner sees this domain in the list anyway:
                    // tell them why their page may not cite it. Everyone
                    // else gets the unknown-domain answer below.
                    if super::personal::caller_is_owner(scope)
                        && crate::read_limit::admits_mounts()
                        && let Some(why) = self.not_owner_private(own).await?
                    {
                        // The shared case ends on commands to copy: no "."
                        // after them, or the last one names `<account>.`.
                        let end = if matches!(why, super::personal::NotOwnerPrivate::Shared) {
                            ""
                        } else {
                            "."
                        };
                        return Err(EngineError::Invalid(format!(
                            "'{name}': '{spelled}' comes from a connected server, and only a page in a domain only you read may cite it. {}{end}",
                            why.sentence(own, &self.owner_accounts(scope).await)
                        )));
                    }
                }
                return Err(self.unknown_domain(&spelled, hidden));
            };
            let mut disclose = false;
            let domain = if local == own {
                None
            } else {
                if let Some(why) = self.readers_unknown() {
                    return Err(EngineError::Invalid(format!(
                        "'{name}': {UNKNOWN_READERS_REFUSAL} ({why})"
                    )));
                }
                // A domain this writer shared on this page already passes
                // (`super::disclosure`): one confirmation per person, page
                // and source domain.
                let shared_here = shared.contains(local);
                if self.repository_half_counts(Reach::Rule)
                    && self.on_github(own)
                    && !self.on_github(local)
                    && !shared_here
                {
                    if !may_disclose {
                        return Err(EngineError::Invalid(format!(
                            "'{name}': {NOT_ON_GITHUB_REFUSAL}"
                        )));
                    }
                    disclose = true;
                }
                if !shared_here && !self.readers_cover(own, local).await? {
                    if !may_disclose {
                        return Err(EngineError::Invalid(format!(
                            "'{name}': {TOO_WIDE_REFUSAL}"
                        )));
                    }
                    disclose = true;
                }
                Some(table.normalize(&spelled).unwrap_or(&spelled).to_string())
            };
            out.insert(
                name.clone(),
                NamedSource {
                    domain,
                    permalink,
                    disclose,
                    server: None,
                    mount: None,
                },
            );
        }
        Ok(out)
    }

    /// The facts `sources` are held against. `own` is the page domain's
    /// facts when the caller read them already (the queue's scan of the
    /// whole domain); otherwise the page's own sources are read one seek
    /// each. Every other domain is read one seek per cited permalink, under
    /// one store lock per domain, and a domain that cannot be checked here
    /// is recorded as such.
    ///
    /// A connected source (one with a `server`) is never read from a local
    /// domain that shares its domain's name: its facts are what `remote`,
    /// the servers' answer the caller asked for, holds for it. Without
    /// `remote`, or with no answer for its domain, it is unavailable. A
    /// caller passes `remote` only when the page may reach the connected
    /// servers ([`Engine::asks_mounts`]).
    pub(crate) async fn source_facts<'a>(
        &self,
        own_domain: &str,
        own_id: DomainId,
        own: Option<HashMap<String, EngramFact>>,
        sources: impl Iterator<Item = &'a r::SourceRef>,
        remote: Option<&RemoteFacts>,
    ) -> Result<SourceFacts> {
        let mut own_wanted: BTreeSet<String> = BTreeSet::new();
        let mut foreign_wanted: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut mounted_wanted: BTreeSet<MountedKey> = BTreeSet::new();
        for src in sources {
            if let Some(key) = mounted_key_of(src) {
                mounted_wanted.insert(key);
                continue;
            }
            match &src.domain {
                None => {
                    own_wanted.insert(src.engram.clone());
                }
                Some(_) if src.server.is_some() => {}
                Some(domain) => {
                    foreign_wanted
                        .entry(domain.clone())
                        .or_default()
                        .insert(src.engram.clone());
                }
            }
        }
        let own = match own {
            Some(facts) => facts,
            None => {
                self.cited_facts(own_id, own_wanted.into_iter().collect())
                    .await?
            }
        };
        let mut foreign = HashMap::new();
        let mut local = HashMap::new();
        let mut remounted = HashMap::new();
        if !foreign_wanted.is_empty() {
            let table = self.name_table_now().await;
            for (name, permalinks) in foreign_wanted {
                if let Some(resolved) = table.resolve(&name) {
                    local.insert(name.clone(), resolved.to_string());
                }
                let checkable = self.checkable_domain(&table, &name);
                // Written while its domain was local, and that name is a
                // mount now: read through the mount.
                if checkable.is_none()
                    && let Some(key) = self.mounted_key(&name)
                {
                    mounted_wanted.insert(key.clone());
                    remounted.insert(name, key);
                    continue;
                }
                let id = match checkable {
                    Some(local) => self.reader().domain_id(&local).await?,
                    None => None,
                };
                let facts = match id {
                    Some(id) => Some(
                        self.cited_facts(id, permalinks.into_iter().collect())
                            .await?,
                    ),
                    None => None,
                };
                foreign.insert(name, facts);
            }
        }
        let mut mounted = HashMap::new();
        let mut cut = HashSet::new();
        let mut mounted_shown = HashMap::new();
        let mut templates: HashMap<String, String> = HashMap::new();
        let mut why = HashMap::new();
        for key in mounted_wanted {
            let answered = remote.and_then(|remote| remote.facts.get(&key).cloned().flatten());
            if let Some(remote) = remote
                && let Some(server) = remote.truncated.get(&key)
            {
                cut.insert(key.clone());
                why.insert(
                    key.clone(),
                    Unavailable::Cut {
                        server: server.clone(),
                    },
                );
            }
            if answered.is_none() {
                let reason = match remote {
                    // Not connected any more: no mount goes by its name.
                    _ if self.mounted_local(&key).is_none() => Unavailable::NotRegistered,
                    // The caller did not ask: it says why.
                    None => Unavailable::NotAsked {
                        server: self.server_name(&key.server),
                        why: String::new(),
                    },
                    Some(remote) => match remote.failures.get(&key) {
                        Some((server, failure)) => Unavailable::NoAnswer {
                            server: server.clone(),
                            why: no_answer_why(failure),
                        },
                        // Left out by the run's limit.
                        None if !self.mount_admitted(&key) => Unavailable::NotAsked {
                            server: self.server_name(&key.server),
                            why: super::personal::RUN_WHY.to_string(),
                        },
                        None => Unavailable::NoAnswer {
                            server: self.server_name(&key.server),
                            why: "it gave no answer".to_string(),
                        },
                    },
                };
                why.insert(key.clone(), reason);
            }
            if !templates.contains_key(&key.server) {
                let template = remote
                    .and_then(|remote| remote.templates.get(&key.server).cloned())
                    .or_else(|| self.kept_web_template(&key.server));
                if let Some(template) = template {
                    templates.insert(key.server.clone(), template);
                }
            }
            let shown = self
                .mounted_local(&key)
                .unwrap_or_else(|| format!("{} on {}", key.remote, key.server));
            mounted_shown.insert(key.clone(), shown);
            mounted.insert(key, answered);
        }
        Ok(SourceFacts {
            own,
            foreign,
            own_domain: own_domain.to_string(),
            local,
            mounted,
            cut,
            mounted_shown,
            templates,
            remounted,
            why,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sign-in note names the server to connect again, never a user or
    /// a password its address may carry.
    #[test]
    fn a_sign_in_note_names_the_server_without_userinfo() {
        let note = no_answer_why(&crystalline_remote::RemoteFailure::SignInAgain {
            url: "https://ada:s3cret@kb.example.com/crystalline".to_string(),
        });
        assert!(!note.contains("ada"), "{note}");
        assert!(!note.contains("s3cret"), "{note}");
        assert!(
            note.contains("crystalline connect https://kb.example.com/crystalline"),
            "{note}"
        );
    }

    /// The version an older server must update to is the one constant the
    /// other notes use too.
    #[test]
    fn the_older_server_note_names_the_version_constant() {
        let note = no_answer_why(&crystalline_remote::RemoteFailure::Refused(format!(
            "list_domains {}",
            crystalline_remote::NOT_REMOTE
        )));
        assert!(
            note.ends_with(super::super::personal::REMOTE_REPORTS_SINCE),
            "{note}"
        );
    }
}
