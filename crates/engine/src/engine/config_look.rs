//! The daemon's look at its config file: a domain the file gained is taken
//! in and synced, although nobody named it here.
//!
//! A lookup by name finds such a domain on its own ([`Engine::refresh_domain`]),
//! but a search that names no domain, and the watcher, never ask for it. So
//! the daemon looks at the file on a timer ([`Engine::look_at_config`]).
//! Only new domains are taken in. A changed setting, or a domain that left
//! the file, changes nothing here.

use super::*;
use crate::failure_watch::{FailureWatch, job_error};
use std::time::SystemTime;

/// What one look leaves for the next.
pub struct ConfigLook {
    /// Time and size of the file when it was last read. `None` when that
    /// read failed or found no file, so the next look reads again.
    stamp: Option<(SystemTime, u64)>,
    /// The names of the file that need no more work. Never derived from what
    /// the engine holds in memory; a name that was freed here leaves it.
    met: HashSet<String>,
    /// The names of the file that could not be served yet.
    waiting: HashMap<String, Waiting>,
    folders: FailureWatch,
    checks: FolderChecks,
}

/// A new domain that waits for a later look.
#[derive(Default)]
struct Waiting {
    /// Whether it was taken in already, and only its sync is missing.
    taken: bool,
    /// The last failure, `None` while it only waits for a rename or a restore.
    reason: Option<String>,
}

impl ConfigLook {
    /// A look that knows `names`: the domains the daemon started with, which
    /// its watcher and its first sync cover.
    pub fn new(names: impl IntoIterator<Item = String>) -> ConfigLook {
        ConfigLook {
            stamp: None,
            met: names.into_iter().collect(),
            waiting: HashMap::new(),
            folders: FailureWatch::new("domain folder"),
            checks: FolderChecks::new(),
        }
    }

    /// Check folders with `check` instead of asking the disk, for tests: a
    /// check may hang there as a network folder does.
    #[cfg(any(test, feature = "testing"))]
    pub fn check_folders_with(
        &mut self,
        limit: std::time::Duration,
        check: impl Fn(&Path) -> Option<String> + Send + Sync + 'static,
    ) {
        self.checks.limit = limit;
        self.checks.check = Arc::new(check);
    }

    /// `name` needs no more work.
    fn settled(&mut self, name: &str) {
        self.waiting.remove(name);
        self.folders.succeeded(name);
        self.met.insert(name.to_string());
    }

    /// `name` could not be served, for `reason`. Another reason than the last
    /// one is a new failure, so the log says at once what is wrong now.
    fn failed(&mut self, name: &str, reason: String) {
        let waiting = self.waiting.entry(name.to_string()).or_default();
        if waiting.reason.as_ref().is_some_and(|last| *last != reason) {
            self.folders.forget(name);
        }
        self.folders
            .failed(name, &reason, std::time::Instant::now());
        waiting.reason = Some(reason);
    }
}

/// The steps of [`Engine::domain_remove`] a look can fall between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalStep {
    /// The configuration without the domain is saved.
    Saved,
    /// The engine forgot the domain; its index rows are still there.
    Forgotten,
    /// Its index rows are gone; the removal still holds the store.
    Cleared,
}

/// What the file says to one look.
enum Seen {
    /// Nothing to do: the same file as before, no file, or one that cannot be
    /// read (the log has the reason, see [`ConfigReader`]).
    Nothing {
        /// Whether the stamp of the last read still stands.
        same: bool,
    },
    Domains {
        stamp: Option<(SystemTime, u64)>,
        domains: IndexMap<String, DomainEntry>,
    },
}

/// What a take-in found once it held the file still.
enum TakeIn {
    /// Taken in. `new` when nothing here served the domain before.
    Done { new: bool },
    /// The file does not hold the domain any more.
    Gone,
    /// The file cannot be read right now.
    Unreadable,
}

impl Engine {
    /// Take in every domain the config file gained since the last look, sync
    /// it, and answer the names that are served now. One stat when the file
    /// is the same as before. The caller lines up the names of served domains
    /// with their MANIFESTs ([`Engine::adopt_domain_names_after`]), which may
    /// wait long.
    ///
    /// A look runs to its end, a sync of a large domain included, and the
    /// caller starts no other one meanwhile. In document mode the file does
    /// not hold the domains, so it is not looked at.
    pub async fn look_at_config(self: &Arc<Self>, look: &mut ConfigLook) -> Vec<String> {
        if self.config_in_document() {
            return Vec::new();
        }
        let Some(path) = self.config_file_path() else {
            return Vec::new();
        };
        // Taken before the file is read: a name freed from here on waits for
        // the next look. What is taken here is not lost when the read fails,
        // because it has left `met` for good and no stamp stands.
        let freed: Vec<String> = match self.freed_names.lock().unwrap().as_mut() {
            Some(freed) => freed.drain().collect(),
            None => Vec::new(),
        };
        for name in &freed {
            look.met.remove(name);
            look.waiting.remove(name);
            look.folders.forget(name);
            look.stamp = None;
        }
        let engine = self.clone();
        let last = look.stamp;
        let read_anyway = !look.waiting.is_empty();
        let seen =
            tokio::task::spawn_blocking(move || engine.config_seen(&path, last, read_anyway));
        let domains = match seen.await {
            Ok(Seen::Domains { stamp, domains }) => {
                look.stamp = stamp;
                domains
            }
            Ok(Seen::Nothing { same }) => {
                if !same {
                    look.stamp = None;
                }
                return Vec::new();
            }
            Err(e) => {
                tracing::warn!("the look at the config file failed: {e}");
                return Vec::new();
            }
        };
        look.met.retain(|name| domains.contains_key(name));
        look.waiting.retain(|name, _| domains.contains_key(name));
        look.folders.retain(|name| domains.contains_key(name));
        look.checks.forget_answers_except(&domains);

        let mut served = Vec::new();
        for (name, entry) in &domains {
            if look.met.contains(name) || !is_servable(entry) {
                continue;
            }
            if self.look_at_domain(look, name, entry).await {
                served.push(name.clone());
            }
        }
        if !served.is_empty() {
            self.request_embed();
        }
        served
    }

    /// The look of a daemon that starts now: it knows the domains of the
    /// startup snapshot, which the watcher and the first sync cover.
    /// From here on the engine notes the names that are freed, unless the
    /// database holds the domains and no look ever reads the file.
    pub fn start_config_look(&self) -> ConfigLook {
        if !self.config_in_document() && self.config_file_path().is_some() {
            self.freed_names.lock().unwrap().get_or_insert_default();
        }
        ConfigLook::new(self.config().domains.into_keys())
    }

    /// `name` was freed here, by a removal or a rename. The next look forgets
    /// what it knew of the name: another domain the file holds under it by
    /// then is new, although no look saw the file without the name.
    pub(super) fn note_freed_name(&self, name: &str) {
        if let Some(freed) = self.freed_names.lock().unwrap().as_mut() {
            freed.insert(name.to_string());
        }
    }

    /// [`Engine::note_freed_name`] when the answered guard drops: at the end
    /// of a removal, and also when an error ends it early or its caller goes
    /// away while it waits.
    pub(super) fn note_freed_name_on_drop<'a>(&'a self, name: &'a str) -> FreedNameNote<'a> {
        FreedNameNote { engine: self, name }
    }

    /// Forget a domain another process took out of the config file. As
    /// [`Engine::forget_domain`], and the name leaves the startup snapshot
    /// too, as [`Engine::domain_remove`] does it with
    /// `Engine::commit_config`: else a domain from the start stays served,
    /// and one added again is served from its old folder. Nothing else of the
    /// file is taken over.
    ///
    /// The snapshot stays when the file still holds the name, or is missing or
    /// cannot be read, and in document mode, where the file does not hold the
    /// domains. The connected servers hear of it as well, as after a removal
    /// here: the name hides nothing of theirs and nothing of theirs hides it.
    pub fn forget_domain_removed_elsewhere(&self, name: &str) {
        if !self.config_in_document()
            && let Some(path) = self.config_file_path()
        {
            // The locks of `commit_config`, in its order. The file is read
            // under the first one, so no change of it here falls between.
            let mut held = self.file_config.write().unwrap();
            if let Ok(ConfigFile::Read(file)) = self.config_reader.read(&path)
                && !self.overlay.apply(&file).domains.contains_key(name)
            {
                held.domains.shift_remove(name);
                self.config.write().unwrap().domains.shift_remove(name);
            }
        }
        self.forget_domain(name);
        self.sync_sources_local();
    }

    /// Hold the next removal of a domain after `step` until the answered hold
    /// is released.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_removal_after(&self, step: RemovalStep) -> Arc<crate::rename::RenameHold> {
        let hold = Arc::new(crate::rename::RenameHold::default());
        *self.removal_hold.lock().unwrap() = Some((step, hold.clone()));
        hold
    }

    /// The hold above, for the removal that just finished `step`. Does
    /// nothing outside a test build.
    pub(super) async fn take_removal_hold(&self, step: RemovalStep) {
        #[cfg(any(test, feature = "testing"))]
        {
            let hold = {
                let mut armed = self.removal_hold.lock().unwrap();
                match &*armed {
                    Some((at, _)) if *at == step => armed.take().map(|(_, hold)| hold),
                    _ => None,
                }
            };
            if let Some(hold) = hold {
                hold.hold().await;
            }
        }
        #[cfg(not(any(test, feature = "testing")))]
        let _ = step;
    }

    /// Hold the next take-in of a look after its checks, right before it
    /// locks the config file, until the answered hold is released.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_take_in(&self) -> Arc<crate::rename::RenameHold> {
        let hold = Arc::new(crate::rename::RenameHold::default());
        *self.take_in_hold.lock().unwrap() = Some(hold.clone());
        hold
    }

    /// The blocking half of a look. The stamp is taken before the read, so a
    /// save between the two is seen by the next look.
    fn config_seen(&self, path: &Path, last: Option<(SystemTime, u64)>, read_anyway: bool) -> Seen {
        let stamp = std::fs::metadata(path)
            .ok()
            .filter(|meta| meta.is_file())
            .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
        if stamp.is_some() && stamp == last && !read_anyway {
            return Seen::Nothing { same: true };
        }
        match self.config_reader.read(path) {
            Ok(ConfigFile::Read(file)) => Seen::Domains {
                stamp,
                domains: self.overlay.apply(&file).domains,
            },
            // An editor that deletes and creates the file must not make every
            // domain look new, so no file is no news.
            Ok(ConfigFile::Missing) | Err(_) => Seen::Nothing { same: false },
        }
    }

    /// Serve the new domain `name`, or note in `look` why it has to wait.
    async fn look_at_domain(
        self: &Arc<Self>,
        look: &mut ConfigLook,
        name: &str,
        entry: &DomainEntry,
    ) -> bool {
        // The rename syncs the domain under the name it ends with.
        if self.is_renaming(name) {
            look.waiting.entry(name.to_string()).or_default();
            return false;
        }
        if let Some(root) = entry.file_path().filter(|_| !entry.is_virtual())
            && let Some(reason) = look.checks.problem(&root).await
        {
            look.failed(name, reason);
            return false;
        }
        #[cfg(any(test, feature = "testing"))]
        {
            let hold = self.take_in_hold.lock().unwrap().take();
            if let Some(hold) = hold {
                hold.hold().await;
            }
        }
        // A domain whose sync failed was told to the watcher already. It is
        // told again once the sync works, not on every look.
        let again = look.waiting.get(name).is_some_and(|w| w.taken);
        let new = match self.take_in_from_file(name, !again).await {
            TakeIn::Done { new } => new,
            TakeIn::Gone => {
                look.waiting.remove(name);
                look.folders.forget(name);
                return false;
            }
            TakeIn::Unreadable => {
                look.waiting.entry(name.to_string()).or_default();
                return false;
            }
        };
        look.waiting.entry(name.to_string()).or_default().taken = true;
        match self.sync(Some(name)).await {
            // A rename or a restore has the domain paused: it stays new.
            Ok(report) if !passed_over(&report).is_empty() => {
                tracing::debug!(domain = name, "the sync of new domain '{name}' waits");
                false
            }
            Ok(_) => {
                if again
                    && !matches!(
                        self.take_in_from_file(name, true).await,
                        TakeIn::Done { .. }
                    )
                {
                    // The watcher has not heard of it, so it waits on.
                    return false;
                }
                look.settled(name);
                // A domain a tool or a settings change brought is in the
                // file as well, and served already.
                if new {
                    tracing::info!(
                        domain = name,
                        "domain '{name}' is new in the config file and is served now"
                    );
                }
                true
            }
            Err(EngineError::UnknownDomain { .. }) => {
                tracing::debug!(
                    domain = name,
                    "domain '{name}' was removed while the look at the config file took it in"
                );
                look.waiting.remove(name);
                look.folders.forget(name);
                false
            }
            // Another instance hosts it: served from the database here.
            Err(EngineError::Conflict(why)) => {
                tracing::info!(
                    domain = name,
                    "new domain '{name}' is not synced here: {why}"
                );
                look.settled(name);
                false
            }
            Err(e) => {
                look.failed(name, job_error(&e));
                false
            }
        }
    }

    /// [`Engine::take_in`] for a domain the config file holds right now. The
    /// file is read again under the lock every change of it takes, so a
    /// removal is either done before (the name is gone, nothing happens) or
    /// comes after, and its [`Engine::forget_domain`] undoes the take-in.
    async fn take_in_from_file(self: &Arc<Self>, name: &str, tell_watcher: bool) -> TakeIn {
        let engine = self.clone();
        let name = name.to_string();
        let taken = tokio::task::spawn_blocking(move || {
            let _still = engine.file_config.read().unwrap();
            let Ok(fresh) = engine.reread_config() else {
                return TakeIn::Unreadable;
            };
            match fresh.domains.get(&name).filter(|entry| is_servable(entry)) {
                Some(entry) => TakeIn::Done {
                    new: engine.take_in(&name, entry, tell_watcher),
                },
                None => TakeIn::Gone,
            }
        });
        taken.await.unwrap_or_else(|e| {
            tracing::warn!("taking in a new domain of the config file failed: {e}");
            TakeIn::Unreadable
        })
    }

    /// Serve `entry` under `name` from now on, although this engine started
    /// without it: cached beside the startup snapshot and, for a file domain
    /// on the daemon, told to the watcher. A name the snapshot holds (a
    /// settings change brought it there) keeps the snapshot's entry, which
    /// every lookup answers with. Answers whether nothing here served the
    /// name before.
    pub(super) fn take_in(&self, name: &str, entry: &DomainEntry, tell_watcher: bool) -> bool {
        let in_snapshot = self.config.read().unwrap().domains.get(name).cloned();
        // Before the domain is served: kept texts left under its name belong
        // to an earlier domain of that name. Those of a domain that is served
        // already are its own.
        let new =
            in_snapshot.is_none() && !self.discovered_domains.read().unwrap().contains_key(name);
        if new {
            self.set_aside_kept_for_discovered(name);
        }
        let served = match in_snapshot {
            Some(held) => held,
            None => {
                self.discovered_domains
                    .write()
                    .unwrap()
                    .insert(name.to_string(), entry.clone());
                entry.clone()
            }
        };
        self.mark_names_stale();
        if tell_watcher
            && let Some(tx) = &self.watch_tx
            && !served.is_virtual()
            && let Some(root) = served.file_path()
        {
            let _ = tx.send(WatchEvent::Add(name.to_string(), root));
        }
        new
    }
}

/// See [`Engine::note_freed_name_on_drop`].
pub(super) struct FreedNameNote<'a> {
    engine: &'a Engine,
    name: &'a str,
}

impl Drop for FreedNameNote<'_> {
    fn drop(&mut self) {
        self.engine.note_freed_name(self.name);
    }
}

/// Whether there is something to serve: a folder, or the database.
fn is_servable(entry: &DomainEntry) -> bool {
    entry.is_virtual() || entry.file_path().is_some()
}

/// The domains a sync passed over.
fn passed_over(report: &Value) -> &[Value] {
    report["skipped"].as_array().map_or(&[], Vec::as_slice)
}

/// Says why a folder cannot be served, `None` when it can.
type FolderCheck = Arc<dyn Fn(&Path) -> Option<String> + Send + Sync>;

/// The checks of the folders of new domains.
struct FolderChecks {
    check: FolderCheck,
    /// How long a look waits for one folder.
    limit: std::time::Duration,
    /// The checks that did not answer in time. While one still hangs, its
    /// folder is not asked again: each check holds a thread. The answer of one
    /// that came late is used once, by the next look that asks.
    late: HashMap<PathBuf, tokio::task::JoinHandle<Option<String>>>,
}

impl FolderChecks {
    fn new() -> FolderChecks {
        FolderChecks {
            check: Arc::new(folder_problem),
            limit: std::time::Duration::from_secs(5),
            late: HashMap::new(),
        }
    }

    /// Drop the late answers for folders none of `domains` has any more, so
    /// they do not pile up.
    fn forget_answers_except(&mut self, domains: &IndexMap<String, DomainEntry>) {
        self.late.retain(|root, check| {
            !check.is_finished()
                || domains
                    .values()
                    .any(|entry| entry.file_path().as_ref() == Some(root))
        });
    }

    /// Why `root` cannot be served, `None` when it can. Outside every lock and
    /// for a limited time: a network folder can hang, and the other new
    /// domains must not wait for it.
    async fn problem(&mut self, root: &Path) -> Option<String> {
        let too_late = format!(
            "the folder {} did not answer within {:?}",
            root.display(),
            self.limit
        );
        if let Some(check) = self.late.remove(root) {
            if check.is_finished() {
                return check.await.unwrap_or_else(|e| Some(e.to_string()));
            }
            self.late.insert(root.to_path_buf(), check);
            return Some(too_late);
        }
        let (check, asked) = (self.check.clone(), root.to_path_buf());
        let mut checking = tokio::task::spawn_blocking(move || check(&asked));
        match tokio::time::timeout(self.limit, &mut checking).await {
            Ok(answer) => answer.unwrap_or_else(|e| Some(e.to_string())),
            Err(_) => {
                self.late.insert(root.to_path_buf(), checking);
                Some(too_late)
            }
        }
    }
}

/// Why the folder of a domain cannot be served, `None` when it can.
fn folder_problem(root: &Path) -> Option<String> {
    let shown = root.display();
    match std::fs::metadata(root) {
        Ok(meta) if meta.is_dir() => None,
        Ok(_) => Some(format!("{shown} is not a folder")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Some(format!("the folder {shown} does not exist"))
        }
        Err(e) => Some(format!("the folder {shown} cannot be opened: {e}")),
    }
}
