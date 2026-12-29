//! The folder side of a takeover: the old Reflection is copied, the backup
//! takes its place, and a stop puts the old one back. The index stays out
//! while files move ([`Takeovers`]).

use super::*;

/// How often a swap a person's save got in the way of is repeated at once.
const SWAP_TRIES: usize = 5;

/// An admin waits to stop the restore of `domain`, until this is dropped.
pub(in crate::engine) struct StopAsked<'a> {
    takeovers: &'a Takeovers,
    domain: String,
}

impl Drop for StopAsked<'_> {
    fn drop(&mut self) {
        let mut stops = self.takeovers.stops.lock().unwrap();
        if let Some(waiting) = stops.get_mut(&self.domain) {
            *waiting -= 1;
            if *waiting == 0 {
                stops.remove(&self.domain);
            }
        }
    }
}

/// Repeat `call` while a save gets in its way.
fn repeated(call: impl Fn() -> std::result::Result<(), RemoteError>) -> Result<()> {
    for _ in 1..SWAP_TRIES {
        match call() {
            Err(RemoteError::Refused(_)) => std::thread::sleep(Duration::from_millis(20)),
            done => return done.map_err(as_refusal),
        }
    }
    call().map_err(as_refusal)
}

/// Run file work off the runtime. It takes the gate along, so work whose
/// caller went away still keeps the next swap and the index out.
async fn on_folder(
    gate: OwnedRwLockWriteGuard<()>,
    work: impl FnOnce() -> Result<()> + Send + 'static,
) -> Result<OwnedRwLockWriteGuard<()>> {
    tokio::task::spawn_blocking(move || work().map(|()| gate))
        .await
        .map_err(|e| EngineError::Internal(format!("the Reflection folder work stopped: {e}")))?
}

impl Engine {
    /// Whether the folder work of a takeover goes on where an ordinary restore
    /// waits: a half replaced folder can look like one that holds engrams on a
    /// new index (its old files are in the copy), and an old folder goes back
    /// whatever home the MANIFEST names by now.
    pub(in crate::engine) async fn takeover_goes_on(&self, domain: &str) -> Result<bool> {
        let dir = self.origin_state_dir(domain)?;
        let Ok(Some(record)) = takeover::read(&dir) else {
            return Ok(false);
        };
        let state = self.reflection_state_before_restore(domain, false).await?;
        let goes_on = match record.step {
            Step::Restoring | Step::Done => {
                matches!(state, ReflectionState::Pending { .. })
                    && self.names_this_instance_home(domain)
            }
            Step::BackupHeld { .. } => !matches!(
                state,
                ReflectionState::Off | ReflectionState::HostedElsewhere { .. }
            ),
            _ => false,
        };
        Ok(goes_on
            && self.confirm_reflection_host(domain).await?.is_none()
            && !self.host_move_unresolved(domain).await)
    }

    /// The takeover's part of [`Engine::run_reflection_restore`], under the
    /// domain's origin lock. `None` when the marker is an ordinary restore's.
    pub(in crate::engine) async fn run_reflection_takeover(
        &self,
        domain: &str,
        provider: &dyn Provider,
    ) -> Result<Option<RestoreOutcome>> {
        let dir = self.origin_state_dir(domain)?;
        // Not an ordinary restore: the folder may be half replaced.
        let Some(record) = takeover::read(&dir).map_err(as_refusal)? else {
            return Ok(None);
        };
        if self.restore_is_a_takeover(&dir) {
            self.takeover_may_work(domain, HomeKey::Reflection).await?;
        }
        match record.step {
            Step::BackupHeld { .. } => {
                self.put_old_reflection_back(domain, &record, false).await?;
                Ok(Some(RestoreOutcome::SkippedNotEmpty))
            }
            // Done with the marker still there: it stopped before the last
            // step, and every step can be repeated.
            Step::Restoring | Step::Done if record.set_aside.is_some() => self
                .replace_reflection(domain, provider, record)
                .await
                .map(Some),
            Step::Restoring => {
                let record = Takeover {
                    set_aside: Some(restore::set_aside_name()),
                    ..record
                };
                takeover::save(&dir, &record)?;
                self.replace_reflection(domain, provider, record)
                    .await
                    .map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Replace the Reflection folder with the backup. Repeated from the start
    /// after a failure or a restart, with the same copy of the old folder.
    async fn replace_reflection(
        &self,
        domain: &str,
        provider: &dyn Provider,
        mut record: Takeover,
    ) -> Result<RestoreOutcome> {
        let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
        require_mounted(domain, &root)?;
        let name = record.set_aside.clone().unwrap_or_default();
        let fetched = answers_logged_quietly(restore::fetch(provider, &spec))
            .await
            .inspect_err(|e| self.drop_github_credential_on_auth(e))
            .map_err(as_refusal)?;
        if fetched.is_empty() {
            return Err(no_backup(domain));
        }
        // The download can take minutes, and nothing has changed yet.
        if self.takeovers.stops.lock().unwrap().contains_key(domain) {
            return Err(EngineError::Refused(format!(
                "the restore of the Reflection of '{domain}' is being stopped"
            )));
        }
        self.takeover_may_work(domain, HomeKey::Reflection).await?;
        record.step = Step::Restoring;
        record.commit = fetched.commit().map(str::to_string);
        takeover::save(&dir, &record)?;

        self.drain_reflection_rooms(domain).await;
        // Only a home of its own holds pages the backup lacks on purpose.
        let keep = if record.old_home.as_deref() == Some(record.new_home.as_str()) {
            self.held_in_reflection(domain, &spec, &root).await?
        } else {
            BTreeSet::new()
        };

        let backup = Arc::new(fetched);
        let swapped = match self.close_swap_gate(domain).await {
            Ok(gate) => {
                self.swap_in_backup(
                    gate,
                    &spec,
                    &root,
                    &dir,
                    &name,
                    backup.clone(),
                    keep.clone(),
                )
                .await
            }
            Err(e) => Err(e),
        };
        // Also after a failure, and after a wait for the gate that gave up:
        // the passes that came meanwhile were sent away.
        let synced = self.sync(Some(domain)).await;
        swapped?;
        synced?;

        // Before the marker goes: a record that still said `Restoring` then
        // would start over.
        record.step = Step::Done;
        record.files = backup.files();
        takeover::save(&dir, &record)?;
        let finished =
            self.finish_reflection_restore(domain, &spec, &root, &dir, (*backup).clone(), &keep);
        if finished.is_err() {
            record.step = Step::Restoring;
            takeover::save(&dir, &record)?;
        }
        let finished = finished?;
        // The gate took the mark away while it was closed.
        self.mark_reflection_dirty(domain, BackupCause::Settled);
        Ok(finished)
    }

    /// Copy the old folder and write the backup in its place, with the index
    /// kept out until the end.
    #[allow(clippy::too_many_arguments)]
    async fn swap_in_backup(
        &self,
        gate: OwnedRwLockWriteGuard<()>,
        spec: &OriginSpec,
        root: &Path,
        dir: &Path,
        name: &str,
        backup: Arc<restore::Fetched>,
        keep: BTreeSet<String>,
    ) -> Result<()> {
        let (at, state, copy) = (root.to_path_buf(), dir.to_path_buf(), name.to_string());
        let gate = on_folder(gate, move || {
            restore::set_aside(&at, &state, &copy).map_err(as_refusal)
        })
        .await?;
        self.take_swap_hold().await;
        let (at, state, copy) = (root.to_path_buf(), dir.to_path_buf(), name.to_string());
        let to = spec.clone();
        on_folder(gate, move || {
            repeated(|| restore::replace(&to, &at, &state, &copy, &backup, &keep))
        })
        .await?;
        Ok(())
    }

    /// Save and close the rooms. Their last save is the one write the closed
    /// gate lets through, so what somebody typed is in a copy.
    async fn drain_reflection_rooms(&self, domain: &str) {
        let _draining = self.takeovers.drain(domain);
        self.end_reflection_rooms(domain, "internal").await;
    }

    /// Say that an admin waits to stop the restore of `domain`, so a download
    /// that runs is not followed by a change of the folder.
    pub(in crate::engine) fn ask_takeover_to_stop(&self, domain: &str) -> StopAsked<'_> {
        let mut stops = self.takeovers.stops.lock().unwrap();
        *stops.entry(domain.to_string()).or_default() += 1;
        StopAsked {
            takeovers: &self.takeovers,
            domain: domain.to_string(),
        }
    }

    /// Whether the restore the marker in `dir` stands for is a takeover's. A
    /// record that cannot be read counts as one.
    pub(in crate::engine) fn restore_is_a_takeover(&self, dir: &Path) -> bool {
        match takeover::read(dir) {
            Ok(Some(r)) => matches!(
                r.step,
                Step::Restoring | Step::Done | Step::BackupHeld { .. }
            ),
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// When the takeover whose restore of `domain` runs now was started.
    pub(in crate::engine) fn running_takeover_restore(&self, domain: &str) -> Option<String> {
        let dir = self.origin_state_dir(domain).ok()?;
        let record = takeover::read(&dir).ok().flatten()?;
        (record.step == Step::Restoring).then_some(record.started_at)
    }

    /// A stop waited for the replace that ran, which is done by now: close the
    /// gate again, so the old folder goes back. `running` names the takeover
    /// the admin saw; a later one is not theirs to stop.
    pub(in crate::engine) fn reopen_finished_takeover(
        &self,
        domain: &str,
        running: Option<String>,
    ) -> Result<bool> {
        let dir = self.origin_state_dir(domain)?;
        let finished = takeover::read(&dir).ok().flatten().is_some_and(|r| {
            r.step == Step::Done && r.set_aside.is_some() && Some(r.started_at) == running
        });
        if finished {
            restore::begin(&dir)?;
        }
        Ok(finished)
    }

    /// The way back out of a takeover's restore, under the domain's origin
    /// lock: the old folder again, and no backup until an admin decides what
    /// happens to the branch. The choice is recorded first, so a restart goes
    /// on with it.
    pub(in crate::engine) async fn stop_reflection_takeover(&self, domain: &str) -> Result<bool> {
        let dir = self.origin_state_dir(domain)?;
        let Some(mut record) = takeover::read(&dir).map_err(as_refusal)? else {
            return Ok(false);
        };
        // Whatever is noted by now was edited in the folder that goes away.
        let replaced = record.step == Step::Done;
        match record.step {
            Step::Restoring | Step::Done => {
                record.step = Step::BackupHeld {
                    head: record.commit.take().unwrap_or_default(),
                };
                record.files = 0;
                takeover::save(&dir, &record)?;
            }
            Step::BackupHeld { .. } => {}
            _ => return Ok(false),
        }
        self.put_old_reflection_back(domain, &record, replaced)
            .await?;
        Ok(true)
    }

    /// Give the domain its set-aside folder again and open the gate. With
    /// `drop_editors` the names noted for the next backup go too: they are
    /// those of the folder this one replaces.
    async fn put_old_reflection_back(
        &self,
        domain: &str,
        record: &Takeover,
        drop_editors: bool,
    ) -> Result<()> {
        let (_, root, dir) = self.origin_spec_for_domain(domain)?;
        if let Some(name) = record.set_aside.clone() {
            require_mounted(domain, &root)?;
            self.drain_reflection_rooms(domain).await;
            let state = dir.clone();
            let back = match self.close_swap_gate(domain).await {
                Ok(gate) => on_folder(gate, move || {
                    repeated(|| restore::put_back(&root, &state, &name))
                })
                .await
                .map(drop),
                Err(e) => Err(e),
            };
            let synced = self.sync(Some(domain)).await;
            back?;
            synced?;
        }
        // While the gate is closed, so no edit of the old folder is in them.
        if drop_editors {
            let noted = self.backup_editors(domain);
            self.drop_backup_editors(domain, &noted);
        }
        restore::finish_skipped(&dir)?;
        self.mark_reflection_dirty(domain, BackupCause::Settled);
        tracing::info!(
            domain = %domain,
            "reflection takeover: the restore of {domain} was stopped, and the old folder is back; its backup waits for an admin's choice"
        );
        Ok(())
    }

    /// Keep every index pass of `domain` out, after the one that runs.
    async fn close_swap_gate(&self, domain: &str) -> Result<OwnedRwLockWriteGuard<()>> {
        tokio::time::timeout(self.takeovers.swap_wait(), self.takeovers.swap_gate(domain).write_owned())
            .await
            .map_err(|_| {
                EngineError::Refused(format!(
                    "the index of '{domain}' is being updated, so its Reflection was not replaced yet; this server tries again by itself"
                ))
            })
    }

    /// The files of `domain`'s Reflection the source rules keep off the
    /// backup branch, by their paths below the folder.
    pub(super) async fn held_in_reflection(
        &self,
        domain: &str,
        spec: &OriginSpec,
        root: &Path,
    ) -> Result<BTreeSet<String>> {
        let files = crystalline_remote::reflections_backup::collect_backup(spec, root)?;
        Ok(self.held_from_backup(domain, spec, &files).await?.1)
    }

    /// `domain`, whose folder is `root`, was unregistered: its records, the
    /// one of a takeover and the one of a move of the evolve home, go with the
    /// names noted for its next backup, and the copies of its old folders stay
    /// on disk. After a restore that runs, which still writes the record. A
    /// folder that may be half replaced gets its old files back first, because
    /// nobody will be told about it.
    pub(in crate::engine) async fn drop_reflection_takeover(
        &self,
        domain: &str,
        root: Option<PathBuf>,
    ) {
        let lock = self.origin_lock(domain);
        let _guard = lock.lock().await;
        for key in HomeKey::ALL {
            self.takeovers.forget(domain, key);
        }
        self.note_move_error(domain, HomeKey::Evolve, None);
        self.move_failures.forget(domain);
        let Ok(dir) = self.origin_state_dir(domain) else {
            return;
        };
        if restore::is_pending(&dir)
            && let Some(root) = root
            && let Ok(Some(record)) = takeover::read(&dir)
            && let Some(name) = record
                .set_aside
                .filter(|_| self.restore_is_a_takeover(&dir))
        {
            let copy = restore::set_aside_path(&dir, &name);
            let back = async {
                require_mounted(domain, &root)?;
                let gate = self.close_swap_gate(domain).await?;
                let state = dir.clone();
                on_folder(gate, move || {
                    repeated(|| restore::put_back(&root, &state, &name))
                })
                .await?;
                restore::take_back(&dir).map_err(as_refusal)
            };
            if let Err(e) = back.await {
                tracing::warn!(
                    domain = %domain,
                    "the Reflection folder of the removed domain {domain} may be half replaced, and the old one could not be put back: {e}; its copy is in {}",
                    copy.display()
                );
            }
        }
        self.remove_backup_editors(&dir);
        for key in HomeKey::ALL {
            if let Err(e) = takeover::remove_move(&dir, key) {
                let of = match key {
                    HomeKey::Reflection => "Reflection takeover",
                    HomeKey::Evolve => "move of the evolve home",
                };
                tracing::warn!(
                    domain = %domain,
                    "the record of the {of} of the removed domain {domain} could not be removed: {e}"
                );
            }
        }
    }

    /// Hold the next takeover between the copy of the old folder and the
    /// first change, until the answered hold is released.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_reflection_swap(&self) -> Arc<crate::rename::RenameHold> {
        let hold = Arc::new(crate::rename::RenameHold::default());
        *self.takeovers.hold.lock().unwrap() = Some(hold.clone());
        hold
    }

    /// Hold an index pass of `domain` open until the answer is dropped, and let
    /// a swap wait for it no longer than `wait`.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_index_pass(&self, domain: &str, wait: Duration) -> impl Drop + use<> {
        *self.takeovers.swap_wait.lock().unwrap() = Some(wait);
        self.takeovers
            .try_enter_pass(domain)
            .expect("no swap runs yet")
    }

    async fn take_swap_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let hold = self.takeovers.hold.lock().unwrap().take();
            if let Some(hold) = hold {
                hold.hold().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page saved between two steps is no failure of the takeover.
    #[test]
    fn a_swap_a_save_got_in_the_way_of_is_repeated_a_few_times() {
        let calls = std::cell::Cell::new(0);
        let refused_until = |last: usize| {
            calls.set(0);
            repeated(|| {
                calls.set(calls.get() + 1);
                if calls.get() < last {
                    Err(RemoteError::Refused("a page was saved".into()))
                } else {
                    Ok(())
                }
            })
        };
        assert!(refused_until(SWAP_TRIES).is_ok());
        let refused = refused_until(usize::MAX).unwrap_err();
        assert_eq!(calls.get(), SWAP_TRIES);
        assert!(matches!(refused, EngineError::Refused(_)), "{refused}");
    }
}
