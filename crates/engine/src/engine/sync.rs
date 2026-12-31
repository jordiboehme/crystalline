use super::*;
use crystalline_core::metrics::{self, Backlog};
use crystalline_index::{ChunkTable, EmbedErrorKind, Reparse, ReparseStore, SnapshotChoice};
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

/// One domain's place among the reparses running, given back when dropped.
struct ReparseRunning<'a> {
    running: &'a Mutex<HashSet<String>>,
    name: String,
}

impl<'a> ReparseRunning<'a> {
    /// `None` while another sync reparses `name`.
    fn enter(running: &'a Mutex<HashSet<String>>, name: &str) -> Option<Self> {
        running
            .lock()
            .unwrap()
            .insert(name.to_string())
            .then(|| Self {
                running,
                name: name.to_string(),
            })
    }
}

impl Drop for ReparseRunning<'_> {
    fn drop(&mut self) {
        self.running.lock().unwrap().remove(&self.name);
    }
}

/// How the reparse of one domain ended.
pub(super) enum ReparseEnd {
    /// It ran, was not needed or waits ([`REPARSE_WAIT`]).
    Done,
    /// Another sync compares the domain right now, so this one left it alone.
    Beside,
    /// It stopped, and why.
    Failed(String),
}

/// How long the syncs nobody asked for leave a domain alone whose reparse left
/// engrams out: each comparison reads the whole domain again.
const REPARSE_WAIT: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// How many of the engrams left out a wait remembers. After a host move they
/// can be most of a domain.
const REPARSE_WAIT_PATHS: usize = 100;

/// A domain whose last reparse left engrams out.
pub(super) struct ReparseWait {
    domain: DomainId,
    pub(super) until: std::time::Instant,
    left_out: Vec<String>,
}

/// What the walks of one sync did, and what the reparse after them needs.
#[derive(Default)]
struct WalkedDomains {
    /// Each file domain this run applied, by name and folder.
    domains: Vec<(String, PathBuf)>,
    /// The same domains in the same order, with the report their apply
    /// produced, for the reparse and the final cross-domain resolution. A
    /// domain that was skipped (hosted elsewhere) or failed to scan wrote
    /// nothing and is not in the list at all.
    applied: Vec<(DomainId, SyncReport)>,
    skipped: Vec<Value>,
    failed: Vec<Value>,
    /// Whether a reparse rewrote a row.
    reparsed: bool,
    /// Whether somebody asked for this sync, so no domain waits.
    asked: bool,
}

impl Engine {
    // --- sync / reindex (ctl + CLI) ------------------------------------------

    /// Put every draft the overlay journal mirrors for one domain back into the
    /// index, answering with how many rows were written.
    ///
    /// An overlay entry is primary data that no file on disk describes, so an
    /// index that lost its rows - a `reindex --wipe`, a database restored from
    /// an older copy, a fresh index file - cannot rebuild them by walking the
    /// domain. The journal under the state directory is the copy that can, and
    /// this is where it is read back. It runs in the sync domain pass, so the
    /// first sync after a rebuild is what heals the drafts; on every other sync
    /// it finds every row already there and writes nothing.
    ///
    /// **Store rows win.** An actor already holding a row at a path keeps it,
    /// so a restore only ever fills a gap and a live draft is never overwritten
    /// by an older mirror of itself.
    ///
    /// **Refused for a domain nobody registers**, which is the half that keeps
    /// the two removal paths honest: both of them sweep the journal, but a
    /// mirror that outlived its sweep (an interrupted removal, a folder no
    /// process could delete) must not be able to resurrect drafts for a domain
    /// that no longer exists. Resolved through
    /// [`Engine::registered_domain_names`], the same set collection keys on.
    pub async fn restore_overlays(&self, domain: &str) -> Result<u64> {
        if !self.registered_domain_names().contains(domain) {
            return Err(self.unknown_domain_error(domain, self.known_domain_names()));
        }
        let state_dir = self.journal_state_dir()?;
        // **A domain that reviews nothing takes nothing back.** The mirror can
        // outlive the mode - a fold that failed halfway, a config key edited
        // out, an environment variable unset - and this pass runs on every sync
        // of every domain, so without this the leftover rows would be written
        // back into the index for ever rather than merely left behind once. The
        // bytes stay on disk: they are somebody's work, and putting the domain
        // back into review mode is what brings them back. Resolved after the
        // state directory, so an engine that can reach no journal still learns
        // that first.
        if !self.reviews_changes(domain) {
            return Ok(0);
        }
        // A domain with nothing mirrored never reaches the store: the sync pass
        // calls this for every domain on every pass, and resolving a domain id
        // is a write.
        let counts = crate::overlay_journal::journal_counts(&state_dir, domain);
        if counts.total == 0 && !counts.unreadable {
            return Ok(0);
        }
        let entry = self.domain_entry(domain)?;
        let kind = if entry.is_virtual() {
            DomainKind::Virtual
        } else {
            DomainKind::File
        };
        let path = entry.file_path();
        let path_str = path.as_ref().map(|p| p.to_string_lossy());
        let store = self.store.lock().await;
        let id = store
            .upsert_domain(domain, path_str.as_deref(), kind)
            .await?;
        let restored = crate::overlay_journal::restore_into(
            &*store,
            &state_dir,
            domain,
            id,
            &self.chunk_params,
        )
        .await?;
        Ok(restored)
    }

    /// [`Engine::restore_overlays`] as the sync pass runs it: best effort, and
    /// never a reason to fail the sync it rides on. A draft that could not be
    /// restored is a draft the next sync tries again for; a sync that refused
    /// because of one would leave the base rows unindexed too.
    async fn restore_overlays_quietly(&self, domain: &str) {
        match self.restore_overlays(domain).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(
                domain = domain,
                restored = n,
                "restored {n} mirrored draft(s) into '{domain}' from the overlay journal"
            ),
            Err(e) => tracing::warn!(
                domain = domain,
                error = format!("{e:#}"),
                "the overlay journal for '{domain}' could not be restored; the drafts it \
                 mirrors stay out of the index until the next sync"
            ),
        }
    }

    /// Sync one or all registered domains, returning per-domain reports. The
    /// sync that runs on its own (the watcher's, the one inside an update or a
    /// share): a domain whose last reparse left engrams out is not compared
    /// again for a while, where the ones below compare it at once.
    pub async fn sync(&self, only: Option<&str>) -> Result<Value> {
        boxed(|| self.sync_as(only, false, false, false)).await
    }

    /// Sync like [`Engine::sync`], but with an explicit host-takeover flag for the
    /// `sync --take-over` and `serve --take-over` migration paths. In
    /// collaboration mode (a non-empty instance id) each file domain is claimed
    /// before syncing: an acquired domain syncs, a domain held by another live
    /// instance is skipped on a full sync (`only` is `None`) and refused on a
    /// named one and `take_over` forces the claim. Outside collaboration mode
    /// (standalone, single-instance) nothing is claimed and every target syncs.
    pub async fn sync_take_over(&self, only: Option<&str>, take_over: bool) -> Result<Value> {
        self.sync_with(only, take_over, false).await
    }

    /// [`Engine::sync_take_over`], and with `accept_disk` the walk of the
    /// one named domain ends an unresolved host move (Task 50): it deletes
    /// the rows of files this disk does not have, as an ordinary walk does,
    /// instead of keeping and reporting them (`crystalline sync --domain
    /// <name> --accept-disk`). Refused without a named domain, so dropping
    /// rows is always asked of one domain at a time.
    pub async fn sync_with(
        &self,
        only: Option<&str>,
        take_over: bool,
        accept_disk: bool,
    ) -> Result<Value> {
        if accept_disk && only.is_none() {
            return Err(EngineError::Invalid(
                crystalline_index::ACCEPT_DISK_NEEDS_DOMAIN.to_string(),
            ));
        }
        self.sync_as(only, take_over, accept_disk, true).await
    }

    /// The body of the syncs above; `asked` when a person asked for it.
    async fn sync_as(
        &self,
        only: Option<&str>,
        take_over: bool,
        accept_disk: bool,
        asked: bool,
    ) -> Result<Value> {
        let walked = self.sync_walk(only, take_over, accept_disk, asked).await;
        // A one-shot command gives back the locks it took, success or not.
        self.release_taken_hosts().await;
        self.announce_skills_after(walked.as_ref().map_or(true, |(_, changed)| *changed))
            .await;
        walked.map(|(value, _)| value)
    }

    /// A walk may have moved the skills a subscriber is served (a skill
    /// folder or a MANIFEST changed). Recomputed only when it could have: the
    /// walk `changed` a row or failed, or a skill folder on disk is not what
    /// it was at the last sync. A periodic sync that found nothing re-reads
    /// no skill.
    async fn announce_skills_after(&self, changed: bool) {
        if self.list_subscribers().has_scoped() {
            let stamp = self.skill_folder_stamp().await;
            let folders_moved = self.list_subscribers().folder_stamp_moved(stamp);
            if changed || folders_moved {
                self.announce_skills_changed().await;
            }
        }
    }

    /// The walks and reparses of [`Engine::sync_as`], and whether they changed
    /// a row.
    async fn sync_walk(
        &self,
        only: Option<&str>,
        take_over: bool,
        accept_disk: bool,
        asked: bool,
    ) -> Result<(Value, bool)> {
        let _activity = ActivityState::begin(&self.activity, "sync", only);
        let mut run = WalkedDomains {
            asked,
            ..WalkedDomains::default()
        };
        let walked = self
            .walk_domains(only, take_over, accept_disk, &mut run)
            .await;
        let walked = match walked {
            Err(e) if only.is_some() => return Err(e),
            walked => walked,
        };
        // Every walk is in and everybody can work with it; now the rows an
        // older parser derived. After a walk that ended in an error too: a
        // domain that fails every time must not keep the others behind.
        let reparsed = self.reparse_walked(only, &mut run).await;
        let bound = self.bind_across_domains(&mut run.applied).await;
        walked.and(reparsed).and(bound)?;
        let reports: Vec<SyncReport> = run.applied.into_iter().map(|(_, report)| report).collect();
        let changed =
            !run.failed.is_empty() || run.reparsed || reports.iter().any(changed_anything);
        Ok((
            json!({
                "reports": serde_json::to_value(&reports).unwrap_or(Value::Null),
                "skipped": run.skipped,
                "failed": run.failed,
            }),
            changed,
        ))
    }

    /// The first sync of a daemon or an embedded server, with what follows
    /// it. Returns once every domain is walked and applied, the references
    /// between them are bound and the names are settled, so the caller goes
    /// on with the embedding provider. What takes long on a large domain runs
    /// beside that in tasks of its own: the reparse after a parser change
    /// (`reparse_after_walks`), whose end the answer waits for, and
    /// the memo of the index files, so neither an embed pass nor a first
    /// write waits for them.
    ///
    /// The names are settled before the reparse starts, because a rename
    /// waits for a reparse of its domain.
    pub async fn first_sync(self: &Arc<Self>, take_over: bool) -> tokio::task::JoinHandle<()> {
        let mut run = WalkedDomains::default();
        {
            let _activity = ActivityState::begin(&self.activity, "sync", None);
            let walked = self.walk_domains(None, take_over, false, &mut run).await;
            let bound = self.bind_across_domains(&mut run.applied).await;
            let walked = walked.and(bound);
            self.release_taken_hosts().await;
            let changed = walked.is_err()
                || !run.failed.is_empty()
                || run
                    .applied
                    .iter()
                    .any(|(_, report)| changed_anything(report));
            self.announce_skills_after(changed).await;
            // The domains walked before the error are in, and reparsed below.
            if let Err(err) = walked {
                tracing::warn!("initial sync failed: {err}");
            }
        }
        // The one-time catch-up for a configuration from before 0.20.0, any
        // `domain_name` a MANIFEST gained while nothing ran, and one resolve
        // pass over every domain for what an index upgrade left pending.
        self.settle_after_initial_sync().await;
        let engine = self.clone();
        tokio::spawn(async move { engine.warm_index_files().await });
        let engine = self.clone();
        tokio::spawn(async move { engine.reparse_after_walks(run).await })
    }

    /// The reparse a [`Engine::first_sync`] left for after its walks: the file
    /// domains it applied, then the virtual ones. When a row changed, what
    /// ran after the walks runs again: the references between the domains,
    /// the names, and what is pending in virtual domains and drafts.
    async fn reparse_after_walks(&self, mut run: WalkedDomains) {
        let _activity = ActivityState::begin(&self.activity, "sync", None);
        if let Err(err) = self.reparse_walked(None, &mut run).await {
            tracing::warn!("the reparse after the initial sync stopped: {err}");
        }
        if run.reparsed {
            if let Err(err) = self.bind_across_domains(&mut run.applied).await {
                tracing::warn!("the reparse after the initial sync: {err}");
            }
            self.resolve_pending_after_startup().await;
            self.announce_skills_after(true).await;
        }
        // An embed pass that ran beside this stores nothing for a chunk that
        // was replaced meanwhile, so the worker is asked for what is left. Not
        // only when an engram changed: a Reflection page has chunks too.
        let engrams = self.embedding_backlog().await.unwrap_or(0);
        let pages = self.reflection_embedding_backlog().await.unwrap_or(0);
        if engrams + pages > 0 {
            self.nudge_embed();
        }
    }

    /// Walk and apply the file domains in scope, one after another. After an
    /// error `run` holds the ones applied before it.
    async fn walk_domains(
        &self,
        only: Option<&str>,
        take_over: bool,
        accept_disk: bool,
        run: &mut WalkedDomains,
    ) -> Result<()> {
        let targets = self.sync_targets(only)?;
        let collab = !self.instance_id.is_empty();
        let anonymous = self.walks_no_file_domain().await;
        // Two short store-lock windows per domain with the scan in between, so the
        // walk-and-hash pass of a large domain no longer blocks every concurrent
        // read behind the mutex. The first window claims the host, resolves the
        // domain id and snapshots its stamps; the second applies transactionally
        // with the TOCTOU guards. The claim stays live across the lock-free scan:
        // the heartbeat timer renews it on its own task (30 s cadence, 90 s stale
        // threshold), and unlike the old single-lock sync that scan no longer holds
        // the store lock the timer needs, so a long scan cannot starve the
        // heartbeat into staleness. The apply window is bounded db work, so no
        // extra renew before it is needed.
        for (name, root) in &targets {
            // A domain a rename has paused is skipped: its index row may
            // already carry the new name, and a pass under the old one would
            // register a second row. The sync that ends the rename covers it.
            // Held for the whole pass, so a rename waits for a pass already
            // running.
            let Some(_pass) = self.try_enter_sync(name) else {
                run.skipped
                    .push(json!({ "domain": name, "renaming": true }));
                continue;
            };
            // Nor while its Reflection folder is replaced: a page that is
            // missing for a moment would lose its row. The swap syncs after.
            let Some(_quiet) = self.takeovers.try_enter_pass(name) else {
                run.skipped
                    .push(json!({ "domain": name, "restoring": true }));
                continue;
            };
            if let Some(reason) = &anonymous {
                if only.is_some() {
                    return Err(EngineError::Conflict(reason.clone()));
                }
                run.skipped
                    .push(json!({ "domain": name, "reason": reason }));
                continue;
            }
            let (domain, snapshot) = {
                let store = self.store.lock().await;
                if collab {
                    match self.claim_file_host(&*store, name, root, take_over).await? {
                        HostClaim::Acquired { .. } => {}
                        HostClaim::HeldByOther(host) => {
                            let reason = host_refusal(name, &host);
                            if only.is_some() {
                                return Err(EngineError::Conflict(reason));
                            }
                            // Every sync tick passes over every domain another
                            // instance hosts: DEBUG, or one line per domain
                            // per tick fills the log.
                            tracing::debug!("sync skipped: {reason}");
                            run.skipped.push(json!({
                                "domain": name,
                                "hosted_by": host.instance_id,
                                "heartbeat_at": host.heartbeat_at,
                                "reason": reason,
                            }));
                            continue;
                        }
                    }
                }
                let domain = store
                    .upsert_domain(name, Some(&root.to_string_lossy()), DomainKind::File)
                    .await?;
                let snapshot = store.file_stamps(domain).await?;
                (domain, snapshot)
            };
            let scan = match scan_domain(name, root, snapshot, &self.chunk_params, false).await {
                Ok(mut scan) => {
                    if accept_disk {
                        scan.accept_disk();
                    }
                    if collab {
                        scan.walked_by(&self.instance_id);
                    }
                    scan
                }
                Err(e) if only.is_none() => {
                    // One denied domain must not block the rest of the
                    // sweep; its error is carried in the result and the
                    // daemon log, and the next sync retries it.
                    tracing::warn!("sync of '{name}' skipped: {e}");
                    run.failed
                        .push(json!({ "domain": name, "error": e.to_string() }));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            self.take_apply_hold().await;
            let outcome = {
                let store = self.store.lock().await;
                apply_scan(&*store, domain, scan).await
            };
            let report = match outcome {
                Ok(report) => report,
                // Another instance took the domain over while this walk ran:
                // nothing was written. A full sweep reports it and goes on, a
                // named sync is refused.
                Err(e @ (IndexError::NotHost(_) | IndexError::HostMoveChanged(_))) => {
                    // Only a lock another instance holds now ends hosting
                    // here; a move another walk of this instance wrote first
                    // leaves this instance the host.
                    if matches!(e, IndexError::NotHost(_)) {
                        self.lost_host(name);
                    }
                    let why = e.to_string();
                    if only.is_some() {
                        return Err(EngineError::Conflict(why));
                    }
                    tracing::warn!("{why}");
                    run.failed.push(json!({ "domain": name, "error": why }));
                    continue;
                }
                Err(e) => {
                    return Err(EngineError::Internal(format!(
                        "sync of '{name}' failed: {e}"
                    )));
                }
            };
            // A walk of every file: a file it no longer reports is
            // readable again.
            report.log_failed(
                &self.unreadable_engrams,
                true,
                root,
                std::time::Instant::now(),
            );
            self.bump_after_apply(name, &report);
            self.after_host_move_resolved(name, &report);
            // Files changed under us, so the generated index files follow.
            if changed_anything(&report) {
                self.refresh_index_files(name, touched_by(&report)).await;
            }
            // The files are in; the drafts no file describes come back from the
            // journal. A no-op on every sync but the first one after a rebuild.
            self.restore_overlays_quietly(name).await;
            let threads_heard = self.announce_report(name, &report, None);
            if report.reflections_changed > 0 || threads_heard {
                // A plain editor changed the Reflection: an edit, settled
                // after a minute without another one.
                self.mark_reflection_dirty(name, crate::reflection_backup::BackupCause::Edit);
            }
            run.applied.push((domain, report));
            run.domains.push((name.clone(), root.clone()));
        }
        // A full run has claimed every file domain this instance can host,
        // which the off switch of the contradiction check waits for.
        if only.is_none() {
            self.file_hosting_claimed();
        }
        Ok(())
    }

    /// Reparse the domains a walk applied, and the virtual domains in scope,
    /// where an older parser derived the rows, in steps that leave room
    /// between them. After the walks, so a small domain never waits for the
    /// comparison of a large one. A reparse that fails keeps what it wrote
    /// and is tried again by the next sync, so it is reported beside the
    /// walk's report and never holds up the others.
    async fn reparse_walked(&self, only: Option<&str>, run: &mut WalkedDomains) -> Result<()> {
        for ((name, root), (domain, report)) in run.domains.iter().zip(&mut run.applied) {
            // One whose Reflection folder is replaced now is left to the sync
            // that follows the swap.
            let Some(_quiet) = self.takeovers.try_enter_pass(name) else {
                continue;
            };
            let Some((reparsed, end)) = self
                .reparse_one_walked(name, *domain, root, run.asked)
                .await
            else {
                continue;
            };
            run.reparsed |= changed_anything(&reparsed);
            report.add_reparse(reparsed);
            if let ReparseEnd::Failed(why) = end {
                run.failed.push(json!({ "domain": name, "error": why }));
            }
        }
        // The virtual domains have no files to walk; theirs is the content
        // the database stores.
        self.reparse_virtual_domains(only, run).await
    }

    /// Reparse one file domain after its walk, for a sync and for a reindex:
    /// what the reparse did and how it ended ([`Engine::reparse_domain`]). `None` when the domain is not free any
    /// more. The caller holds the takeover pass of the domain.
    pub(super) async fn reparse_one_walked(
        &self,
        name: &str,
        domain: DomainId,
        root: &Path,
        asked: bool,
    ) -> Option<(SyncReport, ReparseEnd)> {
        // The domain was free between its walk and now: one that is being
        // renamed, or that is another one or lies elsewhere by now, is left to
        // the sync that follows such a change.
        let _pass = self.try_enter_sync(name)?;
        match self.is_still(name, domain, root).await {
            Ok(true) => {}
            Ok(false) => return None,
            Err(e) => {
                tracing::warn!(domain = name, error = %e, "reparse of '{name}' skipped: {e}");
                return Some((SyncReport::default(), ReparseEnd::Failed(e.to_string())));
            }
        }
        Some(self.reparse_domain(name, domain, Some(root), asked).await)
    }

    /// Bind what one domain's own pass could not: the references that point
    /// into a domain of the same run that came later, and the names.
    async fn bind_across_domains(&self, applied: &mut [(DomainId, SyncReport)]) -> Result<()> {
        // A single-domain run is a no-op inside the pass.
        {
            let store = self.store.lock().await;
            resolve_forward_refs(&*store, applied).await.map_err(|e| {
                EngineError::Internal(format!("resolving forward references failed: {e}"))
            })?;
        }
        // A reference bound late changes no engram's text but does change
        // what the reading page, the backlinks and the graph show, and the
        // pass names no engram, so the domain is announced whole.
        for (_, report) in applied.iter() {
            if report.relations_resolved_late + report.links_resolved_late > 0 {
                self.announce_domain(&report.domain, None, None);
            }
        }
        // A synced MANIFEST may declare a new name, and a domain synced for
        // the first time has just been given the row its spellings hang on.
        self.refresh_names().await;
        Ok(())
    }

    /// Sync only the given relative paths of one file domain: the targeted path
    /// the daemon's watcher takes for a small debounced batch instead of a full
    /// rescan, so a one-file edit in a large domain costs one stat and one hash,
    /// not a walk of every entry.
    ///
    /// The two-lock-window shape mirrors [`Engine::sync_take_over`]'s per-domain
    /// body - claim the host, snapshot the stamps and release the lock, run the
    /// lock-free path scan, then re-lock to apply through the same [`apply_scan`]
    /// with its TOCTOU guards - so a targeted pass never holds the store mutex
    /// across the scan either. The watcher, the archive import and a discard of
    /// local changes call this; it is intentionally not exposed over MCP or the
    /// control socket, where a full sync is always wanted. A domain hosted by
    /// another live instance in collaboration mode is skipped silently, exactly
    /// as the watcher's full-sync path skips it today, so a non-host never
    /// writes the host's rows. A missed or mis-targeted event is caught by the
    /// full fallback, the startup sync or a manual sync, so the targeted pass
    /// only has to be convergent, never perfect.
    pub async fn sync_paths(&self, name: &str, paths: Vec<String>) -> Result<SyncReport> {
        self.sync_paths_as(name, paths, None).await
    }

    /// [`Engine::sync_paths`] with the label to announce the changes under:
    /// `None` for the watcher (a change found on disk has no author the
    /// index can name), the acting account for a discard run on somebody's
    /// behalf.
    pub async fn sync_paths_as(
        &self,
        name: &str,
        paths: Vec<String>,
        actor: Option<&str>,
    ) -> Result<SyncReport> {
        // Only the MANIFEST (the switch) and a file under `reflections/` (an
        // engram there holds the switch pending) can move the Reflection's
        // mode.
        let may_move_mode = paths.iter().any(|p| may_move_reflection_mode(p));
        let may_move_skills = self.may_move_skills(name, &paths).await;
        // Asked again after the walk only when the first answer was no: a
        // hand edit can make an engram a skill, and only the walk's row says so.
        let asked_after = (!may_move_skills).then(|| paths.clone());
        let walked = self.sync_paths_walk(name, paths, actor).await;
        // A pass that changed the Reflection's mode (a MANIFEST edited by
        // hand, the last engram under `reflections/` given a page marker, a
        // pull) reclassified only the paths it was handed: the domain is
        // walked whole once, after the pass gave its sync slot back.
        if may_move_mode && let Ok((_, true)) = &walked {
            self.heal_reflection_rows(name).await;
        }
        // A one-shot command gives back the lock it took, success or not.
        self.release_taken_hosts().await;
        let moved = match asked_after {
            None => true,
            Some(paths) => self.names_a_skill_engram(name, &paths).await,
        };
        if moved {
            self.announce_skills_changed().await;
        }
        walked.map(|(report, _)| report)
    }

    /// Whether a targeted pass over `paths` of domain `name` may move the
    /// skills a subscriber is served: one of them is the MANIFEST, lies
    /// under one of the domain's `skills` source roots inside the domain
    /// folder, lies under `assets/skills/` (a skill engram's files), or is an
    /// engram whose index row says `type: skill`. An ordinary engram write
    /// then does not re-read every skill's bytes. A root outside the domain
    /// folder (`../tools/skills`, an origin's artifact mirror) is not watched
    /// and is announced at the domain's next full sync. `false` while nobody
    /// listens.
    async fn may_move_skills(&self, name: &str, paths: &[String]) -> bool {
        if !self.list_subscribers().has_scoped() {
            return false;
        }
        if paths
            .iter()
            .any(|p| p == "MANIFEST.md" || crystalline_core::skill_engram::is_skill_path(p))
        {
            return true;
        }
        if self.names_a_skill_engram(name, paths).await {
            return true;
        }
        let Ok(entry) = self.domain_entry(name) else {
            return false;
        };
        let Some(root) = entry.file_path() else {
            return false;
        };
        let skill_roots: Vec<PathBuf> =
            crystalline_core::provision::resolve_source_roots(name, &entry)
                .into_iter()
                .filter(|(kind, _)| *kind == crystalline_core::manifest::ArtifactType::Skills)
                .filter_map(|(_, dir)| dir.strip_prefix(&root).ok().map(Path::to_path_buf))
                .collect();
        paths
            .iter()
            .any(|p| skill_roots.iter().any(|dir| Path::new(p).starts_with(dir)))
    }

    /// Whether one of the `.md` paths among `paths` of domain `name` is an
    /// engram whose index row says `type: skill`, matched by exact path.
    /// `false` while nobody listens, and when the index cannot be read (the
    /// next full sync announces).
    async fn names_a_skill_engram(&self, name: &str, paths: &[String]) -> bool {
        if !self.list_subscribers().has_scoped() {
            return false;
        }
        let store = self.reader();
        for path in paths.iter().filter(|p| p.ends_with(".md")) {
            let rows = store
                .list_engrams(
                    name,
                    Some(path),
                    Some(crystalline_core::skill_engram::SKILL_TYPE),
                )
                .await
                .unwrap_or_default();
            if rows.iter().any(|row| &row.path == path) {
                return true;
            }
        }
        false
    }

    /// Walk file domain `name` whole when its index rows disagree with the
    /// Reflection mode in effect (see [`Engine::reflection_rows_out_of_step`]),
    /// so the Reflection and the engram index are complete without anyone
    /// touching a file. Runs once and never asks again: a walk that keeps
    /// rows on purpose (an unreadable folder) must not turn every later call
    /// into another walk. A failure is logged, never returned: the write or
    /// the pass that called this has landed, and the next sync tries again.
    ///
    /// The caller holds no store lock and no sync slot of the domain.
    pub(super) async fn heal_reflection_rows(&self, name: &str) {
        match self.reflection_rows_out_of_step(name).await {
            Ok(false) => {}
            Ok(true) => {
                tracing::info!(
                    "the Reflection of '{name}' changed its mode; walking the domain whole"
                );
                match self.sync(Some(name)).await {
                    Ok(_) => {}
                    // Another instance hosts the domain (or this engine walks
                    // none on a shared database): the host's own pass mends
                    // its rows, so this is no fault here.
                    Err(EngineError::Conflict(why)) => {
                        tracing::info!("the walk of '{name}' is left to its host: {why}");
                    }
                    Err(e) => {
                        tracing::warn!("walking '{name}' after its Reflection changed failed: {e}");
                    }
                }
            }
            Err(e) => {
                tracing::warn!("could not check the Reflection rows of '{name}': {e}");
            }
        }
    }

    /// [`Engine::heal_reflection_rows`] after a write that reindexed only
    /// `path` of `domain`, when that path can move the Reflection's mode:
    /// the MANIFEST (the switch) or a file under `reflections/` (an engram
    /// there holds a switch pending).
    pub(super) async fn heal_reflection_rows_after(&self, domain: &str, path: &str) {
        if may_move_reflection_mode(path) {
            self.heal_reflection_rows(domain).await;
        }
    }

    /// Whether the index of file domain `name` disagrees with the Reflection
    /// mode in effect, which only a walk of the whole domain mends:
    ///
    /// - in effect, and an engram row sits under `reflections/` (a page
    ///   indexed while the switch was off or pending, or by an older
    ///   version), or no page and no file has a row while the folder holds
    ///   one (a page that never was an engram);
    /// - not in effect (off or pending), and a page or a Reflection file
    ///   still has a row.
    ///
    /// A domain with an unresolved host move answers `false`: its walk keeps
    /// the rows it does not see on purpose, and the walk that resolves the
    /// move mends them.
    async fn reflection_rows_out_of_step(&self, name: &str) -> Result<bool> {
        let ContentSource::File { root } = self.read_source(name) else {
            return Ok(false);
        };
        let mode = self.reflection_mode(name).await?;
        {
            let store = self.store.lock().await;
            let Some(id) = store.domain_id(name).await? else {
                return Ok(false);
            };
            if store.shares_database() && store.host_move_text(id).await?.is_some() {
                return Ok(false);
            }
            if mode == crystalline_core::ReflectionMode::Effective
                && !store.engram_rows_under_reflections(id, 1).await?.is_empty()
            {
                return Ok(true);
            }
            let rows = store.has_reflection_rows(id).await?;
            match mode {
                crystalline_core::ReflectionMode::Off => return Ok(rows),
                crystalline_core::ReflectionMode::Effective if rows => return Ok(false),
                crystalline_core::ReflectionMode::Effective => {}
            }
        }
        tokio::task::spawn_blocking(move || crystalline_index::reflection_files_on_disk(&root))
            .await
            .map_err(|e| {
                EngineError::Internal(format!(
                    "the Reflection folder of '{name}' could not be read: {e}"
                ))
            })
    }

    /// The body of [`Engine::sync_paths_as`], with whether its scan was
    /// applied (`false` for a pass that walked nothing: a virtual domain, a
    /// rename in progress, a domain another instance hosts).
    async fn sync_paths_walk(
        &self,
        name: &str,
        paths: Vec<String>,
        actor: Option<&str>,
    ) -> Result<(SyncReport, bool)> {
        let ContentSource::File { root } = self.content_source(name)? else {
            // A virtual domain has no files on disk; there is nothing to scan.
            return Ok((
                SyncReport {
                    domain: name.to_string(),
                    ..SyncReport::default()
                },
                false,
            ));
        };
        // An engine with no instance id on a shared database walks no file
        // domain, a targeted pass as little as a complete one.
        if let Some(reason) = self.walks_no_file_domain().await {
            return Err(EngineError::Conflict(reason));
        }
        // Skipped while a rename has the domain paused; see `sync_take_over`.
        // Or while its Reflection folder is replaced; see `sync_walk`.
        let (Some(_pass), Some(_quiet)) = (
            self.try_enter_sync(name),
            self.takeovers.try_enter_pass(name),
        ) else {
            return Ok((
                SyncReport {
                    domain: name.to_string(),
                    ..SyncReport::default()
                },
                false,
            ));
        };
        let collab = !self.instance_id.is_empty();
        let (domain, snapshot) = {
            let store = self.store.lock().await;
            if collab {
                match self.claim_file_host(&*store, name, &root, false).await? {
                    HostClaim::Acquired { .. } => {}
                    // A one-shot command is refused with the reason, so
                    // the verb that ran it (an import, a discard, a direct
                    // commit) says why its files are not indexed. The
                    // daemon's watcher passes over it quietly: the host
                    // indexes the domain.
                    HostClaim::HeldByOther(host) if self.is_one_shot() => {
                        return Err(EngineError::Conflict(host_refusal(name, &host)));
                    }
                    HostClaim::HeldByOther(host) => {
                        tracing::debug!(
                            "targeted sync skipped: domain '{name}' is hosted by {}",
                            host.label
                        );
                        return Ok((
                            SyncReport {
                                domain: name.to_string(),
                                ..SyncReport::default()
                            },
                            false,
                        ));
                    }
                }
            }
            let domain = store
                .upsert_domain(name, Some(&root.to_string_lossy()), DomainKind::File)
                .await?;
            let snapshot = store.file_stamps(domain).await?;
            (domain, snapshot)
        };
        let manifest_touched = Self::touches_manifest(&paths);
        let mut scan = scan_paths(name, &root, snapshot, paths, &self.chunk_params).await;
        if collab {
            scan.walked_by(&self.instance_id);
        }
        let applied = {
            let store = self.store.lock().await;
            apply_scan(&*store, domain, scan).await
        };
        let report = match applied {
            Ok(report) => report,
            Err(IndexError::NotHost(why)) => {
                self.lost_host(name);
                return Err(EngineError::Conflict(why));
            }
            Err(IndexError::HostMoveChanged(why)) => return Err(EngineError::Conflict(why)),
            Err(e) => {
                return Err(EngineError::Internal(format!(
                    "targeted sync of '{name}' failed: {e}"
                )));
            }
        };
        report.log_failed(
            &self.unreadable_engrams,
            false,
            &root,
            std::time::Instant::now(),
        );
        self.bump_after_apply(name, &report);
        // An out-of-band edit the watcher caught changes what the folder's
        // generated index should say.
        if changed_anything(&report) {
            self.refresh_index_files(name, touched_by(&report)).await;
        }
        // An edit of the MANIFEST outside any verb may change the name the
        // domain declares.
        if manifest_touched {
            self.refresh_names().await;
        }
        // Announced first: a threads file the engine just wrote comes back
        // here as an echo the bus drops, and that echo asks for no backup.
        let threads_heard = self.announce_report(name, &report, actor);
        if report.reflections_changed > 0 || threads_heard {
            // A file dropped into the Reflection by hand, found by the
            // watcher: an edit, as in the full sync. A threads file counts
            // too: it has no row, but the backup commits it.
            self.mark_reflection_dirty(name, crate::reflection_backup::BackupCause::Edit);
        }
        Ok((report, true))
    }

    /// Why this engine walks no file domain, or `None` when it may. The one
    /// guard every walk of the engine asks (the sync, the targeted sync and
    /// the reindex): on a shared database an engine with no instance id
    /// cannot hold a domain's host lock, and its walk would delete the rows
    /// of files only the host's disk has and end a host move that is not its
    /// own. Every production opener on a shared database gives its engine
    /// this machine's id (the daemon, the embedded MCP stack, the standalone
    /// opener and the daemonless `crystalline sync` and `reindex`), so this
    /// guards an engine built without one.
    pub(super) async fn walks_no_file_domain(&self) -> Option<String> {
        (self.instance_id.is_empty() && self.store.lock().await.shares_database())
            .then(|| REFUSED_ANONYMOUS_WALK.to_string())
    }

    /// A walk of `name` found its host lock taken by another instance: this
    /// instance stops hosting the domain at once, as the Reflection gate's
    /// confirm does, rather than at its next heartbeat.
    pub(super) fn lost_host(&self, name: &str) {
        if self.hosted.write().unwrap().remove(name).is_some() {
            self.announce_host_moved(name);
        }
    }

    /// An apply ended a host move: the Reflection backup held back while it
    /// was open is due now, so the edits made during the move reach the
    /// backup branch without waiting for the next one.
    pub(super) fn after_host_move_resolved(&self, name: &str, report: &SyncReport) {
        if report.host_move_resolved {
            self.mark_reflection_dirty(name, crate::reflection_backup::BackupCause::Edit);
        }
    }

    /// Reindex all file domains. `full` re-reads, re-parses and re-upserts every
    /// file rather than only the ones whose modification time or size moved, and
    /// destroys nothing on the way: each domain serves its previous complete
    /// rows until its own rebuild commits, files gone from disk are pruned as a
    /// sync prunes them, and a chunk whose text is unchanged keeps its
    /// embedding. Virtual-domain rows are never touched at all - they have no
    /// files to rebuild from. In collaboration mode a domain hosted by another
    /// live instance is left untouched, so a non-host never rebuilds the host's
    /// rows out from under it.
    ///
    /// The true wipe is not here: it needs the index file to itself, which the
    /// daemon is holding, so it lives on the daemonless
    /// `crystalline reindex --wipe`.
    ///
    /// The loop is [`crystalline_index::reindex_domains`], shared with the
    /// daemonless `crystalline reindex`: this side supplies only what is the
    /// daemon's own business, the host claim before a domain is touched and the
    /// generated index files after one changed.
    pub async fn reindex(&self, full: bool) -> Result<Value> {
        let _activity = ActivityState::begin(&self.activity, "reindex", None);
        // A domain a rename has paused is left to the sync that ends it.
        let mut targets = self.sync_targets(None)?;
        targets.retain(|(name, _)| !self.is_renaming(name));
        // Nor is one whose Reflection folder is replaced, and a swap waits for
        // the walks counted here.
        let mut quiet = Vec::new();
        let mut restoring = Vec::new();
        targets.retain(|(name, _)| {
            let pass = self.takeovers.try_enter_pass(name);
            let free = pass.is_some();
            quiet.extend(pass);
            if !free {
                restoring.push(json!({ "domain": name, "restoring": true }));
            }
            free
        });
        let hooks = DaemonReindexHooks {
            engine: self,
            collab: !self.instance_id.is_empty(),
            anonymous: self.walks_no_file_domain().await,
            lost: std::sync::Mutex::new(Vec::new()),
            skipped: std::sync::Mutex::new(Vec::new()),
        };
        let reindexed = reindex_domains(
            &*self.store,
            &targets,
            &self.chunk_params,
            full.then_some(RebuildKind::Full),
            &hooks,
        )
        .await;
        // A one-shot command gives back the locks it took, success or not.
        self.release_taken_hosts().await;
        let reports = reindexed?;
        let lost = std::mem::take(&mut *hooks.lost.lock().unwrap());
        let mut skipped = std::mem::take(&mut *hooks.skipped.lock().unwrap());
        skipped.append(&mut restoring);
        Ok(json!({
            "full": full,
            "reports": serde_json::to_value(&reports).unwrap_or(Value::Null),
            "failed": lost,
            "skipped": skipped,
        }))
    }

    /// Reparse every virtual domain in scope whose rows an older parser
    /// derived, from the content the database stores for it, which stays
    /// byte for byte what it was (see [`crystalline_index::reparse`]). A
    /// domain already at the
    /// current generation costs one read of its stamp, and a domain the index
    /// holds no row for yet has nothing to reparse.
    ///
    /// A read-only instance on a database other instances share returns at
    /// once: the reparse writes rows, and a writable instance of that
    /// database (or a `crystalline sync`) does it. A read-only instance on
    /// its own index reparses as any other.
    ///
    /// A reparse that fails keeps the batches it committed and leaves the
    /// domain's generation where it was, so the next sync goes on; it is
    /// logged and answered as a `failed` entry of the sync, never as the
    /// sync's error, so one virtual domain that cannot be reparsed never
    /// stops the rest.
    async fn reparse_virtual_domains(
        &self,
        only: Option<&str>,
        run: &mut WalkedDomains,
    ) -> Result<()> {
        let names: Vec<String> = match only {
            Some(name) => match self.content_source(name)? {
                ContentSource::Virtual => vec![name.to_string()],
                ContentSource::File { .. } => Vec::new(),
            },
            None => {
                let config = self.config.read().unwrap();
                config
                    .domains
                    .iter()
                    .filter(|(_, entry)| entry.is_virtual())
                    .map(|(name, _)| name.clone())
                    .collect()
            }
        };
        if self.read_only && !names.is_empty() && self.store.lock().await.shares_database() {
            static NOTED: std::sync::Once = std::sync::Once::new();
            NOTED.call_once(|| {
                tracing::info!(
                    "reparse of the virtual domains after a parser change is left to a writable instance of this database"
                )
            });
            return Ok(());
        }
        for name in names {
            let domain = self.store.lock().await.domain_id(&name).await;
            let domain = match domain {
                Ok(Some(domain)) => domain,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(domain = name.as_str(), error = %e, "reparse of '{name}' skipped: {e}");
                    run.failed
                        .push(json!({ "domain": name, "error": e.to_string() }));
                    continue;
                }
            };
            let (report, end) = self.reparse_domain(&name, domain, None, run.asked).await;
            run.reparsed |= changed_anything(&report);
            // The walk lists its own failed files; a virtual domain has no
            // walk, so what kept a row back is said here, in the log too: the
            // domain is stamped, so no later sync names it again.
            for (path, why) in &report.failed {
                tracing::warn!(
                    domain = name.as_str(),
                    path = path.as_str(),
                    error = why.as_str(),
                    "an engram was not reparsed after a parser change"
                );
            }
            let failure = match end {
                ReparseEnd::Failed(why) => Some(why),
                _ => report.failed.first().map(|(path, why)| {
                    format!(
                        "{} not reparsed after a parser change, first {path}: {why}",
                        crystalline_core::text::plural(report.failed.len(), "engram", "engrams")
                    )
                }),
            };
            if let Some(why) = failure {
                run.failed.push(json!({ "domain": name, "error": why }));
            }
        }
        Ok(())
    }

    /// Whether the file domain `name` still is the one a walk saw: the same
    /// index row and the same folder.
    async fn is_still(&self, name: &str, domain: DomainId, root: &Path) -> Result<bool> {
        let here = matches!(
            self.content_source(name),
            Ok(ContentSource::File { root: now }) if now == root
        );
        Ok(here && self.reader.domain_id(name).await? == Some(domain))
    }

    /// Reparse one domain when an older parser derived its rows, and announce
    /// the engrams that changed: `root` is the folder of a file domain. The
    /// report holds what is in the index now, also when the run stopped, which
    /// the second value says. Never fails: the rows of the engrams it did not
    /// reach are the ones the domain had before, and the next sync goes on.
    ///
    /// The store lock is held for a batch's rewrites and for nothing else, so
    /// searches, writes and other domains' syncs run beside it.
    ///
    /// Unless somebody `asked` for the sync, a domain whose last run left
    /// engrams out waits (`Engine::reparse_waits`).
    async fn reparse_domain(
        &self,
        name: &str,
        domain: DomainId,
        root: Option<&Path>,
        asked: bool,
    ) -> (SyncReport, ReparseEnd) {
        let mut report = SyncReport {
            domain: name.to_string(),
            ..SyncReport::default()
        };
        // A second sync that arrives while one reparses would compare the
        // same rows again, and find nothing the first does not.
        let Some(_running) = ReparseRunning::enter(&self.reparsing, name) else {
            return (report, ReparseEnd::Beside);
        };
        if root.is_some() {
            self.take_reparse_hold().await;
        }
        if !asked && self.reparse_can_wait(name, domain).await {
            tracing::debug!(
                domain = name,
                "reparse of '{name}' waits: the last one left engrams out, and they are still where they were"
            );
            return (report, ReparseEnd::Done);
        }
        let walker =
            (root.is_some() && !self.instance_id.is_empty()).then_some(self.instance_id.as_str());
        let outcome = Reparse {
            store: ReparseStore::Locked {
                lock: &*self.store,
                readers: Some(self.reader.clone()),
            },
            name,
            domain,
            root,
            chunk_params: &self.chunk_params,
            walker,
        }
        .run(&mut report)
        .await;
        {
            let mut waits = self.reparse_waits.lock().unwrap();
            waits.remove(name);
            if let Ok(Some(run)) = &outcome
                && !run.left_out.is_empty()
            {
                let left_out = run.left_out.iter().take(REPARSE_WAIT_PATHS);
                waits.insert(
                    name.to_string(),
                    ReparseWait {
                        domain,
                        until: std::time::Instant::now() + REPARSE_WAIT,
                        left_out: left_out.cloned().collect(),
                    },
                );
            }
        }
        if let Some(root) = root {
            report.log_failed(
                &self.unreadable_engrams,
                false,
                root,
                std::time::Instant::now(),
            );
        }
        if !report.changes.is_empty() || !report.reflection_changes.is_empty() {
            self.bump_after_apply(name, &report);
            if root.is_some() && changed_anything(&report) {
                self.refresh_index_files(name, touched_by(&report)).await;
            }
            self.announce_report(name, &report, None);
        }
        let Err(e) = outcome else {
            return (report, ReparseEnd::Done);
        };
        // Another instance took the domain over: the rest is its work.
        if matches!(e, IndexError::NotHost(_)) {
            self.lost_host(name);
            tracing::warn!(
                domain = name,
                error = %e,
                "reparse of '{name}' after a parser change stopped; its new host compares it: {e}"
            );
        } else {
            tracing::warn!(
                domain = name,
                error = %e,
                "reparse of '{name}' after a parser change failed; the next sync tries again: {e}"
            );
        }
        (report, ReparseEnd::Failed(e.to_string()))
    }

    /// Whether a domain is left alone after a reparse that left engrams out:
    /// for an hour, and only while each of them still has a row at its path.
    /// A walk that moved or removed one, after a rename on disk for example,
    /// has settled what held the stamp back, so nothing is waited for then.
    async fn reparse_can_wait(&self, name: &str, domain: DomainId) -> bool {
        let left_out = match self.reparse_waits.lock().unwrap().get(name) {
            Some(wait) if wait.domain == domain && std::time::Instant::now() < wait.until => {
                wait.left_out.clone()
            }
            _ => return false,
        };
        let there = self.reader.base_paths(domain, &left_out).await;
        there.is_ok_and(|there| left_out.iter().all(|path| there.contains(path)))
    }

    /// The file domains to sync, as `(name, root)` pairs. Virtual domains have
    /// no files, so they are skipped everywhere sync and reindex walk domains; a
    /// named sync of a virtual domain is a clean no-op.
    pub(super) fn sync_targets(&self, only: Option<&str>) -> Result<Vec<(String, PathBuf)>> {
        match only {
            Some(name) => match self.content_source(name)? {
                ContentSource::File { root } => Ok(vec![(name.to_string(), root)]),
                ContentSource::Virtual => Ok(Vec::new()),
            },
            None => {
                let mut targets: Vec<(String, PathBuf)> = Vec::new();
                let config = self.config.read().unwrap();
                for (name, entry) in &config.domains {
                    if let Some(root) = entry.file_path().filter(|_| !entry.is_virtual()) {
                        targets.push((name.clone(), root));
                    }
                }
                // A domain registered after startup and already resolved once
                // (e.g. by a named `ctl sync`) rides along on a full sync too.
                for (name, entry) in self.discovered_domains.read().unwrap().iter() {
                    if config.domains.contains_key(name) {
                        continue;
                    }
                    if let Some(root) = entry.file_path().filter(|_| !entry.is_virtual()) {
                        targets.push((name.clone(), root));
                    }
                }
                Ok(targets)
            }
        }
    }

    /// The recorded file stamps of one or every registered file domain, keyed
    /// by domain name and then by domain-relative path: what a caller
    /// compares the files on disk against to tell an indexed file from one
    /// the index has never seen. `crystalline doctor`'s orphan and unindexed
    /// checks read it over ctl, since this daemon holds the index file itself
    /// and a second opener would only collide with it.
    ///
    /// A store read, not a pure one: it upserts each domain row exactly as
    /// [`Engine::sync_take_over`] does, because stamps are keyed by domain id
    /// and a domain nobody has synced yet has no row to read. Nothing about
    /// what this daemon watches, syncs or caches changes here (see
    /// `Engine::diagnostic_file_domains`).
    ///
    /// Each entry carries the engram's mtime, size and checksum, more than a
    /// presence check needs, because a stamp is what the index records: a
    /// caller comparing content rather than presence should not need a second
    /// verb for it.
    pub async fn domain_file_stamps(&self, only: Option<&str>) -> Result<Value> {
        let targets = self.diagnostic_file_domains(only)?;
        let mut domains = serde_json::Map::new();
        let store = self.store.lock().await;
        for (name, root) in &targets {
            let domain = store
                .upsert_domain(name, Some(&root.to_string_lossy()), DomainKind::File)
                .await?;
            let stamps = store.file_stamps(domain).await?;
            domains.insert(
                name.clone(),
                serde_json::to_value(&stamps).unwrap_or(Value::Null),
            );
        }
        drop(store);
        Ok(json!({ "domains": Value::Object(domains) }))
    }

    /// Diagnostics for ctl `status`: per-domain stats, embedding coverage and the
    /// active full-text mode.
    ///
    /// Read through the read connections: it neither waits for a write nor
    /// holds one up. A write is committed before its caller gets an answer,
    /// so a status after it counts it.
    pub async fn status_report(&self) -> Result<Value> {
        let info = self.reader().store_info().await?;
        let stats = self.reader().domain_stats().await?;
        let coverage = self.reader().embedding_coverage().await?;
        let reflection = self
            .reader()
            .embedding_coverage_of(ChunkTable::Reflection)
            .await?;
        let contradictions = self.contradictions_status().await?;
        let active_embedded = coverage.embedded_for(&self.model_id);
        // Annotate each domain with its ownership relative to this instance so an
        // operator sees at a glance which domains this daemon hosts in a shared
        // database and which it serves read-from-database. `hosted_here` is true
        // only for a file domain whose host lock this instance holds.
        let domains: Vec<Value> = stats
            .iter()
            .map(|s| {
                let mut v = serde_json::to_value(s).unwrap_or(Value::Null);
                if let Value::Object(map) = &mut v {
                    let hosted_here = !self.instance_id.is_empty()
                        && s.host_instance_id.as_deref() == Some(self.instance_id.as_str());
                    map.insert("hosted_here".to_string(), json!(hosted_here));
                    // The index stamps only a sync that changed the domain;
                    // the report says when this engine last synced it.
                    map.insert(
                        "last_sync".to_string(),
                        json!(self.last_sync_of(&s.name, s.last_sync.as_deref())),
                    );
                }
                v
            })
            .collect();
        // Every registered virtual domain's declared name, which lives in its
        // MANIFEST engram in the database: `domain list` over the daemon reads
        // it from here, beside the counts, in the one call it makes.
        let table = self.name_table_now().await;
        let virtual_names: serde_json::Map<String, Value> = self
            .registered_domain_entries()
            .iter()
            .filter(|(_, entry)| entry.is_virtual())
            .map(|(name, _)| (name.clone(), json!(table.canonical(name).unwrap_or(name))))
            .collect();
        // What this engine serves, a domain it took in after its start
        // included: `status`, `doctor` and the bridge compare with it. Only
        // the machine owner reads this report (ctl `status`), so no name is
        // held back here.
        let registered = self.known_domain_names();
        let mut activity = self.activity.lock().unwrap().snapshot_json();
        if let Value::Object(map) = &mut activity {
            // Both backlogs: what the embed worker still has to do (R55).
            map.insert(
                "embedding_backlog".to_string(),
                json!(
                    coverage.backlog_for(&self.model_id) + reflection.backlog_for(&self.model_id)
                ),
            );
        }
        let device = self.provider().and_then(|p| p.device());
        let mut result = json!({
            "fts_mode": info.fts_mode,
            "schema_version": info.schema_version,
            "db_path": info.db_path,
            "db_size": info.db_size,
            "instance_id": if self.instance_id.is_empty() { Value::Null } else { json!(self.instance_id) },
            "registered": registered,
            "domains": serde_json::to_value(&domains).unwrap_or(Value::Null),
            "virtual_names": Value::Object(virtual_names),
            "embeddings": {
                "active_model": self.model_id,
                "provider": self.provider().is_some(),
                // The device the loaded local model runs on, with the reason
                // when it is the CPU on a Mac that has a GPU; absent for a
                // remote provider or none at all.
                "device": device.as_ref().map(ToString::to_string),
                "embedded_chunks": active_embedded,
                "total_chunks": coverage.total_chunks,
                "hybrid_available": coverage.has_active_embeddings(&self.model_id),
                // Both tables' chunks still waiting for the active model.
                "backlog": coverage.backlog_for(&self.model_id) + reflection.backlog_for(&self.model_id),
            },
            "contradictions": contradictions,
            "activity": activity,
        });
        // Only while the model is on a graphics card.
        if let Some(measured) = device
            .as_ref()
            .and_then(crystalline_index::addon_facts::embedding_measured)
        {
            result["embeddings"]["card_check"] = json!(measured);
        }
        // Only where shares exist at all, so a local install reports what it did.
        if self.github_enabled() {
            let share_identity = self.share_identity_effective();
            result["share_identity"] = json!({
                "mode": share_identity.mode.as_str(),
                "default": share_identity.is_default(),
                "reason": share_identity.reason_text(),
            });
        }
        let pruned: Vec<Value> = self
            .model_cache_pruned
            .read()
            .unwrap()
            .iter()
            .map(|(repo, bytes)| json!({ "repo": repo, "bytes": bytes }))
            .collect();
        if !pruned.is_empty()
            && let Some(emb) = result.get_mut("embeddings").and_then(Value::as_object_mut)
        {
            emb.insert("pruned_model_cache".to_string(), Value::Array(pruned));
        }
        // Only while background embedding is paused.
        if let Some(paused) = self.embed_pause_report()
            && let Some(emb) = result.get_mut("embeddings").and_then(Value::as_object_mut)
        {
            emb.insert("paused".to_string(), paused);
        }
        // Only while a Reflection holds a chunk, so the output stays
        // byte-stable for an install that never turns one on.
        if reflection.total_chunks > 0
            && let Some(emb) = result.get_mut("embeddings").and_then(Value::as_object_mut)
        {
            emb.insert(
                "reflection_chunks".to_string(),
                json!(reflection.total_chunks),
            );
            emb.insert(
                "reflection_embedded_chunks".to_string(),
                json!(reflection.embedded_for(&self.model_id)),
            );
        }
        // Only while a Reflection waits for its restore from the backup
        // branch, so the output stays byte-stable otherwise.
        let restoring = self.reflection_restores_pending();
        if !restoring.is_empty()
            && let Value::Object(map) = &mut result
        {
            map.insert("reflection_restoring".to_string(), json!(restoring));
        }
        // Omitted entirely while collaboration is off, so pre-feature output
        // stays byte-stable for an install that never touches GitHub.
        if self.config.read().unwrap().github_enabled()
            && let Value::Object(map) = &mut result
        {
            map.insert("origins".to_string(), self.origins_status_block().await);
        }
        Ok(result)
    }

    /// Engram chunks awaiting embedding for the active model (R55): the
    /// figure the contradiction gate and the similar wait read, and the
    /// engram half of `status_report`'s `embedding_backlog`, which adds
    /// [`Engine::reflection_embedding_backlog`]. Reads the cached coverage
    /// snapshot, so it is cheap enough for the daemon's self-heal tick to
    /// poll; no per-chunk scan.
    pub async fn embedding_backlog(&self) -> Result<usize> {
        let store = self.store.lock().await;
        let left = store
            .embedding_coverage()
            .await?
            .backlog_for(&self.model_id);
        // Under the lock, so a batch stored by an embed pass is either in
        // this number or taken off it, never both.
        metrics::embedding_backlog(Backlog::Engram, left);
        Ok(left)
    }

    /// Reflection chunks awaiting the active model (R55): the daemon tick
    /// asks for an embed while it is non-zero, and `status` adds it to the
    /// engram backlog. Never read by the contradiction gate or the similar
    /// wait, which wait on engram chunks only.
    pub async fn reflection_embedding_backlog(&self) -> Result<usize> {
        let store = self.store.lock().await;
        let left = store
            .embedding_coverage_of(ChunkTable::Reflection)
            .await?
            .backlog_for(&self.model_id);
        // Under the lock, as in [`Engine::embedding_backlog`].
        metrics::embedding_backlog(Backlog::Reflection, left);
        Ok(left)
    }

    /// Record what the model-cache prune removed, for `ctl status`. Called once
    /// per start, right after the active model has loaded.
    pub fn record_model_cache_prune(&self, removed: Vec<(String, u64)>) {
        *self.model_cache_pruned.write().unwrap() = removed;
    }

    /// The repositories the model cache is pruned down to, or `None` when this
    /// instance must not prune weights at all.
    ///
    /// `None` in the same three cases as before: a read-only instance, a
    /// remote embedding provider, or an active embedding model this build
    /// does not know. Otherwise the active embedding model's repository, plus
    /// the configured contradiction profile's when `evolve.contradictions` is
    /// not off, so a changed profile's previous checkpoint goes at the next
    /// start and a profile turned off leaves no checkpoint behind.
    fn model_cache_keep(&self) -> Option<Vec<&'static str>> {
        if self.read_only {
            return None;
        }
        let mut keep = vec![self.active_local_model()?.repo];
        if let Some(nli) = self.contradiction_model() {
            keep.push(nli.repo);
        }
        Some(keep)
    }

    /// The table entry of the active model when the configured provider is
    /// the local one, whatever the instance's mode. `None` for a remote
    /// provider or a model this build does not know.
    fn active_local_model(&self) -> Option<&'static crystalline_index::LocalModel> {
        let local = match self.config.read().unwrap().embeddings.as_ref() {
            Some(e) => e.provider.trim() == "local",
            // No embeddings block is the local provider on the default model.
            None => true,
        };
        if !local {
            return None;
        }
        crystalline_index::local_model(&self.model_id)
    }

    /// Settle the active model's cached snapshots, once per start and only
    /// after the model has LOADED, beside [`Engine::prune_model_cache`].
    ///
    /// - Loaded the pinned commit while older snapshots of the same repo are
    ///   still cached: those go now ([`crystalline_index::retire_older_snapshots`]),
    ///   on a writable instance only, for the same reason the prune is, and
    ///   only in the default model cache: a `CRYSTALLINE_MODELS_DIR` is the
    ///   user's folder and is never cleaned, which is logged instead.
    /// - Started on an older snapshot because the pinned commit is not cached
    ///   yet: the pinned commit is fetched in the background, never blocking
    ///   the start or a search. This process keeps the snapshot it loaded;
    ///   the next start switches. A failed fetch (offline, a mirror without
    ///   that commit, a read-only cache) is one log line, and the next start
    ///   tries again. There is no retry loop.
    /// - Stayed on an older snapshot because the pinned one has other weights:
    ///   nothing happens. The load logged why, and doctor shows it.
    pub async fn settle_model_snapshots(&self, models_dir: PathBuf) {
        let Some(model) = self.active_local_model() else {
            return;
        };
        let dir = models_dir.clone();
        let choice =
            tokio::task::spawn_blocking(move || crystalline_index::choose_snapshot(&dir, model))
                .await;
        let choice = match choice {
            Ok(choice) => choice,
            Err(err) => {
                tracing::warn!("the model snapshot check failed: {err}");
                return;
            }
        };
        let user_dir = crystalline_core::config::models_dir_is_user_provided();
        match settle_action(&choice, self.read_only, user_dir) {
            SettleAction::Retire => {
                let retired = tokio::task::spawn_blocking(move || {
                    crystalline_index::retire_older_snapshots(&models_dir, model)
                })
                .await;
                if let Err(err) = retired {
                    tracing::warn!("the model snapshot cleanup task failed: {err}");
                }
            }
            SettleAction::LeaveInUserDir => tracing::info!(
                model = model.id,
                path = %models_dir.display(),
                "an older snapshot of the embedding model is still in CRYSTALLINE_MODELS_DIR; \
                 the pinned commit is in use, and Crystalline never cleans a folder you provide"
            ),
            SettleAction::FetchPinned => {
                let SnapshotChoice::Older { commit, .. } = choice else {
                    return;
                };
                let ecfg = self
                    .config
                    .read()
                    .unwrap()
                    .embeddings
                    .clone()
                    .unwrap_or_else(|| crystalline_core::config::EmbeddingsConfig {
                        provider: "local".to_string(),
                        model: model.id.to_string(),
                        endpoint: None,
                        api_key_env: None,
                        region: None,
                        dimensions: None,
                        background_requests_per_minute: None,
                        acceleration: Default::default(),
                    });
                tokio::spawn(async move {
                    match crystalline_index::update_local_model(&ecfg).await {
                        Ok(_) => tracing::info!(
                            model = model.id,
                            pinned = model.revision,
                            "fetched the pinned commit of the embedding model; the next start uses it"
                        ),
                        Err(err) => tracing::warn!(
                            model = model.id,
                            commit = %commit,
                            pinned = model.revision,
                            "could not fetch the pinned commit of the embedding model, staying on the cached one until the next start: {err}"
                        ),
                    }
                });
            }
            SettleAction::Nothing => {}
        }
    }

    /// Prune the model cache down to the active model's weights, recording what
    /// went so `ctl status` can report it.
    ///
    /// The daemon calls this once per start and only after the active model has
    /// LOADED, never before: a failed download must not be the reason the only
    /// working weights are deleted. The keep list holds the embedding model
    /// and, when the contradiction check is on, its profile's checkpoint.
    /// Every failure is logged and swallowed, because an unpruned cache costs
    /// disk and nothing else.
    pub async fn prune_model_cache(&self, models_dir: PathBuf) {
        let Some(keep) = self.model_cache_keep() else {
            return;
        };
        let removed = tokio::task::spawn_blocking(move || {
            crystalline_index::prune_model_cache(&models_dir, &keep)
        })
        .await;
        match removed {
            Ok(Ok(removed)) if !removed.is_empty() => {
                let bytes: u64 = removed.iter().map(|(_, b)| b).sum();
                tracing::info!(
                    models = removed.len(),
                    bytes,
                    "pruned unused models from the cache"
                );
                self.record_model_cache_prune(removed);
            }
            Ok(Ok(_)) => {}
            Ok(Err(err)) => tracing::warn!("could not prune the model cache: {err}"),
            Err(err) => tracing::warn!("the model cache prune task failed: {err}"),
        }
    }

    /// How many prune statements [`Engine::prune_stale_embeddings_if_complete`]
    /// has sent to the store since this engine was built.
    ///
    /// The seam exists because the prune's cost is the statement, not its
    /// result: at full coverage it clears nothing whether it runs or not, so
    /// "it was skipped" is invisible in every observable the engine otherwise
    /// has. Nothing in the daemon, the CLI or the MCP surface reads this.
    #[cfg(any(test, feature = "testing"))]
    pub fn prune_statements_issued(&self) -> u64 {
        self.prune_statements
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many times a team domain's change list has walked a folder since
    /// this engine was built: every call of [`Engine::team_local_changes`],
    /// which reads and hashes every file of the domain it is asked about.
    ///
    /// The seam exists because the cost is invisible in the answer: a diff
    /// built from one walk and a diff built from one walk per changed file are
    /// the same JSON, so only a count tells the two apart. Read as a delta
    /// around the call under test, since building a fixture walks too. Nothing
    /// in the daemon, the CLI or the MCP surface reads this.
    #[cfg(any(test, feature = "testing"))]
    pub fn detection_walks(&self) -> u64 {
        self.detection_walks
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Clear the vectors of every model but the active one, but only once the
    /// active model covers every chunk, table by table.
    ///
    /// `None` says no chunk table met the condition and nothing was touched;
    /// `Some(n)` says the prune ran on at least one table and cleared `n`
    /// chunks across them. The gate is the whole point: below full coverage
    /// the chunks a pass has not reached yet still carry the previous model's
    /// vectors, and those are what search and the neighbours answer from until
    /// it does. Each table is gated on its own coverage, so a table the pass
    /// has finished is pruned while another still waits.
    pub async fn prune_stale_embeddings_if_complete(&self) -> Result<Option<usize>> {
        let store = self.store.lock().await;
        let mut answer: Option<usize> = None;
        for &table in ChunkTable::ALL {
            let coverage = store.embedding_coverage_of(table).await?;
            if coverage.total_chunks == 0
                || coverage.embedded_for(&self.model_id) < coverage.total_chunks
            {
                continue;
            }
            // Under the gate above every chunk of this table already carries
            // the active model, so a snapshot showing one embedding group and
            // no chunk this model does not account for has already proved the
            // statement would match nothing. Skip it there: a pass runs on
            // every write and the statement is a scan of the chunk table. What
            // survives this is the index the snapshot cannot vouch for, a
            // second group or an embedded chunk outside the model's count, and
            // that one still runs.
            if coverage.models.len() <= 1
                && coverage.embedded_chunks == coverage.embedded_for(&self.model_id)
            {
                answer.get_or_insert(0);
                continue;
            }
            #[cfg(any(test, feature = "testing"))]
            self.prune_statements
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let pruned = store
                .prune_embeddings_except_in(table, &self.model_id)
                .await?;
            if pruned > 0 {
                tracing::info!(
                    model = %self.model_id,
                    table = ?table,
                    pruned,
                    "cleared the vectors of a model this install no longer uses"
                );
            }
            *answer.get_or_insert(0) += pruned;
        }
        drop(store);
        Ok(answer)
    }

    /// Best-effort WAL checkpoint: reclaims disk after a burst of writes (a
    /// bulk embed pass, daemon shutdown) by merging the WAL back into the main
    /// db file and truncating it. The engine already bounds WAL growth on its
    /// own (a passive checkpoint fires past a hardcoded un-backfilled-frame
    /// threshold, see the PRAGMA probe comment on `TursoStore::build`), so
    /// this call is disk hygiene, never growth control - callers must not
    /// depend on it for correctness. Errors are logged and swallowed: never
    /// let a checkpoint block or fail the caller. A no-op on Postgres via the
    /// `Store::checkpoint_wal` trait default.
    pub async fn checkpoint_wal(&self) {
        let store = self.store.lock().await;
        if let Err(e) = store.checkpoint_wal().await {
            tracing::warn!("WAL checkpoint failed: {e}");
        }
    }

    /// The domain-id set this instance should embed, or `None` for "all domains".
    /// Outside collaboration mode it is `None` (embed everything). In
    /// collaboration mode it is the file domains this instance hosts plus every
    /// virtual domain (whose single source of truth is the shared database, so
    /// every instance is jointly responsible for keeping them embedded). An empty
    /// set is returned as `Some([])`, which the store treats as "nothing to do".
    pub(super) async fn embed_scope(&self, store: &dyn Store) -> Result<Option<Vec<DomainId>>> {
        if self.instance_id.is_empty() {
            return Ok(None);
        }
        let mut ids: Vec<DomainId> = self.hosted.read().unwrap().values().copied().collect();
        let mut virtuals: Vec<String> = self
            .config
            .read()
            .unwrap()
            .domains
            .iter()
            .filter(|(_, e)| e.is_virtual())
            .map(|(n, _)| n.clone())
            .collect();
        for (name, entry) in self.discovered_domains.read().unwrap().iter() {
            if entry.is_virtual() && !self.config.read().unwrap().domains.contains_key(name) {
                virtuals.push(name.clone());
            }
        }
        for name in virtuals {
            let id = store
                .upsert_domain(&name, None, DomainKind::Virtual)
                .await?;
            ids.push(id);
        }
        ids.sort_by_key(|d| d.0);
        ids.dedup_by_key(|d| d.0);
        Ok(Some(ids))
    }

    /// Embed outstanding chunks for the active model in bounded batches, locking
    /// the store only to pull jobs and to store vectors so long embeds do not
    /// block searches. Returns the number of chunks embedded, which is `0` both
    /// when there was nothing to embed and when another pass was already
    /// walking the backlog; [`Self::embed_pending_outcome`] tells those apart
    /// and is what a caller reporting a count to a person wants.
    pub async fn embed_pending(&self) -> Result<usize> {
        self.embed_pending_with_page(EMBED_PAGE_SIZE).await
    }

    /// [`Self::embed_pending`], saying which of the two things happened rather
    /// than folding a turned-away request into a zero.
    pub async fn embed_pending_outcome(&self) -> Result<EmbedOutcome> {
        self.embed_pass_with_page(EMBED_PAGE_SIZE).await
    }

    /// [`Self::embed_pending`] with an explicit backlog page size. Production
    /// callers take [`EMBED_PAGE_SIZE`] through the wrapper; the parameter lets
    /// a test drive several pages over a small corpus.
    pub async fn embed_pending_with_page(&self, page_size: usize) -> Result<usize> {
        Ok(self.embed_pass_with_page(page_size).await?.embedded())
    }

    /// The pass itself, reporting its outcome.
    ///
    /// A batch the provider rejects for its input is skipped, not fatal: its
    /// chunks keep no embedding and stay in the backlog, visible in `status`,
    /// for a later pass, so one poisoned batch cannot starve the whole queue.
    /// A batch that fails because the provider is unavailable or refuses this
    /// instance ends the pass at once and opens the breaker
    /// ([`crate::embed_pace`]): nothing after it is sent, and no pass starts
    /// until the pause is over. Every provider call takes a token of the
    /// background rate cap first. Only store errors abort the pass.
    ///
    /// One pass runs at a time. A caller that arrives while another pass is
    /// walking the backlog is turned away at once instead of walking it a
    /// second time with its own cursor: two passes do not share a backlog, they
    /// shadow each other. Nothing is dropped by that - the running pass is told
    /// to walk again, and a walk starts at the head of the backlog, so it picks
    /// up whatever the second caller had just written.
    async fn embed_pass_with_page(&self, page_size: usize) -> Result<EmbedOutcome> {
        if self.provider().is_none() {
            return Ok(EmbedOutcome::Embedded {
                chunks: 0,
                pruned: 0,
            });
        }
        if let Some((retry_in, kind)) = self.embed_paused() {
            tracing::debug!(retry_in = ?retry_in, "embedding is paused; the pass waits");
            return Ok(EmbedOutcome::Paused {
                chunks: 0,
                retry_in,
                kind,
            });
        }
        let Some(mut pass) = EmbedPass::claim(&self.embed_gate) else {
            tracing::debug!("an embed pass is already running; it walks the backlog again");
            return Ok(EmbedOutcome::AlreadyRunning);
        };
        let started = tokio::time::Instant::now();
        let _measured = crate::timing::Measured::new("embed pass", None, started);
        let backlog = self.background_embed_backlog().await;
        let page_size = page_size.max(1);
        let mut embedded = 0usize;
        let mut skipped = 0usize;
        let mut activity: Option<ActivityGuard> = None;
        loop {
            let walk = self.embed_one_walk(page_size, &mut activity).await?;
            embedded += walk.embedded;
            skipped += walk.skipped;
            if walk.paused {
                log_embedded(embedded, skipped, started.elapsed());
                let (retry_in, kind) = self
                    .embed_paused()
                    .unwrap_or((Duration::ZERO, EmbedErrorKind::Unavailable));
                // Dropping the claim ends the pass without walking again.
                drop(pass);
                return Ok(EmbedOutcome::Paused {
                    chunks: embedded,
                    retry_in,
                    kind,
                });
            }
            if !pass.walk_again() {
                break;
            }
        }
        log_embedded(embedded, skipped, started.elapsed());
        if backlog > crate::embed_pace::CAUGHT_UP_BACKLOG && embedded > 0 {
            tracing::info!(
                chunks = embedded,
                elapsed = ?started.elapsed(),
                "embedding caught up"
            );
        }
        // A completed pass is the moment the previous model's vectors stop
        // being the answer to anything: the active model now covers every
        // chunk, so what is left of another model is dead weight. Never fatal -
        // a failure here costs disk, not correctness.
        let pruned = match self.prune_stale_embeddings_if_complete().await {
            Ok(Some(n)) => n,
            Ok(None) => 0,
            Err(e) => {
                tracing::warn!("could not prune stale embeddings after an embed pass: {e}");
                0
            }
        };
        Ok(EmbedOutcome::Embedded {
            chunks: embedded,
            pruned,
        })
    }

    /// One walk of the backlog, head to tail, for [`Self::embed_pass_with_page`].
    /// The activity is the caller's so a pass that walks twice stays one
    /// operation in `status`.
    async fn embed_one_walk(
        &self,
        page_size: usize,
        activity: &mut Option<ActivityGuard>,
    ) -> Result<Walk> {
        let mut walk = Walk::default();
        let Some(provider) = self.provider() else {
            return Ok(walk);
        };
        let model = self.model_id.clone();
        // In collaboration mode the scan is scoped to the file domains this
        // instance hosts plus all virtual domains, so a non-host does not
        // wastefully re-embed a chunk another instance owns; standalone it
        // embeds everything. The scope holds for the whole walk and is read
        // again for the next one, so a domain this instance took over while the
        // pass ran is covered by it.
        let scope = {
            let store = self.store.lock().await;
            self.embed_scope(&*store).await?
        };
        // The backlog is walked one keyset page at a time so a large first index
        // never holds every chunk's text at once. A page is pulled on the
        // engine's reader and the vectors are written under the store lock,
        // never held across the embed call.
        //
        // Every chunk table is walked in turn, engrams first, each with its own
        // keyset cursor: a cursor is a position in one table's ordering and
        // means nothing in another's.
        for &table in ChunkTable::ALL {
            let mut cursor: Option<(i64, i64)> = None;
            loop {
                let mut jobs = {
                    self.reader()
                        .chunks_needing_embedding_in(
                            table,
                            &model,
                            scope.as_deref(),
                            page_size,
                            cursor,
                        )
                        .await?
                };
                if jobs.is_empty() {
                    break;
                }
                // A short page is the last one. The cursor is taken from the store's
                // ordering, before the length sort reorders the page.
                let last_page = jobs.len() < page_size;
                cursor = jobs.last().map(|j| (j.engram_id, j.seq));
                // Length-sort so batches pay for their longest member once instead
                // of padding every short chunk out to whatever long one happened to
                // land in the same batch.
                order_jobs_for_batching(&mut jobs);
                if activity.is_none() {
                    *activity = Some(ActivityState::begin(&self.activity, "embed", None));
                }
                for batch in jobs.chunks(provider.batch_size().max(1)) {
                    let texts: Vec<String> = batch.iter().map(|j| j.text.clone()).collect();
                    self.take_embed_token().await;
                    // A batch the provider cannot handle is skipped: its chunks
                    // keep no embedding, so they stay in the backlog for a
                    // later pass instead of starving every batch behind them.
                    // A provider that is down or refuses this instance ends
                    // the walk instead: the next batch would fail the same way.
                    let vectors = match provider.embed(&texts).await {
                        Ok(v) if v.len() == batch.len() => v,
                        Ok(v) => {
                            tracing::debug!(
                                chunks = ?batch.iter().map(|j| j.chunk_id).collect::<Vec<_>>(),
                                "skipping an embed batch: the provider returned {} vectors for {} inputs",
                                v.len(),
                                batch.len()
                            );
                            walk.skipped += batch.len();
                            continue;
                        }
                        Err(e) => match e.embed_kind() {
                            EmbedErrorKind::Input => {
                                tracing::debug!(
                                    chunks = ?batch.iter().map(|j| j.chunk_id).collect::<Vec<_>>(),
                                    error = %crate::query_embed::cause_chain(&e),
                                    "skipping an embed batch the provider rejected"
                                );
                                walk.skipped += batch.len();
                                continue;
                            }
                            kind => {
                                self.embed_batch_failed(kind, &e).await;
                                walk.paused = true;
                                return Ok(walk);
                            }
                        },
                    };
                    let rows: Vec<crystalline_index::EmbeddingRow> = batch
                        .iter()
                        .zip(vectors)
                        .map(|(job, embedding)| crystalline_index::EmbeddingRow {
                            chunk_id: job.chunk_id,
                            dims: embedding.len(),
                            embedding,
                        })
                        .collect();
                    {
                        let store = self.store.lock().await;
                        store.store_embeddings_in(table, &rows, &model).await?;
                        // Before the lock is free and before a resumed pass
                        // reads the backlog again, which knows this batch.
                        let kind = match table {
                            ChunkTable::Engram => Backlog::Engram,
                            ChunkTable::Reflection => Backlog::Reflection,
                        };
                        metrics::embedding_backlog_done(kind, batch.len());
                    }
                    walk.embedded += batch.len();
                    self.embed_batch_succeeded().await;
                }
                if last_page {
                    break;
                }
            }
        }
        Ok(walk)
    }

    /// tokio's clock as a standard instant, so a test with paused time drives
    /// the pace.
    fn pace_now() -> std::time::Instant {
        tokio::time::Instant::now().into_std()
    }

    /// How long background embedding stays paused, and the kind of failure
    /// that paused it; `None` when a pass may start (the breaker is closed, or
    /// its pause is over and the next pass probes). A search reads it too:
    /// while it is paused a query is not embedded and the search answers as
    /// text (`crate::query_embed::embed_query`).
    pub fn embed_paused(&self) -> Option<(Duration, EmbedErrorKind)> {
        self.embed_pace
            .lock()
            .unwrap()
            .breaker
            .paused(Self::pace_now())
    }

    /// Wait for a token of the background rate cap
    /// (`embeddings.background_requests_per_minute`). Every background
    /// provider call takes one; a search query never does. The cap is this
    /// instance's own: on several pods each one keeps its own count.
    pub(crate) async fn take_embed_token(&self) {
        let per_minute = crate::embed_pace::background_requests_per_minute(
            self.config.read().unwrap().embeddings.as_ref(),
        );
        loop {
            let wait = self
                .embed_pace
                .lock()
                .unwrap()
                .take(per_minute, Self::pace_now());
            match wait {
                Ok(()) => return,
                Err(wait) => tokio::time::sleep(wait).await,
            }
        }
    }

    /// The chunks of both tables still waiting for the active model, or `0`
    /// when the probe fails (it only feeds a log line).
    async fn background_embed_backlog(&self) -> usize {
        let engrams = self.embedding_backlog().await.unwrap_or(0);
        let reflections = self.reflection_embedding_backlog().await.unwrap_or(0);
        engrams + reflections
    }

    /// A background batch failed as `kind` (unavailable or refused): open the
    /// breaker, or make its pause longer when this was a probe, and log it.
    pub(crate) async fn embed_batch_failed(&self, kind: EmbedErrorKind, err: &IndexError) {
        let (tripped, opened_at) = {
            let mut pace = self.embed_pace.lock().unwrap();
            let tripped = pace.breaker.fail(kind, Self::pace_now());
            let now = crystalline_core::time::now();
            let retry_in = match tripped {
                crate::embed_pace::Tripped::Opened { retry_in } => {
                    pace.opened_at = Some(now);
                    retry_in
                }
                crate::embed_pace::Tripped::ProbeFailed { retry_in, .. } => retry_in,
            };
            pace.until = Some(
                now.saturating_add(
                    crystalline_core::time::Delta::from_std(retry_in)
                        .unwrap_or_else(|| crystalline_core::time::saturating_seconds(0)),
                ),
            );
            (tripped, pace.opened_at)
        };
        // Wake the embed worker whoever tripped the breaker (its own pass,
        // a direct request, the contradiction step): it then arms the timer
        // that starts the pass after the pause. With no worker this is a
        // no-op.
        let _ = self.request_embed();
        match tripped {
            crate::embed_pace::Tripped::Opened { retry_in } => {
                let provider = configured_provider(&self.config.read().unwrap());
                let pending = self.background_embed_backlog().await;
                tracing::warn!(
                    provider = %provider,
                    model = %self.model_id,
                    kind = %kind,
                    pending,
                    retry_in = ?retry_in,
                    error = %crate::query_embed::cause_chain(err),
                    "embedding paused"
                );
            }
            crate::embed_pace::Tripped::ProbeFailed {
                retry_in,
                still_paused,
            } => {
                if let Some((_, failures)) = still_paused {
                    let pending = self.background_embed_backlog().await;
                    tracing::warn!(
                        since = %opened_at.map(|s| s.rfc3339_secs_z()).unwrap_or_default(),
                        failures,
                        pending,
                        "embedding still paused"
                    );
                } else {
                    tracing::debug!(
                        kind = %kind,
                        retry_in = ?retry_in,
                        error = %crate::query_embed::cause_chain(err),
                        "an embedding probe failed"
                    );
                }
            }
        }
    }

    /// A background batch succeeded: close the breaker if it was open and
    /// say so once.
    pub(crate) async fn embed_batch_succeeded(&self) {
        let paused_for = {
            let mut pace = self.embed_pace.lock().unwrap();
            let paused_for = pace.breaker.succeed(Self::pace_now());
            if paused_for.is_some() {
                pace.opened_at = None;
                pace.until = None;
            }
            paused_for
        };
        if let Some(paused_for) = paused_for {
            let pending = self.background_embed_backlog().await;
            tracing::info!(paused_for = ?paused_for, pending, "embedding resumed");
        }
    }

    /// The breaker's state for `status` while it is open (from the failed
    /// batch until a batch succeeds): when the pause ends (wall time, in the
    /// past while the probe is due), the kind and when the breaker opened.
    pub(crate) fn embed_pause_report(&self) -> Option<Value> {
        let pace = self.embed_pace.lock().unwrap();
        let kind = pace.breaker.open_kind()?;
        Some(json!({
            "until": pace.until.map(|s| s.rfc3339_secs_z()),
            "kind": kind.as_str(),
            "since": pace.opened_at.map(|s| s.rfc3339_secs_z()),
        }))
    }

    /// Whether an embedding pass is walking the backlog right now. Cheap: one
    /// flag behind the single-flight gate, no store round trip. A periodic
    /// trigger reads it so it does not chain a fresh full-backlog walk onto the
    /// end of every long pass, since "the backlog is non-empty" stays true for
    /// the whole life of one.
    pub fn embed_in_flight(&self) -> bool {
        self.embed_gate.lock().unwrap().running
    }

    /// Schedules a background embedding pass when a worker is wired,
    /// returning whether it was scheduled; callers run an inline pass when
    /// it was not. "Scheduled" is all it reports: the signal is queued, and
    /// whether the pass then runs, coalesces into a running one or finds the
    /// backlog already drained is the worker's business, never the caller's.
    pub fn request_embed(&self) -> bool {
        match &self.embed_tx {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }

    /// Ask the embed worker to pick up what a write just chunked, without
    /// waiting for it. A write never embeds inline: the point of the worker is
    /// that a write returns at the speed of the disk, and a virtual domain -
    /// never watched - would otherwise sit unembedded until the self-heal
    /// tick. With no worker wired this is a no-op, as [`Engine::request_embed`]
    /// already is.
    pub(crate) fn nudge_embed(&self) {
        let _ = self.request_embed();
    }
}

/// What one walk of the backlog did.
#[derive(Default)]
struct Walk {
    embedded: usize,
    skipped: usize,
    /// A batch failed as unavailable or refused and ended the walk.
    paused: bool,
}

/// The pass's summary line, at debug: the worker runs a pass per burst of
/// writes, and the breaker's lines say what an operator needs to know.
fn log_embedded(chunks: usize, skipped: usize, elapsed: Duration) {
    if chunks > 0 || skipped > 0 {
        tracing::debug!(chunks, skipped, elapsed = ?elapsed, "embedded {chunks} chunk(s)");
    }
}

/// What [`Engine::settle_model_snapshots`] does after a start, decided from
/// the snapshot choice alone so the gates are testable without a daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettleAction {
    /// Remove the older snapshots: the pinned one is loaded, the instance is
    /// writable and the folder is Crystalline's own cache.
    Retire,
    /// Older snapshots stay, because the folder is the user's; say so.
    LeaveInUserDir,
    /// Fetch the pinned commit in the background.
    FetchPinned,
    /// Nothing to do.
    Nothing,
}

fn settle_action(choice: &SnapshotChoice, read_only: bool, user_dir: bool) -> SettleAction {
    match choice {
        SnapshotChoice::Pinned { others } if others.is_empty() || read_only => {
            SettleAction::Nothing
        }
        SnapshotChoice::Pinned { .. } if user_dir => SettleAction::LeaveInUserDir,
        SnapshotChoice::Pinned { .. } => SettleAction::Retire,
        SnapshotChoice::Older {
            pinned_differs: false,
            ..
        } => SettleAction::FetchPinned,
        _ => SettleAction::Nothing,
    }
}

/// Whether a write to, or a change found at, the domain-relative `path` can
/// move the domain's Reflection mode: the MANIFEST holds the switch, and an
/// engram under `reflections/` (in any letter case) holds a switch pending.
fn may_move_reflection_mode(path: &str) -> bool {
    names_the_manifest(path) || crystalline_core::reflection::is_under_reflections(path)
}

#[cfg(test)]
mod settle_tests {
    use super::{SettleAction, SnapshotChoice, settle_action};

    fn pinned_with_older() -> SnapshotChoice {
        SnapshotChoice::Pinned {
            others: vec!["1111111111111111111111111111111111111111".into()],
        }
    }

    /// Older snapshots are removed only from Crystalline's own cache on a
    /// writable instance: a `CRYSTALLINE_MODELS_DIR` is never cleaned,
    /// writable or not, and a read-only instance never cleans at all.
    #[test]
    fn older_snapshots_are_retired_only_in_the_default_cache_of_a_writable_instance() {
        assert_eq!(
            settle_action(&pinned_with_older(), false, false),
            SettleAction::Retire
        );
        assert_eq!(
            settle_action(&pinned_with_older(), false, true),
            SettleAction::LeaveInUserDir
        );
        assert_eq!(
            settle_action(&pinned_with_older(), true, true),
            SettleAction::Nothing
        );
        assert_eq!(
            settle_action(&pinned_with_older(), true, false),
            SettleAction::Nothing
        );
        assert_eq!(
            settle_action(&SnapshotChoice::Pinned { others: vec![] }, false, false),
            SettleAction::Nothing
        );
    }

    /// A start on an older snapshot fetches the pinned commit, whatever the
    /// folder or the mode; a start held back by other weights, or with no
    /// snapshot at all, does nothing.
    #[test]
    fn only_a_start_waiting_for_the_pinned_commit_fetches_it() {
        let waiting = SnapshotChoice::Older {
            commit: "1111111111111111111111111111111111111111".into(),
            pinned_differs: false,
        };
        for (read_only, user_dir) in [(false, false), (true, false), (false, true)] {
            assert_eq!(
                settle_action(&waiting, read_only, user_dir),
                SettleAction::FetchPinned
            );
        }
        let differs = SnapshotChoice::Older {
            commit: "1111111111111111111111111111111111111111".into(),
            pinned_differs: true,
        };
        assert_eq!(settle_action(&differs, false, false), SettleAction::Nothing);
        assert_eq!(
            settle_action(&SnapshotChoice::Missing, false, false),
            SettleAction::Nothing
        );
    }
}

#[cfg(test)]
mod job_tests {
    use super::*;
    use crystalline_index::TursoStore;

    /// A provider that is never asked, since the backlog is empty.
    struct Idle;

    #[async_trait::async_trait]
    impl EmbeddingProvider for Idle {
        async fn embed(&self, _: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
            Ok(Vec::new())
        }
        fn model_id(&self) -> &str {
            "idle"
        }
        fn dims(&self) -> usize {
            1
        }
        fn max_input_tokens(&self) -> usize {
            128
        }
    }

    /// A pass is a job once it holds the gate: one that is turned away, or
    /// that has no provider, is none.
    #[tokio::test]
    async fn an_embed_pass_is_measured_only_once_it_has_the_gate() {
        let recording = metrics::testing::record_all(metrics::Options { domains: false });
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            None,
        );
        let jobs = || recording.points("crystalline.job.duration");

        engine.embed_pending().await.unwrap();
        assert!(jobs().is_empty(), "no provider");

        engine.set_provider(Arc::new(Idle));
        let held = EmbedPass::claim(&engine.embed_gate).unwrap();
        engine.embed_pending().await.unwrap();
        assert!(jobs().is_empty(), "turned away");

        drop(held);
        engine.embed_pending().await.unwrap();
        let points = jobs();
        assert_eq!(points.len(), 1, "{points:?}");
        assert_eq!(points[0].tags, [("job", "embed pass".to_string())]);
    }
}
