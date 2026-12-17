//! Restoring a home instance's Reflection from its backup branch: when a
//! restore is due, the gate it holds closed, the places that start one and
//! the pass that retries one. The download and the file writes are
//! [`crystalline_remote::reflections_restore`].
//!
//! A restore is due when the Reflection takes effect here with this
//! instance as its home on a GitHub-connected domain, no restore has
//! finished for it, this instance never backed it up, and its folder holds
//! no backed-up file (the starter pact a switch writes does not count).
//! From the moment one is due its marker is on disk, and
//! [`Engine::reflection_state`] answers `Restoring` until it finished, so
//! no Reflection work runs on the domain here.

use crystalline_core::reflection::{ReflectionHome, ReflectionState};
use crystalline_remote::reflections_restore::{self as restore, RestoreOutcome};

use super::*;
use crate::reflection_backup::BackupCause;

/// Whether a restore is due for a domain, decided without the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestoreDecision {
    /// This instance is not the domain's home, or the domain has no origin:
    /// nothing to decide.
    NotHome,
    /// A restore finished earlier, or this instance backed the Reflection
    /// up already.
    Finished,
    /// The folder held a backed-up file: nothing is written, and that is
    /// recorded as the finished restore.
    NotEmpty,
    /// A restore is due and its marker is on disk.
    Due,
}

/// The `reflection_restore` block of an answer for a finished restore.
pub(crate) fn restore_json(outcome: &RestoreOutcome) -> Value {
    match outcome {
        RestoreOutcome::Restored {
            commit,
            files,
            skipped_large,
        } => json!({
            "state": outcome.word(),
            "commit": commit,
            "files": files,
            "skipped_large": skipped_large,
        }),
        RestoreOutcome::NothingToRestore { commit } => json!({
            "state": outcome.word(),
            "commit": commit,
            "files": 0,
            "skipped_large": [],
        }),
        RestoreOutcome::SkippedNotEmpty => json!({
            "state": outcome.word(),
            "commit": null,
            "files": 0,
            "skipped_large": [],
        }),
    }
}

/// The `reflection_restore` block for a restore that has not finished yet:
/// the gate stays closed and the daemon tries again.
pub(crate) fn pending_restore_json(error: Option<&str>) -> Value {
    let mut out = json!({
        "state": "pending",
        "commit": null,
        "files": 0,
        "skipped_large": [],
    });
    if let Some(error) = error {
        out["error"] = json!(error);
    }
    out
}

/// Whether `bytes` at `inner` (a path inside the Reflection folder) is the
/// starter pact a switch writes for `domain`: the same text once the
/// section ids, which are random, are left out.
fn is_starter_pact(domain: &str, inner: &str, bytes: &[u8]) -> bool {
    if !inner.eq_ignore_ascii_case(crystalline_core::reflection::PACT_FILE) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    without_ids(text) == without_ids(&super::reflection::pact_starter(domain))
}

/// `text` without its section id lines.
fn without_ids(text: &str) -> String {
    text.lines()
        .filter(|line| crystalline_core::reflection::parse_id_line(line).is_none())
        .collect::<Vec<_>>()
        .join("\n")
}

impl Engine {
    /// Whether `domain` has a restore from its backup branch started and not
    /// finished: a domain with an origin whose marker is on disk. One stat.
    pub(crate) fn reflection_restore_pending(&self, domain: &str) -> bool {
        self.domain_entry(domain)
            .is_ok_and(|entry| entry.origin.is_some())
            && self
                .origin_state_dir(domain)
                .is_ok_and(|dir| restore::is_pending(&dir))
    }

    /// The registered domains whose Reflection waits for its restore from
    /// the backup branch, sorted: what `crystalline status` names.
    /// Reads the registrations this engine holds in memory, never the
    /// configuration file: a status call must not pick up a domain the
    /// daemon has not loaded yet.
    pub fn reflection_restores_pending(&self) -> Vec<String> {
        let held = self.config.read().unwrap().domains.clone();
        let mut out: Vec<String> = held
            .iter()
            .filter(|(_, entry)| entry.origin.is_some())
            .filter(|(domain, _)| {
                self.origin_state_dir(domain)
                    .is_ok_and(|dir| restore::is_pending(&dir))
            })
            .map(|(domain, _)| domain.clone())
            .collect();
        out.sort();
        out
    }

    /// Decide whether a restore is due for the registered `domain`, and
    /// write its marker when it is. A folder that already holds a backed-up
    /// file is recorded as finished here, with one INFO line. Asks no
    /// network.
    pub(crate) async fn decide_reflection_restore(&self, domain: &str) -> Result<RestoreDecision> {
        let Ok(entry) = self.domain_entry(domain) else {
            return Ok(RestoreDecision::NotHome);
        };
        if entry.origin.is_none() {
            return Ok(RestoreDecision::NotHome);
        }
        let dir = self.origin_state_dir(domain)?;
        if restore::is_pending(&dir) {
            return Ok(RestoreDecision::Due);
        }
        if restore::is_finished(&dir) {
            return Ok(RestoreDecision::Finished);
        }
        // A marker only where the restore may run, so the gate and the
        // restore never disagree.
        if !self.restore_runs_here(domain).await? {
            return Ok(RestoreDecision::NotHome);
        }
        let ContentSource::File { root } = self.read_source(domain) else {
            return Ok(RestoreDecision::NotHome);
        };
        self.reflection_restore_due_at(domain, &root, &dir)
    }

    /// The decision for the folder at `root` of a domain this instance is
    /// the home of, whose origin state lives in `dir` and whose restore has
    /// not finished. Also used by a connect, before the domain is
    /// registered.
    pub(crate) fn reflection_restore_due_at(
        &self,
        domain: &str,
        root: &Path,
        dir: &Path,
    ) -> Result<RestoreDecision> {
        let ignore = |inner: &str, bytes: &[u8]| is_starter_pact(domain, inner, bytes);
        if restore::holds_backed_up_file(root, &ignore)? {
            restore::finish_skipped(dir)?;
            tracing::info!(
                domain = %domain,
                "reflection restore: the Reflection of {domain} already has files here, so nothing was restored from the backup branch"
            );
            return Ok(RestoreDecision::NotEmpty);
        }
        restore::begin(dir)?;
        Ok(RestoreDecision::Due)
    }

    /// The decision of a connect, for the folder at `root` it just
    /// subscribed and the origin state in `dir`, before the domain is
    /// registered: due when the MANIFEST there switches the Reflection on
    /// with this instance as its home and the folder holds no backed-up
    /// file. A record left by an earlier connect of the same name does not
    /// count: an empty folder is restored whatever an earlier life of the
    /// domain decided.
    pub(crate) fn connect_restore_decision(
        &self,
        domain: &str,
        root: &Path,
        dir: &Path,
    ) -> Result<RestoreDecision> {
        if self.read_only
            || crystalline_core::reflection_at(root) != crystalline_core::ReflectionSwitch::On
            || crystalline_index::reflection_mode(root, std::iter::empty::<&str>())
                != crystalline_core::ReflectionMode::Effective
        {
            return Ok(RestoreDecision::NotHome);
        }
        let home_here = crystalline_core::reflection_home_at(root)
            .is_some_and(|home| self.own_public_url().as_deref() == Some(home.as_str()));
        if !home_here {
            return Ok(RestoreDecision::NotHome);
        }
        if restore::is_pending(dir) {
            return Ok(RestoreDecision::Due);
        }
        self.reflection_restore_due_at(domain, root, dir)
    }

    /// Whether the restore of `domain` may run on this instance now: the
    /// Reflection takes effect here with this instance as its home (the gate
    /// aside), and on a shared database this instance holds the domain's
    /// host lock and no host move of the domain is unresolved. A new host
    /// whose disk lacks pages the previous host wrote must not write older
    /// copies from the branch over them, so the restore waits for the move
    /// like the backup does. A read-only domain or instance restores all
    /// the same: the restore brings back what the branch keeps, it is no
    /// person's write.
    pub(crate) async fn restore_runs_here(&self, domain: &str) -> Result<bool> {
        Ok(self.reflection_state_before_restore(domain, false).await?
            == (ReflectionState::On {
                home: ReflectionHome::Here,
            })
            && self.confirm_reflection_host(domain).await?.is_none()
            && !self.host_move_unresolved(domain).await)
    }

    /// Download the backup branch and write what the folder of `domain`
    /// lacks. The marker must be on disk. The caller indexes the folder and
    /// then calls [`Engine::finish_reflection_restore`].
    pub(crate) async fn fetch_reflection_restore(
        &self,
        domain: &str,
        provider: &dyn Provider,
        spec: &OriginSpec,
        root: &Path,
        dir: &Path,
    ) -> Result<restore::Fetched> {
        let replace = |inner: &str, bytes: &[u8]| is_starter_pact(domain, inner, bytes);
        let fetched = crystalline_remote::github::answers_logged_quietly(restore::fetch_and_write(
            provider, spec, root, dir, &replace,
        ))
        .await
        .inspect_err(|e| self.drop_github_credential_on_auth(e))?;
        Ok(fetched)
    }

    /// End a restore whose files are written and indexed: the backup state,
    /// the record, the marker, and the log line.
    pub(crate) fn finish_reflection_restore(
        &self,
        domain: &str,
        spec: &OriginSpec,
        root: &Path,
        dir: &Path,
        fetched: restore::Fetched,
    ) -> Result<RestoreOutcome> {
        let outcome = restore::finish(spec, root, dir, fetched)?;
        match &outcome {
            RestoreOutcome::Restored {
                commit,
                files,
                skipped_large,
            } => {
                tracing::info!(
                    domain = %domain,
                    commit = %commit,
                    files = *files,
                    "reflection restore: restored {files} files of the Reflection of {domain} from the backup branch at {commit}"
                );
                for large in skipped_large {
                    tracing::warn!(
                        domain = %domain,
                        path = %large.path,
                        bytes = large.bytes,
                        "reflection restore: {} of {domain} is too large to restore ({} bytes); the backup branch still holds it",
                        large.path,
                        large.bytes
                    );
                }
            }
            RestoreOutcome::NothingToRestore { .. } => tracing::info!(
                domain = %domain,
                "reflection restore: the backup branch holds no Reflection of {domain}, so there was nothing to restore"
            ),
            RestoreOutcome::SkippedNotEmpty => {}
        }
        Ok(outcome)
    }

    /// Run the due restore of the registered `domain` now: download, write,
    /// index, finish. Never on an instance that is not the home.
    pub(crate) async fn run_reflection_restore(
        &self,
        domain: &str,
        provider: &dyn Provider,
    ) -> Result<RestoreOutcome> {
        if !self.restore_runs_here(domain).await? {
            return Err(EngineError::Refused(format!(
                "the Reflection of '{domain}' is not served here right now, so it is not restored here"
            )));
        }
        let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
        let fetched = self
            .fetch_reflection_restore(domain, provider, &spec, &root, &dir)
            .await?;
        // Indexed before the marker goes, so the Reflection opens with its
        // pages searchable.
        self.sync(Some(domain)).await?;
        self.finish_reflection_restore(domain, &spec, &root, &dir, fetched)
    }

    /// Settle the restore question of `domain` before its backup: a backup
    /// with no saved state writes every file the branch head lacks and
    /// deletes every file of this Reflection the folder lacks, so an empty
    /// folder pushed over a branch that holds a Reflection would empty it.
    /// A folder with files records the question as settled; an empty one
    /// is restored first, with `provider`. An error stops the backup, and
    /// the marker it leaves holds the gate until the restore pass finished.
    pub(crate) async fn restore_before_backup(
        &self,
        domain: &str,
        provider: &dyn Provider,
    ) -> Result<()> {
        let dir = self.origin_state_dir(domain)?;
        if !restore::is_pending(&dir) && restore::is_finished(&dir) {
            return Ok(());
        }
        // Under the origin lock, as every restore: a connect or a pull
        // restoring the same folder finishes first.
        let lock = self.origin_lock(domain);
        let _guard = lock.lock().await;
        if self.decide_reflection_restore(domain).await? == RestoreDecision::Due {
            self.run_reflection_restore(domain, provider).await?;
            self.restore_marks.clear(domain);
        }
        Ok(())
    }

    /// After a change that can make this instance the home of `domain`'s
    /// Reflection or switch it on (a pull that changed the MANIFEST, a
    /// policy edit, a fold): decide, and run a due restore at once when
    /// GitHub can be asked. Otherwise the restore pass of the daemon runs
    /// it. Never fails the change: a failure is logged. `holds_origin_lock`
    /// says the caller holds the domain's origin lock already (a pull);
    /// otherwise it is taken here, so two restores of one folder never run
    /// at once.
    pub(crate) async fn reflection_restore_after_change(
        &self,
        domain: &str,
        holds_origin_lock: bool,
    ) {
        let lock = (!holds_origin_lock).then(|| self.origin_lock(domain));
        let _guard = match &lock {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        match self.decide_reflection_restore(domain).await {
            Ok(RestoreDecision::Due) => {}
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(
                    domain = %domain,
                    "reflection restore: whether {domain} needs a restore could not be decided: {e}"
                );
                return;
            }
        }
        self.restore_marks
            .mark(domain, BackupCause::Settled, std::time::Instant::now());
        if !self.restore_can_ask_github() {
            return;
        }
        let Ok(provider) = self.resolve_origin_provider() else {
            return;
        };
        let now = std::time::Instant::now();
        let attempt = self.run_reflection_restore(domain, provider.as_ref()).await;
        self.settle_restore_attempt(domain, &attempt, now);
    }

    /// Whether the MANIFEST of `domain` names this instance as the home of
    /// its Reflection: the cheap half of the home check.
    fn names_this_instance_home(&self, domain: &str) -> bool {
        let ContentSource::File { root } = self.read_source(domain) else {
            return false;
        };
        crystalline_core::reflection_home_at(&root)
            .is_some_and(|home| self.own_public_url().as_deref() == Some(home.as_str()))
    }

    /// Whether GitHub may be asked for a restore now: collaboration is on
    /// and the shared rate-limit pause is not running.
    fn restore_can_ask_github(&self) -> bool {
        self.config.read().unwrap().github_enabled()
            && !self
                .origin_poller
                .rate_limited_until()
                .is_some_and(|until| time::now() < until)
    }

    /// Book one restore attempt of `domain` at `now`: forget its schedule
    /// on success, wait (a minute, doubling, at most an hour) on a failure,
    /// and start the shared pause on a rate limit. Answers whether the
    /// attempt hit the rate limit.
    pub(crate) fn settle_restore_attempt(
        &self,
        domain: &str,
        attempt: &Result<RestoreOutcome>,
        now: std::time::Instant,
    ) -> bool {
        use crystalline_remote::RemoteError;
        match attempt {
            Ok(_) => {
                self.restore_marks.clear(domain);
                self.restore_failures.succeeded(domain);
                false
            }
            Err(EngineError::Remote(RemoteError::RateLimited { reset, .. })) => {
                let until = reset.unwrap_or_else(|| time::now() + time::hours(1));
                tracing::warn!(
                    "reflection restore: GitHub is rate limiting this machine; pausing until {}",
                    until.display_utc()
                );
                self.origin_poller.set_rate_limited_until(Some(until));
                self.restore_marks.failed(domain, now);
                true
            }
            Err(e) => {
                self.restore_marks.failed(domain, now);
                self.restore_failures
                    .failed(domain, &crate::failure_watch::job_error(e), now);
                false
            }
        }
    }

    /// One restore pass: every domain with an origin and a Reflection
    /// switched on whose restore is due here (a marker left by a connect or
    /// a crash, or a home that has not decided yet) and whose wait after a
    /// failure is over is restored. Like the backup tick it does nothing
    /// while GitHub collaboration is off, while the shared rate-limit pause
    /// runs and while no GitHub connection is on file. Answers what each
    /// attempt did.
    pub async fn reflection_restore_tick(
        &self,
        now: std::time::Instant,
    ) -> Vec<(String, std::result::Result<RestoreOutcome, String>)> {
        let mut out = Vec::new();
        if !self.restore_can_ask_github() {
            return out;
        }
        for (domain, entry) in self.registered_domain_entries() {
            if entry.origin.is_none()
                || self.reflection_switch(&domain) == crystalline_core::ReflectionSwitch::Off
            {
                continue;
            }
            // A settled domain costs two stats, and one that names another
            // home a MANIFEST read.
            let Ok(dir) = self.origin_state_dir(&domain) else {
                continue;
            };
            let pending = restore::is_pending(&dir);
            if !pending && restore::is_finished(&dir) {
                continue;
            }
            if !pending && !self.names_this_instance_home(&domain) {
                continue;
            }
            match self.decide_reflection_restore(&domain).await {
                Ok(RestoreDecision::Due) => {
                    if !self.restore_marks.is_marked(&domain) {
                        self.restore_marks.mark(&domain, BackupCause::Settled, now);
                    }
                }
                Ok(_) => {}
                Err(e) => tracing::debug!(
                    domain = %domain,
                    "reflection restore: whether {domain} needs a restore could not be decided: {e}"
                ),
            }
        }
        let due = self.restore_marks.due_domains(now);
        if due.is_empty() {
            return out;
        }
        let provider = match self.resolve_origin_provider() {
            Ok(provider) => provider,
            Err(e) => {
                if self.restore_marks.should_log_waiting(now) {
                    tracing::debug!(
                        "reflection restore: no usable GitHub connection yet, waiting: {e}"
                    );
                }
                return out;
            }
        };
        for domain in due {
            // Under the origin lock, and asked again under it: a connect or
            // a pull may have restored the folder meanwhile.
            let lock = self.origin_lock(&domain);
            let _guard = lock.lock().await;
            let Ok(dir) = self.origin_state_dir(&domain) else {
                continue;
            };
            if !restore::is_pending(&dir) {
                self.restore_marks.clear(&domain);
                continue;
            }
            // The marker stays when the home moved away meanwhile: no
            // restore runs on an instance that is not the home, and the gate
            // only holds on the home.
            if self
                .reflection_state_before_restore(&domain, false)
                .await
                .ok()
                != Some(ReflectionState::On {
                    home: ReflectionHome::Here,
                })
            {
                self.restore_marks.clear(&domain);
                continue;
            }
            // The home, but another instance holds the host lock or a host
            // move is open: wait, as after a failure, without a warning.
            if !matches!(self.restore_runs_here(&domain).await, Ok(true)) {
                self.restore_marks.failed(&domain, now);
                continue;
            }
            let attempt = self
                .run_reflection_restore(&domain, provider.as_ref())
                .await;
            let paused = self.settle_restore_attempt(&domain, &attempt, now);
            out.push((domain, attempt.map_err(|e| e.to_string())));
            if paused {
                break;
            }
        }
        out
    }
}
