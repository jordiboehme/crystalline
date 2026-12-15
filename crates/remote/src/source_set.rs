//! The sources of one machine at run time: the saved records plus the
//! environment's, the mount table over them, and one lazily opened
//! connection per source.
//!
//! The daemon holds one for its whole life (installed on its engine), and a
//! one-shot CLI command loads its own from disk; neither touches the network
//! to build the table, which comes from each source's cached routing model.
//! [`SourceSet::refresh`] is the only thing that asks the servers for their
//! domain lists, and it writes every name it decides into `sources.json`
//! before it uses it (decision D13).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crystalline_core::time::{self, Stamp};
use serde_json::Value;

use crate::mounts::{
    Announcement, Hidden, HiddenReason, LocalDomain, Mount, MountTable, RemoteDomain, assign,
    hidden_local_sentence,
};
use crate::server_client::{
    Budget, Connection, CtlAnswer, ForwardedAgent, Health, Limits, RemoteFailure,
};
use crate::source_cache::{
    Fetched, HOOK_STATUS_FILE, ROUTING_FILE, STALE_AFTER, cached_offers, fetch_cached, read_cached,
    stale_line, stale_or_missing, unchecked_line,
};
use crate::sources::{
    REMOTE_TOKEN_ENV, SourceRecord, SourcesFile, env_source, load_sources, update_sources,
};

/// Whether an open connection still belongs to `record`: the same server,
/// account and sign-in. A disconnect and a new connect under the same name,
/// or a fresh sign-in, is another connection.
fn same_sign_in(open: &SourceRecord, record: &SourceRecord) -> bool {
    open.url == record.url
        && open.account == record.account
        && open.kind == record.kind
        && open.connected_at == record.connected_at
        && open.from_env == record.from_env
}

/// The assignment a refresh writes down: `file` with the environment's
/// source after it, decided over `offers`, and written back into `file`
/// without that source. Answers every domain a list moved, for the caller
/// to log once the file is saved (the daemon's refresh is where a listed
/// domain first offered moves, D17); the other announcements stay unsaid
/// here, as they were.
fn assign_for_refresh(
    file: &mut SourcesFile,
    env: Option<&SourceRecord>,
    local: &[LocalDomain],
    offers: impl FnOnce(&SourcesFile) -> BTreeMap<String, Vec<RemoteDomain>>,
) -> Vec<Announcement> {
    let mut combined = file.clone();
    if let Some(env) = env {
        combined.sources.push(env.clone());
    }
    let offers = offers(&combined);
    let (_, said) = assign(&mut combined, local, &offers);
    if env.is_some() {
        combined.sources.pop();
    }
    *file = combined;
    said.into_iter()
        .filter(|a| matches!(a, Announcement::Moved { .. }))
        .collect()
}

/// What tells a set that this process's HTTP client is ready: the process's
/// own first build ([`crate::server_client::warm_http_client_within`]), or a
/// gate a test holds closed to keep the set in its cold start for as long
/// as it likes ([`SourceSet::with_client_gate`]).
#[derive(Clone)]
enum ClientReady {
    Process,
    Gate(tokio::sync::watch::Receiver<bool>),
}

impl ClientReady {
    /// Whether the client is ready within `limit`.
    async fn within(&self, limit: Duration) -> bool {
        match self {
            ClientReady::Process => crate::server_client::warm_http_client_within(limit).await,
            ClientReady::Gate(gate) => {
                let mut gate = gate.clone();
                matches!(
                    tokio::time::timeout(limit, gate.wait_for(|open| *open)).await,
                    Ok(Ok(_))
                )
            }
        }
    }
}

/// Open one source's connection on a blocking thread (one bounded keychain
/// read), within `limit`.
async fn open_connection(
    record: SourceRecord,
    dir: PathBuf,
    token: Option<String>,
    limit: Duration,
    ready: ClientReady,
    limits: Limits,
    health: Health,
) -> Result<Arc<Connection>, RemoteFailure> {
    let name = record.name.clone();
    let started = std::time::Instant::now();
    // Inside the budget, and told apart: a cold process's first client
    // build is not a sign-in that did not finish in time.
    if !ready.within(limit).await {
        return Err(RemoteFailure::Starting { source: name });
    }
    let limit = limit.saturating_sub(started.elapsed());
    let opening = tokio::task::spawn_blocking(move || {
        Connection::open_with(record, &dir, move |var| {
            (var == REMOTE_TOKEN_ENV).then(|| token.clone()).flatten()
        })
    });
    match tokio::time::timeout(limit, opening).await {
        // A call that waits longer than one domain's limit goes out on a
        // connection of its own (`Connection::post_ctl`).
        Ok(Ok(opened)) => opened.map(|c| {
            Arc::new(
                c.with_connect_limit(limits.connect)
                    .with_limit(limits.one_domain)
                    .with_health(health),
            )
        }),
        Ok(Err(e)) => Err(RemoteFailure::Credential(e.to_string())),
        Err(_) => Err(RemoteFailure::Credential(format!(
            "reading the sign-in for {name} on this machine did not finish in time"
        ))),
    }
}

/// What the mounts did to a local domain just registered, for the note of
/// its report. Kept typed until it is shown, so each caller gets the
/// rendering it may see: the machine owner the sentence with the source's
/// name, anyone else the same sentence naming no server (which servers this
/// machine is connected to is the owner's business).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MountNote {
    /// A source holds `wanted`, so the domain was registered as `name`.
    Renamed {
        /// The name asked for.
        wanted: String,
        /// The name it got.
        name: String,
        /// The source that holds `wanted`.
        source: String,
    },
    /// It is the same domain as a mount of `source`, so it is hidden.
    HiddenCopy {
        /// The local domain.
        name: String,
        /// The source whose mount hides it.
        source: String,
    },
    /// A different domain under a name `source` gave out first.
    Collision {
        /// The local domain.
        name: String,
        /// The source that gave the name out first.
        source: String,
    },
}

impl MountNote {
    /// The sentence, naming the source when `name_source` is set.
    pub fn render(&self, name_source: bool) -> String {
        match (self, name_source) {
            (
                MountNote::Renamed {
                    wanted,
                    name,
                    source,
                },
                true,
            ) => format!(
                "'{wanted}' is a domain from {source} on this machine, so this local domain is registered as '{name}'"
            ),
            (MountNote::Renamed { wanted, name, .. }, false) => format!(
                "'{wanted}' is a domain from a connected server on this machine, so this local domain is registered as '{name}'"
            ),
            (MountNote::HiddenCopy { name, source }, name_source) => hidden_local_sentence(
                name,
                HiddenReason::Copy,
                name_source.then_some(source.as_str()),
            ),
            (MountNote::Collision { name, source }, name_source) => hidden_local_sentence(
                name,
                HiddenReason::Collision,
                name_source.then_some(source.as_str()),
            ),
        }
    }
}

/// What the machine owner reads about a local domain a connected server
/// hides: in `status`, in `doctor`, and as the refusal of a removal or a
/// rename of it (ruling F8 REVISED).
pub fn hidden_sentence(hidden: &Hidden) -> String {
    hidden_local_sentence(&hidden.local, hidden.reason, Some(&hidden.source))
}

/// The mounted part of the routing block, and one staleness line per source
/// whose part may be out of date.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MountedRouting {
    /// Every mounted domain, with its bullets.
    pub domains: Vec<Mount>,
    /// The notes, one per stale source.
    pub stale: Vec<String>,
}

struct Inner {
    file: SourcesFile,
    /// Counts every [`SourceSet::reload`], so a refresh that read the file
    /// before one never stores its older copy over the newer one.
    generation: u64,
    table: Arc<MountTable>,
    /// The names a source with no usable cache keeps in `sources.json`, as
    /// mounts for routing only: a call for one goes to that source, which
    /// answers it or is named as unreachable, and never falls to a local
    /// copy (decision D19).
    reserved: Vec<Mount>,
    failures: BTreeMap<String, String>,
    /// What a server wrote alongside a failure, for `status` and `doctor`.
    failure_details: BTreeMap<String, String>,
}

/// The sources of this machine.
pub struct SourceSet {
    remote_dir: PathBuf,
    env_source: Option<SourceRecord>,
    env_token: Option<String>,
    inner: RwLock<Inner>,
    /// This machine's own domains. Apart from `inner`, so the save in
    /// [`SourceSet::refresh`] reads them as they are when it decides names.
    local: Arc<RwLock<Vec<LocalDomain>>>,
    /// Held while a table is computed, so two rebuilds never swap in an
    /// older table after a newer one. Readers of the table never take it.
    rebuilding: std::sync::Mutex<()>,
    /// Never held across an await.
    connections: std::sync::Mutex<BTreeMap<String, Arc<Connection>>>,
    /// The configuration file's stamp when the local domains were last
    /// read, `None` before the first look.
    local_stamp: std::sync::Mutex<Option<ConfigStamp>>,
    /// The routing refresh running in the background, if one is
    /// ([`SourceSet::refresh_in_background`]).
    background: std::sync::Mutex<Option<BackgroundRefresh>>,
    /// What says this process's HTTP client is ready.
    client_ready: ClientReady,
    /// The limits a forwarded call runs within.
    limits: Limits,
    /// Where its connections keep their down windows: this process's
    /// shared record, or a test's own.
    health: Health,
    /// Every local session a call was forwarded for, with the sources it
    /// reached: who [`SourceSet::end_session`] tells. Never held across an
    /// await.
    sessions: std::sync::Mutex<BTreeMap<String, BTreeSet<String>>>,
}

/// A routing refresh running in the background: when it began, and where its
/// outcome (the sources it did not get to ask) arrives.
#[derive(Clone)]
pub struct BackgroundRefresh {
    /// When the refresh began.
    pub started: Stamp,
    /// `None` while it runs; then the sources it did not get to ask because
    /// this process was still setting up its network connection.
    pub outcome: tokio::sync::watch::Receiver<Option<BTreeSet<String>>>,
}

impl BackgroundRefresh {
    /// Whether it is still running: no outcome yet, and its task still holds
    /// the sender.
    fn running(&self) -> bool {
        self.outcome.borrow().is_none() && self.outcome.has_changed().is_ok()
    }
}

/// What a stat says about the configuration file: its modification time
/// and length, `None` when it does not exist. Comparing two is how a caller
/// knows a hand edit happened without reading and parsing the file.
pub type ConfigStamp = Option<(Option<std::time::SystemTime>, u64)>;

impl SourceSet {
    /// The sources saved under `remote_dir`, plus the environment's, with the
    /// table built from their caches. A file this build cannot read is no
    /// sources and a warning, never a reason to stop.
    pub fn load(
        remote_dir: PathBuf,
        local: Vec<LocalDomain>,
        env: impl Fn(&str) -> Option<String>,
    ) -> SourceSet {
        let file = load_sources(&remote_dir).unwrap_or_else(|e| {
            tracing::warn!("the connected servers could not be read, so none are used: {e}");
            SourcesFile::default()
        });
        let env_source = env_source(&env, &file.names());
        let env_token = env(REMOTE_TOKEN_ENV).map(|t| t.trim().to_string());
        let set = SourceSet {
            remote_dir,
            env_source,
            env_token,
            inner: RwLock::new(Inner {
                file,
                generation: 0,
                table: Arc::new(MountTable::default()),
                reserved: Vec::new(),
                failures: BTreeMap::new(),
                failure_details: BTreeMap::new(),
            }),
            local: Arc::new(RwLock::new(local)),
            rebuilding: std::sync::Mutex::new(()),
            connections: std::sync::Mutex::new(BTreeMap::new()),
            local_stamp: std::sync::Mutex::new(None),
            background: std::sync::Mutex::new(None),
            client_ready: ClientReady::Process,
            limits: Limits::default(),
            health: Health::shared(),
            sessions: std::sync::Mutex::new(BTreeMap::new()),
        };
        set.rebuild();
        set
    }

    /// No sources at all: what an engine with nothing connected behaves as.
    /// Built directly, so it never reads a `sources.json` anywhere.
    pub fn empty() -> SourceSet {
        SourceSet {
            remote_dir: PathBuf::new(),
            env_source: None,
            env_token: None,
            inner: RwLock::new(Inner {
                file: SourcesFile::default(),
                generation: 0,
                table: Arc::new(MountTable::default()),
                reserved: Vec::new(),
                failures: BTreeMap::new(),
                failure_details: BTreeMap::new(),
            }),
            local: Arc::new(RwLock::new(Vec::new())),
            rebuilding: std::sync::Mutex::new(()),
            connections: std::sync::Mutex::new(BTreeMap::new()),
            local_stamp: std::sync::Mutex::new(None),
            background: std::sync::Mutex::new(None),
            client_ready: ClientReady::Process,
            limits: Limits::default(),
            health: Health::shared(),
            sessions: std::sync::Mutex::new(BTreeMap::new()),
        }
    }

    /// The same set, treating this process's HTTP client as still being
    /// built until `gate` reads `true`. Tests use one to hold the cold start
    /// open, so what a call or a refresh does inside it does not depend on
    /// how fast the machine builds its first client. A test seam only.
    #[doc(hidden)]
    pub fn with_client_gate(mut self, gate: tokio::sync::watch::Receiver<bool>) -> SourceSet {
        self.client_ready = ClientReady::Gate(gate);
        self
    }

    /// The same set with `limits` for its forwarded calls instead of the
    /// defaults. Tests use short ones, so a slow server takes a second rather
    /// than ten. A test seam only; a daemon sets the connect limit alone
    /// ([`SourceSet::with_connect_limit`]).
    #[doc(hidden)]
    pub fn with_limits(mut self, limits: Limits) -> SourceSet {
        self.limits = limits;
        self
    }

    /// The same set keeping its connections' down windows in `health`
    /// instead of this process's shared record. Tests use one with a short
    /// window, so a server back up is asked again at once. A test seam only.
    #[doc(hidden)]
    pub fn with_health(mut self, health: Health) -> SourceSet {
        self.health = health;
        self
    }

    /// The same set whose connects may take at most `limit`
    /// (`remote.deadline_ms`), so a server that cannot be reached fails
    /// within it on every call, a long one included.
    pub fn with_connect_limit(mut self, limit: Duration) -> SourceSet {
        self.limits.connect = limit;
        self
    }

    /// The limits a forwarded call runs within.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// `<state_dir>/remote`, or what the test gave.
    pub fn remote_dir(&self) -> &Path {
        &self.remote_dir
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    fn local(&self) -> Vec<LocalDomain> {
        self.local.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn connections(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<Connection>>> {
        self.connections.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The saved file with the environment's source after it.
    fn combined(&self, file: &SourcesFile) -> SourcesFile {
        let mut combined = file.clone();
        if let Some(env) = &self.env_source {
            combined.sources.push(env.clone());
        }
        combined
    }

    /// Recompute the table from the caches, without writing anything. The
    /// disk reads and the assignment run outside the table's lock, so a read
    /// that asks what is hidden never waits on them.
    ///
    /// A source with no usable cache (none yet, one this build cannot read,
    /// or one answered for another account) offers nothing, so it mounts
    /// nothing. Its reserved names still hold, though: every local domain
    /// under one of them is hidden until the source answers again, so a
    /// copy is never answered in the server's place while it is down
    /// (decision D19).
    fn rebuild(&self) -> Vec<Announcement> {
        let _one_at_a_time = self.rebuilding.lock().unwrap_or_else(|e| e.into_inner());
        let mut combined = self.combined(&self.read().file);
        let local = self.local();
        let offers = cached_offers(&combined, &self.remote_dir);
        let (mut table, said) = assign(&mut combined, &local, &offers);
        let mut held = Vec::new();
        for source in &combined.sources {
            if offers.contains_key(&source.name) {
                continue;
            }
            for reserved in &source.mounts {
                if table.mount(&reserved.local).is_none() {
                    held.push(Mount {
                        local: reserved.local.clone(),
                        remote: reserved.remote.clone(),
                        source: source.name.clone(),
                        bullets: Vec::new(),
                        domain_read_only: false,
                        reflect_open: 0,
                        hint: None,
                        replaces_local: false,
                    });
                }
                if local.iter().any(|d| d.name == reserved.local)
                    && !table
                        .hidden(&reserved.local)
                        .any(|h| h.source == source.name)
                {
                    table.shadowed.push(Hidden {
                        local: reserved.local.clone(),
                        source: source.name.clone(),
                        reason: HiddenReason::Copy,
                        by: reserved.local.clone(),
                    });
                }
            }
        }
        let mut inner = self.write();
        inner.table = Arc::new(table);
        inner.reserved = held;
        said
    }

    /// The mount table as it stands.
    pub fn table(&self) -> Arc<MountTable> {
        self.read().table.clone()
    }

    /// The table calls are routed by: [`SourceSet::table`] plus the names a
    /// source with no usable cache keeps in `sources.json`, each as a mount
    /// of that source. So a call for such a name goes to its source (and
    /// says so when it is down), and a call over all domains asks it and
    /// names it when it does not answer. Never listed in a routing block.
    pub fn routing_table(&self) -> Arc<MountTable> {
        let inner = self.read();
        if inner.reserved.is_empty() {
            return inner.table.clone();
        }
        let mut table = (*inner.table).clone();
        table.mounts.extend(inner.reserved.iter().cloned());
        Arc::new(table)
    }

    /// The local domains hidden while their source is connected: a copy of
    /// a mounted domain, or a different local domain under a name a source
    /// gave out first. Built from the caches, so a source that is down keeps
    /// them hidden; a hidden copy is never an offline fallback.
    pub fn shadowed(&self) -> BTreeSet<String> {
        self.read()
            .table
            .shadowed
            .iter()
            .map(|h| h.local.clone())
            .collect()
    }

    /// Whether this machine has no source at all.
    pub fn is_empty(&self) -> bool {
        self.read().file.sources.is_empty() && self.env_source.is_none()
    }

    /// Every source, in connect order, the environment's last.
    pub fn records(&self) -> Vec<SourceRecord> {
        self.combined(&self.read().file).sources
    }

    /// One source by name.
    pub fn record(&self, name: &str) -> Option<SourceRecord> {
        self.records().into_iter().find(|s| s.name == name)
    }

    /// The source that holds `local` on this machine: the one that mounts it,
    /// or the one whose `sources.json` record keeps it for a domain it does
    /// not offer right now. `None` when no source holds that name.
    pub fn holder_of(&self, local: &str) -> Option<String> {
        if let Some(source) = self.table().source_of(local) {
            return Some(source.to_string());
        }
        self.records()
            .into_iter()
            .find(|s| s.mounts.iter().any(|m| m.local == local))
            .map(|s| s.name)
    }

    /// A source's server URL.
    pub fn source_url(&self, name: &str) -> Option<String> {
        self.record(name).map(|s| s.url)
    }

    /// The last failure of each source that has one, for `status`.
    pub fn failures(&self) -> BTreeMap<String, String> {
        self.read().failures.clone()
    }

    /// What a server wrote beside its last failure, for `status` and
    /// `doctor` only.
    pub fn failure_details(&self) -> BTreeMap<String, String> {
        self.read().failure_details.clone()
    }

    /// This machine's own domains changed: recompute who is shadowed.
    pub fn set_local(&self, local: Vec<LocalDomain>) -> Vec<Announcement> {
        *self.local.write().unwrap_or_else(|e| e.into_inner()) = local;
        self.rebuild()
    }

    /// [`SourceSet::set_local`] when `local` differs from the domains the
    /// table was built with, `None` (and no rebuild) when it does not: what
    /// the daemon calls on every routed call and on its poller's cheap tick,
    /// so a hand edit of config.yaml reaches the table without a restart.
    pub fn set_local_if_changed(&self, local: Vec<LocalDomain>) -> Option<Vec<Announcement>> {
        if self.local() == local {
            return None;
        }
        Some(self.set_local(local))
    }

    /// Record `stamp` as the configuration file's, and answer whether it
    /// differs from the one recorded before (always true the first time):
    /// whether the local domains need reading again.
    pub fn note_config_stamp(&self, stamp: ConfigStamp) -> bool {
        let mut seen = self.local_stamp.lock().unwrap_or_else(|e| e.into_inner());
        if seen.as_ref() == Some(&stamp) {
            return false;
        }
        *seen = Some(stamp);
        true
    }

    /// [`SourceSet::reload`] when `sources.json` on disk differs from the
    /// file this set holds, `None` otherwise: a `connect` or `disconnect`
    /// that ran while the daemon could not be told, or a hand edit, reaches
    /// the running daemon on its poller's cheap tick. A file that cannot be
    /// read is left to the next full reload.
    pub fn reload_if_changed(&self) -> Option<Vec<Announcement>> {
        // [`SourceSet::empty`] has no folder to read.
        if self.remote_dir.as_os_str().is_empty() {
            return None;
        }
        let on_disk = load_sources(&self.remote_dir).ok()?;
        if on_disk == self.read().file {
            return None;
        }
        Some(self.reload())
    }

    /// `sources.json` changed under this process (a CLI `connect`,
    /// `disconnect` or rename): read it again and forget the connections of
    /// sources that are gone.
    pub fn reload(&self) -> Vec<Announcement> {
        let file = load_sources(&self.remote_dir).unwrap_or_else(|e| {
            tracing::warn!("the connected servers could not be read, so none are used: {e}");
            SourcesFile::default()
        });
        let records = self.combined(&file).sources;
        {
            let mut inner = self.write();
            inner.file = file;
            inner.generation += 1;
        }
        self.connections().retain(|name, open| {
            records
                .iter()
                .any(|r| &r.name == name && same_sign_in(open.source(), r))
        });
        self.rebuild()
    }

    /// `crystalline domain rename <local> <new> --local` on a mounted
    /// domain: the override is the source's own record of that name. Refused
    /// when `new` is taken here, by a local domain, an alias or another
    /// mount.
    pub fn rename_local(&self, local: &str, new: &str) -> Result<(), String> {
        let table = self.table();
        let Some(mount) = table.mount(local).cloned() else {
            return Err(format!("'{local}' is not a domain from a connected server"));
        };
        if self
            .env_source
            .as_ref()
            .is_some_and(|e| e.name == mount.source)
        {
            return Err(format!(
                "'{local}' comes from {}, the server CRYSTALLINE_REMOTE_URL names, and its \
                 domains are named again at every start, so a new name would not last; \
                 connect that server with crystalline connect to keep a name",
                mount.source
            ));
        }
        let taken = self
            .local()
            .iter()
            .any(|d| d.name == new || d.aliases.iter().any(|a| a == new))
            || table.mount(new).is_some()
            || self
                .read()
                .file
                .sources
                .iter()
                .any(|s| s.mounts.iter().any(|m| m.local == new));
        if taken {
            return Err(format!(
                "the name '{new}' is taken on this machine; pick another"
            ));
        }
        crystalline_core::config::registration::validate_domain_name(new)?;
        let renamed = update_sources(&self.remote_dir, |file| {
            if let Some(source) = file.find_mut(&mount.source)
                && let Some(record) = source.mounts.iter_mut().find(|m| m.remote == mount.remote)
            {
                record.local = new.to_string();
                return Ok(true);
            }
            Ok(false)
        })
        .map_err(|e| e.to_string())?;
        self.reload();
        if renamed {
            Ok(())
        } else {
            Err(format!(
                "{} is no longer connected on this machine, so '{local}' was not renamed",
                mount.source
            ))
        }
    }

    /// The open connection to `record`, when it is still that sign-in's.
    fn open_for(&self, record: &SourceRecord) -> Option<Arc<Connection>> {
        self.connections()
            .get(&record.name)
            .filter(|open| same_sign_in(open.source(), record))
            .cloned()
    }

    /// Keep a connection just opened, replacing one of an earlier sign-in.
    fn keep(&self, opened: &Arc<Connection>) {
        self.connections()
            .insert(opened.source().name.clone(), opened.clone());
    }

    /// The connection to one source, opened on first use and opened again
    /// when the source's record changed (a new sign-in, or a disconnect and a
    /// connect under the same name). The keychain read runs on a blocking
    /// thread, within `limit`.
    async fn connection(
        &self,
        name: &str,
        limit: Duration,
    ) -> Result<Arc<Connection>, RemoteFailure> {
        let record = self.record(name).ok_or_else(|| {
            RemoteFailure::Refused(format!("no connected server is called {name}"))
        })?;
        if let Some(open) = self.open_for(&record) {
            return Ok(open);
        }
        let opened = open_connection(
            record,
            self.remote_dir.clone(),
            self.env_token.clone(),
            limit,
            self.client_ready.clone(),
            self.limits,
            self.health.clone(),
        )
        .await?;
        self.keep(&opened);
        Ok(opened)
    }

    /// Ask every source at once, each within `deadline`, opening the
    /// connections it needs inside that time too.
    async fn fetch_all(
        &self,
        cmd: &'static str,
        file: &'static str,
        deadline: Duration,
    ) -> Vec<(String, Fetched)> {
        self.fetch_some(cmd, file, deadline, None).await
    }

    /// [`SourceSet::fetch_all`], for one source only when `only` names it.
    async fn fetch_some(
        &self,
        cmd: &'static str,
        file: &'static str,
        deadline: Duration,
        only: Option<&str>,
    ) -> Vec<(String, Fetched)> {
        let mut tasks = tokio::task::JoinSet::new();
        let mut names = BTreeMap::new();
        let records: Vec<SourceRecord> = self
            .records()
            .into_iter()
            .filter(|r| only.is_none_or(|name| r.name == name))
            .collect();
        for record in records.clone() {
            let open = self.open_for(&record);
            let dir = self.remote_dir.clone();
            let token = self.env_token.clone();
            let name = record.name.clone();
            let ready = self.client_ready.clone();
            let connect = self.limits;
            let health = self.health.clone();
            let handle = tasks.spawn(async move {
                let started = std::time::Instant::now();
                let (opened, fresh) = match open {
                    Some(open) => (Ok(open), false),
                    None => (
                        open_connection(
                            record.clone(),
                            dir.clone(),
                            token,
                            deadline,
                            ready,
                            connect,
                            health,
                        )
                        .await,
                        true,
                    ),
                };
                let fetched = match &opened {
                    Ok(connection) => {
                        let left = deadline.saturating_sub(started.elapsed());
                        fetch_cached(connection, cmd, file, left).await
                    }
                    // Not asked at all: the cache is served as it is, and
                    // nothing is recorded against the source.
                    Err(starting @ RemoteFailure::Starting { .. }) => {
                        let host_dir = record.host_dir(&dir);
                        match read_cached(&host_dir, file, &record.account) {
                            Some(cached) => Fetched::Stale {
                                cached,
                                failure: starting.clone(),
                            },
                            None => Fetched::Missing(starting.clone()),
                        }
                    }
                    Err(failure) => {
                        let host_dir = record.host_dir(&dir);
                        let cached = read_cached(&host_dir, file, &record.account);
                        stale_or_missing(&host_dir, file, cached, failure.clone())
                    }
                };
                let kept = opened.ok().filter(|_| fresh);
                (record.name, kept, fetched)
            });
            names.insert(handle.id(), name);
        }
        let mut out = Vec::new();
        while let Some(done) = tasks.join_next_with_id().await {
            match done {
                Ok((_, (name, kept, fetched))) => {
                    if let Some(opened) = kept {
                        self.keep(&opened);
                    }
                    out.push((name, fetched));
                }
                Err(e) => {
                    let name = names.get(&e.id()).cloned().unwrap_or_default();
                    tracing::warn!("asking {name} stopped before it answered: {e}");
                    out.push((
                        name.clone(),
                        Fetched::Missing(RemoteFailure::Refused(format!(
                            "asking {name} stopped before it answered"
                        ))),
                    ));
                }
            }
        }
        out.sort_by_key(|(name, _)| records.iter().position(|s| &s.name == name));
        out
    }

    /// Ask every source for its routing model (conditionally, through its
    /// etag), each within `deadline` and all at once; write every name the
    /// answers decide into `sources.json`; rebuild the table. Answers what
    /// each source came back with.
    pub async fn refresh(&self, deadline: Duration) -> Vec<(String, Fetched)> {
        self.refresh_some(deadline, None).await
    }

    /// [`SourceSet::refresh`] for one source: what a domain created or
    /// removed on it from this machine needs, so the new mount or the gone
    /// one shows at once rather than at the next poll. Every other source
    /// keeps what it had. `None` when no source has that name.
    pub async fn refresh_source(&self, name: &str, deadline: Duration) -> Option<Fetched> {
        self.refresh_some(deadline, Some(name))
            .await
            .into_iter()
            .find(|(source, _)| source == name)
            .map(|(_, fetched)| fetched)
    }

    /// Take `remote` from `source` too, when the source takes only the
    /// domains `connect --domains` chose: a domain created there from this
    /// machine is one the person wants here. A source that takes every
    /// domain is left as it is. Written to `sources.json` before the next
    /// refresh reads it.
    pub fn take_domain(&self, source: &str, remote: &str) -> Result<(), String> {
        let chose = self.record(source).is_some_and(|r| {
            r.domains
                .as_ref()
                .is_some_and(|d| !d.iter().any(|n| n == remote))
        });
        if !chose {
            return Ok(());
        }
        update_sources(&self.remote_dir, |file| {
            if let Some(record) = file.find_mut(source)
                && let Some(list) = record.domains.as_mut()
                && !list.iter().any(|n| n == remote)
            {
                list.push(remote.to_string());
                list.sort();
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        self.reload();
        Ok(())
    }

    async fn refresh_some(&self, deadline: Duration, only: Option<&str>) -> Vec<(String, Fetched)> {
        let fetched = self
            .fetch_some("routing_bullets", ROUTING_FILE, deadline, only)
            .await;
        let generation = {
            let mut inner = self.write();
            for (name, outcome) in &fetched {
                match outcome {
                    Fetched::Fresh(_) => {
                        inner.failures.remove(name);
                        inner.failure_details.remove(name);
                    }
                    // A source this process did not get to ask keeps
                    // whatever it had.
                    Fetched::Stale {
                        failure: RemoteFailure::Starting { .. },
                        ..
                    }
                    | Fetched::Missing(RemoteFailure::Starting { .. }) => {}
                    Fetched::Stale { failure, .. } | Fetched::Missing(failure) => {
                        inner.failures.insert(name.clone(), failure.to_string());
                        match failure.server_text() {
                            Some(text) => {
                                inner.failure_details.insert(name.clone(), text.to_string())
                            }
                            None => inner.failure_details.remove(name),
                        };
                    }
                }
            }
            inner.generation
        };
        let local = self.local.clone();
        let dir = self.remote_dir.clone();
        let env = self.env_source.clone();
        let saved = tokio::task::spawn_blocking(move || {
            update_sources(&dir, |file| {
                // Read under the sources lock, as the domains stand now.
                let local = local.read().unwrap_or_else(|e| e.into_inner()).clone();
                let moved = assign_for_refresh(file, env.as_ref(), &local, |combined| {
                    cached_offers(combined, &dir)
                });
                Ok((file.clone(), moved))
            })
        })
        .await;
        // A name is used only once it is written down (decision D13): when
        // the save failed, the table stays as it was.
        match saved {
            Ok(Ok((file, moved))) => {
                // Said once it is written down, one line per move.
                for one in &moved {
                    tracing::info!("{one}");
                }
                let current = {
                    let mut inner = self.write();
                    let current = inner.generation == generation;
                    if current {
                        inner.file = file;
                    }
                    current
                };
                if current {
                    self.rebuild();
                } else {
                    // A reload ran meanwhile and may have read the file
                    // before this save: read it again, so memory is never
                    // behind the disk.
                    self.reload();
                }
            }
            Ok(Err(e)) => {
                tracing::warn!("the names of the connected servers could not be saved: {e}")
            }
            Err(e) => tracing::warn!("the names of the connected servers could not be saved: {e}"),
        }
        fetched
    }

    /// [`SourceSet::refresh`] within `deadline` in a task of its own, single
    /// flight: while one runs, a second call joins it rather than asking the
    /// same sources again. A caller waits on the handle as long as it likes;
    /// one that stops waiting leaves the refresh to finish and record what
    /// really happened.
    pub fn refresh_in_background(self: &Arc<Self>, deadline: Duration) -> BackgroundRefresh {
        let mut slot = self.background.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = slot.as_ref().filter(|b| b.running()) {
            return running.clone();
        }
        let (tx, rx) = tokio::sync::watch::channel(None);
        let started = BackgroundRefresh {
            started: time::now(),
            outcome: rx,
        };
        *slot = Some(started.clone());
        let set = self.clone();
        tokio::spawn(async move {
            let unasked = set
                .refresh(deadline)
                .await
                .into_iter()
                .filter(|(_, fetched)| {
                    matches!(
                        fetched,
                        Fetched::Stale {
                            failure: RemoteFailure::Starting { .. },
                            ..
                        } | Fetched::Missing(RemoteFailure::Starting { .. })
                    )
                })
                .map(|(name, _)| name)
                .collect();
            let _ = tx.send(Some(unasked));
        });
        started
    }

    /// Ask every source for its maintenance status, for the Stop hook's cache.
    pub async fn refresh_hook_status(&self, deadline: Duration) -> Vec<(String, Fetched)> {
        self.fetch_all("hook_status", HOOK_STATUS_FILE, deadline)
            .await
    }

    /// One call to one source, in that source's names, within `deadline`
    /// overall. A source inside its down window answers its failure at once.
    pub async fn forward(
        &self,
        source: &str,
        tool: &str,
        args: Value,
        agent: &ForwardedAgent,
        deadline: Duration,
    ) -> Result<Value, RemoteFailure> {
        self.forward_as(source, tool, args, agent, deadline, Budget::Own)
            .await
    }

    /// [`SourceSet::forward`] for a `deadline` that is `budget`: the
    /// source's own limit, or a caller's shorter cut, whose running out
    /// never marks the source down ([`Budget::Cut`]).
    pub async fn forward_as(
        &self,
        source: &str,
        tool: &str,
        args: Value,
        agent: &ForwardedAgent,
        deadline: Duration,
        budget: Budget,
    ) -> Result<Value, RemoteFailure> {
        let started = std::time::Instant::now();
        let connection = self.connection(source, deadline).await?;
        if let Some(session) = &agent.session {
            self.sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(session.clone())
                .or_default()
                .insert(source.to_string());
        }
        let left = deadline.saturating_sub(started.elapsed());
        connection
            .tool_within_as(tool, args, agent, left, budget)
            .await
    }

    /// One ctl command (not a tool call) sent to `source` as it stands, in
    /// the source's own names, within `deadline` overall and as `budget`:
    /// its `data`. A source inside its down window answers its failure at
    /// once.
    pub async fn command(
        &self,
        source: &str,
        request: Value,
        deadline: Duration,
        budget: Budget,
    ) -> Result<Value, RemoteFailure> {
        let started = std::time::Instant::now();
        let connection = self.connection(source, deadline).await?;
        let left = deadline.saturating_sub(started.elapsed());
        connection.ctl_data_within(request, left, budget).await
    }

    /// [`SourceSet::command`] with the whole answer: the data and its etag,
    /// or `not_modified` for a request that held the etag it still has.
    pub async fn command_answer(
        &self,
        source: &str,
        request: Value,
        deadline: Duration,
        budget: Budget,
    ) -> Result<CtlAnswer, RemoteFailure> {
        let started = std::time::Instant::now();
        let connection = self.connection(source, deadline).await?;
        let left = deadline.saturating_sub(started.elapsed());
        connection.ctl_within_as(request, left, budget).await
    }

    /// Tell every source a call of `session` reached that the session
    /// ended ([`Connection::end_session`]), each within `limit`, so the
    /// server ends the draft joins it held for the session at once. Best
    /// effort and silent: a source that cannot be reached, or an older
    /// server that refuses the command, ends them by idleness instead, and
    /// nothing is marked down for it.
    pub async fn end_session(&self, session: &str, limit: Duration) {
        let reached = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session)
            .unwrap_or_default();
        for source in reached {
            let Ok(connection) = self.connection(&source, limit).await else {
                continue;
            };
            if let Err(e) = connection.end_session(session, limit).await {
                tracing::debug!("{source} was not told a session ended: {e}");
            }
        }
    }

    /// Whether `source`'s server takes files from agents
    /// ([`crate::Connection::takes_agent_files`]), within `deadline` overall
    /// and as `budget`: a caller's shorter cut never opens the down window.
    pub async fn takes_agent_files(
        &self,
        source: &str,
        deadline: Duration,
        budget: Budget,
    ) -> Result<bool, RemoteFailure> {
        let started = std::time::Instant::now();
        let connection = self.connection(source, deadline).await?;
        let left = deadline.saturating_sub(started.elapsed());
        connection.takes_agent_files(left, budget).await
    }

    /// The version `source` names in its `status` answer, within `deadline`
    /// overall ([`crate::Connection::server_version`]).
    pub async fn server_version(
        &self,
        source: &str,
        deadline: Duration,
        budget: Budget,
    ) -> Result<Option<String>, RemoteFailure> {
        let started = std::time::Instant::now();
        let connection = self.connection(source, deadline).await?;
        let left = deadline.saturating_sub(started.elapsed());
        connection.server_version(left, budget).await
    }

    /// One file of `domain` (the source's own name) by its domain-relative
    /// path, from `source`, within `deadline` overall: the server's
    /// `{mime, size, base64}`. A source inside its down window answers its
    /// failure at once. See [`crate::Connection::file_within`].
    ///
    /// `run_limit` is the read limit of the run the read is for
    /// ([`crate::ForwardedAgent::run_limit`]).
    pub async fn fetch_file(
        &self,
        source: &str,
        domain: &str,
        path: &str,
        deadline: Duration,
        run_limit: Option<&[String]>,
    ) -> Result<Value, RemoteFailure> {
        let started = std::time::Instant::now();
        let connection = self.connection(source, deadline).await?;
        let left = deadline.saturating_sub(started.elapsed());
        connection.file_within(domain, path, left, run_limit).await
    }

    /// The mounted part of the routing block from the caches alone, for a
    /// hook with no daemon to ask (decision D20).
    pub fn mounted_routing_from_cache(&self) -> MountedRouting {
        self.cached_routing(|_| false)
    }

    /// [`SourceSet::mounted_routing_from_cache`] for a hook whose daemon did
    /// not answer in time: no copy is known to be current, so a source whose
    /// cache would otherwise read as fresh gets [`unchecked_line`] instead of
    /// no line at all.
    pub fn mounted_routing_unchecked(&self) -> MountedRouting {
        self.cached_routing(|_| true)
    }

    /// [`SourceSet::mounted_routing_from_cache`] after a refresh that did not
    /// get to ask the sources named in `unasked` (this process was still
    /// setting up its network connection): their copies are not known to be
    /// current either.
    pub fn mounted_routing_unasked(&self, unasked: &BTreeSet<String>) -> MountedRouting {
        self.cached_routing(|name| unasked.contains(name))
    }

    fn cached_routing(&self, unchecked: impl Fn(&str) -> bool) -> MountedRouting {
        let table = self.table();
        let mut stale = Vec::new();
        let mut listed: BTreeSet<String> = BTreeSet::new();
        for record in self.records() {
            match read_cached(
                &record.host_dir(&self.remote_dir),
                ROUTING_FILE,
                &record.account,
            ) {
                Some(cached) => {
                    listed.insert(record.name.clone());
                    let old = time::now()
                        .since(cached.fetched_at)
                        .to_std()
                        .is_some_and(|age| age > STALE_AFTER);
                    if cached.last_failure.is_some() || old {
                        stale.push(stale_line(
                            &record.name,
                            &record.url,
                            cached.fetched_at,
                            cached.last_failure.as_deref(),
                        ));
                    } else if unchecked(&record.name) {
                        stale.push(unchecked_line(&record.name, &record.url, cached.fetched_at));
                    }
                }
                None => stale.push(format!(
                    "Note: {} ({}) has not answered yet, so its domains are not listed here.",
                    record.name, record.url
                )),
            }
        }
        // A source with no readable cache is said to list nothing, so its
        // mounts are left out even where a table built earlier still holds
        // them.
        MountedRouting {
            domains: table
                .mounts
                .iter()
                .filter(|m| listed.contains(&m.source))
                .cloned()
                .collect(),
            stale,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mounts::{OriginIdentity, RemoteDomain};
    use crate::server_token::CredentialKind;
    use crate::sources::MountRecord;

    fn plain(name: &str, list: Option<&[&str]>) -> SourceRecord {
        SourceRecord {
            url: format!("https://crystalline.{name}.com"),
            name: name.to_string(),
            account: "ada".to_string(),
            kind: CredentialKind::Token,
            token_endpoint: None,
            revocation_endpoint: None,
            connected_at: Stamp::from_unix(1_800_000_000, 0).unwrap(),
            mounts: Vec::new(),
            domains: list.map(|l| l.iter().map(|d| d.to_string()).collect()),
            from_env: false,
        }
    }

    fn platform(name: &str) -> RemoteDomain {
        RemoteDomain {
            name: name.to_string(),
            bullets: Vec::new(),
            origin: Some(OriginIdentity {
                forge: "github.com".to_string(),
                repository: "acme/platform".to_string(),
                path: String::new(),
                branch: "main".to_string(),
            }),
            domain_read_only: false,
            reflect_open: 0,
            hint: None,
        }
    }

    #[test]
    fn the_refresh_answers_the_moves_it_writes_down_and_nothing_else() {
        let mut file = SourcesFile::default();
        file.sources.push(plain("acme", None));
        file.sources[0].mounts.push(MountRecord {
            remote: "platform".into(),
            local: "platform".into(),
        });
        file.sources.push(plain("beta", Some(&["plat"])));
        let offers = |_: &SourcesFile| {
            BTreeMap::from([
                ("acme".to_string(), vec![platform("platform")]),
                ("beta".to_string(), vec![platform("plat")]),
            ])
        };
        let moved = assign_for_refresh(&mut file, None, &[], offers);
        assert_eq!(
            moved,
            vec![Announcement::Moved {
                local: "platform".into(),
                from: "acme".into(),
                to: "beta".into(),
            }]
        );
        assert!(
            file.sources[0].mounts.is_empty(),
            "the move is written down"
        );
        assert_eq!(
            file.sources[1].mounts,
            vec![MountRecord {
                remote: "plat".into(),
                local: "platform".into(),
            }]
        );
        assert!(
            assign_for_refresh(&mut file, None, &[], offers).is_empty(),
            "a move written down is not made again at the next refresh"
        );
    }

    fn both(note: MountNote) -> (String, String) {
        (note.render(true), note.render(false))
    }

    #[test]
    fn a_renamed_note_names_the_source_only_for_the_owner() {
        let (owner, other) = both(MountNote::Renamed {
            wanted: "open".into(),
            name: "open-local".into(),
            source: "acme".into(),
        });
        assert_eq!(
            owner,
            "'open' is a domain from acme on this machine, so this local domain is registered as 'open-local'"
        );
        assert_eq!(
            other,
            "'open' is a domain from a connected server on this machine, so this local domain is registered as 'open-local'"
        );
    }

    #[test]
    fn a_hidden_copy_note_names_the_source_only_for_the_owner() {
        let (owner, other) = both(MountNote::HiddenCopy {
            name: "platform-local".into(),
            source: "acme".into(),
        });
        assert_eq!(
            owner,
            "the local domain 'platform-local' is hidden while acme is connected; disconnect acme to use it again"
        );
        assert_eq!(
            other,
            "the local domain 'platform-local' is hidden while the server it comes from is connected"
        );
    }

    #[test]
    fn a_collision_note_names_the_source_only_for_the_owner() {
        let (owner, other) = both(MountNote::Collision {
            name: "open".into(),
            source: "acme".into(),
        });
        assert_eq!(
            owner,
            "the local domain 'open' has a name acme gave out first; it is hidden until you change its name in config.yaml or disconnect acme"
        );
        assert_eq!(
            other,
            "the local domain 'open' has a name a connected server gave out first; it is hidden until you change its name in config.yaml"
        );
    }

    /// One source `acme` whose fresh routing cache offers `jordi`.
    fn one_fresh_source(dir: &Path) -> SourceRecord {
        let record = SourceRecord {
            url: "https://crystalline.acme.com".into(),
            name: "acme".into(),
            account: "ada".into(),
            kind: crate::CredentialKind::Token,
            token_endpoint: None,
            revocation_endpoint: None,
            connected_at: time::now(),
            mounts: Vec::new(),
            domains: None,
            from_env: false,
        };
        let saved = record.clone();
        update_sources(dir, |f| {
            f.sources.push(saved);
            Ok(())
        })
        .unwrap();
        crate::write_cached(
            &record.host_dir(dir),
            ROUTING_FILE,
            &crate::Cached {
                account: "ada".into(),
                etag: "e".into(),
                fetched_at: time::now(),
                data: serde_json::json!({ "domains": [{ "name": "jordi", "bullets": ["b"] }] }),
                last_failure: None,
            },
        )
        .unwrap();
        record
    }

    /// Review I1: a hook that stopped waiting for the daemon cannot call any
    /// copy current, so a fresh-looking cache still gets a line.
    #[test]
    fn a_routing_not_checked_in_time_says_so_for_every_fresh_source() {
        let dir = tempfile::tempdir().unwrap();
        one_fresh_source(dir.path());
        let set = SourceSet::load(dir.path().to_path_buf(), Vec::new(), |_| None);
        assert!(set.mounted_routing_from_cache().stale.is_empty());
        let unchecked = set.mounted_routing_unchecked();
        assert_eq!(unchecked.domains.len(), 1);
        assert_eq!(unchecked.stale.len(), 1);
        assert!(
            unchecked.stale[0].starts_with(
                "Note: acme (https://crystalline.acme.com) could not be checked in time, so its domains in this routing block are the copy from "
            ),
            "{:?}",
            unchecked.stale
        );
    }

    /// Only the named sources get the line after a refresh that did not ask
    /// them.
    #[test]
    fn an_unasked_source_alone_gets_the_unchecked_line() {
        let dir = tempfile::tempdir().unwrap();
        one_fresh_source(dir.path());
        let set = SourceSet::load(dir.path().to_path_buf(), Vec::new(), |_| None);
        assert!(
            set.mounted_routing_unasked(&BTreeSet::new())
                .stale
                .is_empty()
        );
        let named: BTreeSet<String> = ["acme".to_string()].into();
        let routing = set.mounted_routing_unasked(&named);
        assert_eq!(routing.stale.len(), 1);
        assert!(routing.stale[0].contains("could not be checked in time"));
    }

    /// Review M6: a source whose cache is gone is said to list nothing, so
    /// its mounts are not listed above that line.
    #[test]
    fn a_source_whose_cache_is_gone_lists_no_domain() {
        let dir = tempfile::tempdir().unwrap();
        let record = one_fresh_source(dir.path());
        let set = SourceSet::load(dir.path().to_path_buf(), Vec::new(), |_| None);
        assert_eq!(set.table().mounts.len(), 1);
        std::fs::remove_file(record.host_dir(dir.path()).join(ROUTING_FILE)).unwrap();
        let routing = set.mounted_routing_from_cache();
        assert!(routing.domains.is_empty(), "{:?}", routing.domains);
        assert_eq!(
            routing.stale,
            vec![
                "Note: acme (https://crystalline.acme.com) has not answered yet, so its domains are not listed here."
                    .to_string()
            ]
        );
    }

    /// Ruling (Task 16 fix round 3): the background routing refresh is single
    /// flight. A second session start while one runs joins it and asks no
    /// source again: the source, which accepts and never answers, is offered
    /// one connection, not two.
    #[tokio::test]
    async fn a_second_background_refresh_joins_the_one_running() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        crate::server_client::warm_http_client().await;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let offered = Arc::new(AtomicUsize::new(0));
        let counted = offered.clone();
        std::thread::spawn(move || {
            let mut open = Vec::new();
            for stream in listener.incoming().flatten() {
                counted.fetch_add(1, Ordering::SeqCst);
                open.push(stream);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        // The environment's source, so no credential store is touched.
        let env_url = url.clone();
        let set = Arc::new(SourceSet::load(
            dir.path().to_path_buf(),
            Vec::new(),
            move |name| match name {
                crate::sources::REMOTE_URL_ENV => Some(env_url.clone()),
                REMOTE_TOKEN_ENV => Some("cmt_env".to_string()),
                _ => None,
            },
        ));
        let first = set.refresh_in_background(Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let second = set.refresh_in_background(Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(first.started, second.started, "the second call joined");
        assert_eq!(
            offered.load(Ordering::SeqCst),
            1,
            "the source was asked once"
        );
    }

    #[test]
    fn an_environment_source_that_lists_a_domain_serves_one_name_and_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut acme = plain("acme", None);
        acme.mounts.push(MountRecord {
            remote: "platform".into(),
            local: "platform".into(),
        });
        let saved = acme.clone();
        update_sources(dir.path(), |f| {
            f.sources.push(saved);
            Ok(())
        })
        .unwrap();
        let cache = |record: &SourceRecord, domain: RemoteDomain| {
            crate::write_cached(
                &record.host_dir(dir.path()),
                ROUTING_FILE,
                &crate::Cached {
                    account: record.account.clone(),
                    etag: "e".into(),
                    fetched_at: time::now(),
                    data: serde_json::json!({ "domains": [domain] }),
                    last_failure: None,
                },
            )
            .unwrap();
        };
        cache(&acme, platform("platform"));
        let env = |name: &str| match name {
            crate::sources::REMOTE_URL_ENV => Some("https://kb.acme.com".to_string()),
            REMOTE_TOKEN_ENV => Some("cmt_x".to_string()),
            crate::sources::REMOTE_DOMAINS_ENV => Some("plat".to_string()),
            _ => None,
        };
        let kb = env_source(env, &["acme".to_string()]).unwrap();
        cache(&kb, platform("plat"));
        let set = SourceSet::load(dir.path().to_path_buf(), Vec::new(), env);
        let served = |set: &SourceSet| {
            set.table()
                .mounts
                .iter()
                .map(|m| (m.source.clone(), m.local.clone()))
                .collect::<Vec<_>>()
        };
        let first = served(&set);
        assert_eq!(first, vec![(kb.name.clone(), "platform".to_string())]);
        set.reload();
        assert_eq!(served(&set), first, "the name never flips between rebuilds");

        // What the refresh writes down, then the rebuild after it.
        let moved = update_sources(dir.path(), |file| {
            Ok(assign_for_refresh(file, Some(&kb), &[], |combined| {
                cached_offers(combined, dir.path())
            }))
        })
        .unwrap();
        assert!(moved.is_empty(), "{moved:?}");
        assert_eq!(
            load_sources(dir.path()).unwrap().sources[0].mounts,
            acme.mounts,
            "sources.json still holds acme's record"
        );
        set.reload();
        assert_eq!(served(&set), first, "nor after a refresh");
    }
}
