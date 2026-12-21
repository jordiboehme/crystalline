//! Making this server the Reflection home of a GitHub-connected domain and
//! bringing the Reflection back from its backup branch: the steps an admin
//! starts, on top of the restore gate and its pass
//! (`super::reflection_restore`). The record, the MANIFEST commit and the
//! file work are `crystalline_remote::reflections_takeover` and
//! `crystalline_remote::reflections_restore`.
//!
//! The record is saved before the step it names, so a restart continues where
//! the takeover stood:
//!
//! - `ChangingHome` and `WaitingMerge` belong to the pass here
//!   ([`Engine::reflection_takeover_tick`]). They end when the MANIFEST in
//!   the domain's folder names this server
//!   ([`Engine::decide_reflection_takeover`]).
//! - `Restoring` has the restore's marker on disk, so the gate is closed and
//!   the restore pass runs [`Engine::run_reflection_takeover`].
//! - `BackupHeld` stops this server's backup until an admin chooses. With the
//!   marker still there, the old folder is on its way back.
//!
//! A swap of the folder and an index pass never overlap ([`Takeovers`]).

use std::time::{Duration, Instant};

use crystalline_core::ReflectionSwitch;
use crystalline_core::reflection::ReflectionState;
use crystalline_remote::github::answers_logged_quietly;
use crystalline_remote::provider::ProposalState;
use crystalline_remote::reflections_restore::{self as restore, RestoreOutcome};
use crystalline_remote::reflections_takeover::{self as takeover, HomeChange, Step, Takeover};
use crystalline_remote::state::{DirectRefusal, OriginState};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard};

use super::reflection_restore::RestoreDecision;
use super::*;
use crate::reflection_backup::{BackupCause, RETRY_AFTER, RETRY_MAX};

const MANIFEST_PATH: &str = "MANIFEST.md";

/// How long a waiting step rests between two questions to GitHub.
const ASK_EVERY: Duration = Duration::from_secs(300);

/// How long a swap waits for an index pass that runs.
const SWAP_WAIT: Duration = Duration::from_secs(30);

/// How often a swap a person's save got in the way of is repeated at once.
const SWAP_TRIES: usize = 5;

/// What an admin decides for a backup that is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupChoice {
    /// Restore the Reflection from the backup branch again.
    RestoreAgain,
    /// Keep this server's files: the next backup writes them over the branch
    /// head as it is now.
    KeepHere,
}

/// When a waiting step may ask GitHub again, and its failures in a row.
#[derive(Debug, Clone, Copy)]
struct Ask {
    at: Instant,
    failures: u32,
}

/// A lock of its own for each domain.
type PerDomain<L> = std::sync::Mutex<HashMap<String, Arc<L>>>;

/// What the takeovers keep in memory. All of it can be lost: the records on
/// disk say where each one stands.
#[derive(Default)]
pub(super) struct Takeovers {
    asks: std::sync::Mutex<HashMap<String, Ask>>,
    /// Held by whoever starts, continues, cancels or resolves, so two admins
    /// never open two pull requests.
    steps: PerDomain<tokio::sync::Mutex<()>>,
    /// Held for a read-check-write of a record's step.
    record: std::sync::Mutex<()>,
    /// Read by each index pass of the domain, written by a swap of its
    /// folder: a pass in between would drop the row of a page that is
    /// missing for a moment.
    swaps: PerDomain<tokio::sync::RwLock<()>>,
    /// The domains whose rooms are saved for the last time.
    draining: std::sync::Mutex<HashSet<String>>,
    #[cfg(any(test, feature = "testing"))]
    hold: std::sync::Mutex<Option<Arc<crate::rename::RenameHold>>>,
}

impl Takeovers {
    fn step_lock(&self, domain: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.steps.lock().unwrap();
        locks.entry(domain.to_string()).or_default().clone()
    }

    fn swap_gate(&self, domain: &str) -> Arc<tokio::sync::RwLock<()>> {
        let mut gates = self.swaps.lock().unwrap();
        gates.entry(domain.to_string()).or_default().clone()
    }

    /// Count an index pass into `domain`, or `None` while its Reflection
    /// folder is swapped.
    pub(super) fn try_enter_pass(&self, domain: &str) -> Option<OwnedRwLockReadGuard<()>> {
        self.swap_gate(domain).try_read_owned().ok()
    }

    fn waits(&self, domain: &str, now: Instant) -> bool {
        let asks = self.asks.lock().unwrap();
        asks.get(domain).is_some_and(|ask| now < ask.at)
    }

    fn asked(&self, domain: &str, now: Instant) {
        let ask = Ask {
            at: now + ASK_EVERY,
            failures: 0,
        };
        self.asks.lock().unwrap().insert(domain.to_string(), ask);
    }

    fn failed(&self, domain: &str, now: Instant) {
        let mut asks = self.asks.lock().unwrap();
        let failures = asks.get(domain).map_or(0, |ask| ask.failures);
        let wait = RETRY_AFTER.saturating_mul(1u32 << failures.min(16));
        let ask = Ask {
            at: now + wait.min(RETRY_MAX),
            failures: failures + 1,
        };
        asks.insert(domain.to_string(), ask);
    }

    fn forget(&self, domain: &str) {
        self.asks.lock().unwrap().remove(domain);
    }

    /// The domain `old` is now called `new`.
    pub(super) fn rename(&self, old: &str, new: &str) {
        let mut asks = self.asks.lock().unwrap();
        if let Some(ask) = asks.remove(old) {
            asks.insert(new.to_string(), ask);
        }
    }

    /// Whether the rooms of `domain` are saved for the last time right now.
    pub(super) fn is_draining(&self, domain: &str) -> bool {
        self.draining.lock().unwrap().contains(domain)
    }

    fn drain(&self, domain: &str) -> Draining<'_> {
        self.draining.lock().unwrap().insert(domain.to_string());
        Draining {
            takeovers: self,
            domain: domain.to_string(),
        }
    }
}

/// Ends [`Takeovers::is_draining`] also when the call is dropped half way.
struct Draining<'a> {
    takeovers: &'a Takeovers,
    domain: String,
}

impl Drop for Draining<'_> {
    fn drop(&mut self) {
        let mut draining = self.takeovers.draining.lock().unwrap();
        draining.remove(&self.domain);
    }
}

/// Whether a takeover at `step` still has work to do.
fn is_running(step: &Step) -> bool {
    matches!(
        step,
        Step::ChangingHome | Step::WaitingMerge { .. } | Step::Restoring
    )
}

/// The account a record names, for a step that runs without the admin.
fn admin(by: &str) -> ShareActor {
    if by == OWNER_IDENTITY_NAME {
        ShareActor::Owner
    } else {
        ShareActor::Account(by.to_string())
    }
}

/// The `reflection_home` and the `evolve_home` a MANIFEST names.
fn homes(text: &str) -> (Option<String>, Option<String>) {
    let Ok(engram) = crystalline_core::parse_engram(text) else {
        return (None, None);
    };
    let manifest = crystalline_core::Manifest::from_engram(&engram, text);
    (
        manifest.reflection_home().map(str::to_string),
        manifest.evolve_home().map(str::to_string),
    )
}

/// The MANIFEST `text` with `new_home` as the Reflection home. The evolve
/// home goes along only when it was the same server.
fn move_home(text: &str, new_home: &str) -> std::result::Result<String, RemoteError> {
    let (old_home, evolve_home) = homes(text);
    if old_home.as_deref() == Some(new_home) {
        return Ok(text.to_string());
    }
    let mut out = set_frontmatter_field(text, crystalline_core::REFLECTION_HOME_KEY, new_home);
    if evolve_home.is_some() && evolve_home == old_home {
        out = set_frontmatter_field(&out, crystalline_core::EVOLVE_HOME_KEY, new_home);
    }
    if homes(&out).0.as_deref() != Some(new_home) {
        return Err(RemoteError::Refused(format!(
            "the frontmatter of the MANIFEST.md on GitHub cannot be changed here; set reflection_home to {new_home} there by hand"
        )));
    }
    Ok(out)
}

/// A refusal of the file work or of GitHub's side as one of the engine.
fn as_refusal(e: RemoteError) -> EngineError {
    match e {
        RemoteError::Refused(text) => EngineError::Refused(text),
        RemoteError::NotFastForward { branch } => EngineError::Refused(format!(
            "the branch {branch} on GitHub changes right now, so the new home could not be written to it; this server tries again by itself"
        )),
        e => e.into(),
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

/// The domain's folder must hold its MANIFEST: an empty mount point looks like
/// a domain without a Reflection.
fn require_mounted(domain: &str, root: &Path) -> Result<()> {
    if root.join(MANIFEST_PATH).is_file() {
        return Ok(());
    }
    Err(EngineError::Refused(format!(
        "the folder of '{domain}' at {} holds no MANIFEST.md, perhaps because its disk is not mounted; nothing was changed. Bring the folder back, then this server goes on",
        root.display()
    )))
}

fn no_backup(domain: &str) -> EngineError {
    EngineError::Refused(format!(
        "GitHub holds no backup of the Reflection of '{domain}' (branch {}), so there is nothing to restore; let the old server back up first",
        crystalline_remote::reflections_backup::BACKUP_BRANCH
    ))
}

fn not_connected(domain: &str) -> EngineError {
    EngineError::Refused(format!(
        "'{domain}' is not connected to GitHub with its Reflection switched on, so there is nothing to take over"
    ))
}

impl Engine {
    /// Where the takeover of `domain`'s Reflection stands, and whether one is
    /// offered: `mode` is `take_over` for a home elsewhere or none, `restore`
    /// for the home here, `null` for a domain without GitHub or Reflection;
    /// `refusal` says why it cannot start now. Asks GitHub nothing.
    ///
    /// `step` is `null` with a `last_error` when the record cannot be read.
    pub async fn reflection_takeover_status(&self, domain: &str) -> Result<Value> {
        let entry = self.domain_entry(domain)?;
        let mode = self.takeover_mode(domain, &entry);
        let refusal = match mode {
            Some(_) => self.takeover_allowed(domain).await.err(),
            None => None,
        };
        let mut out = json!({
            "step": "none",
            "mode": mode,
            "refusal": refusal.map(|e| e.to_string()),
            "number": null,
            "url": null,
            "old_home": null,
            "files": 0,
            "set_aside": null,
            "finished_at": null,
            "last_error": null,
            "next_try": null,
        });
        if entry.origin.is_none() {
            return Ok(out);
        }
        let dir = self.origin_state_dir(domain)?;
        let record = match takeover::read(&dir) {
            Ok(Some(record)) => record,
            Ok(None) => return Ok(out),
            Err(e) => {
                out["step"] = Value::Null;
                out["last_error"] = json!(e.to_string());
                return Ok(out);
            }
        };
        let step = match &record.step {
            Step::ChangingHome => "changing_home",
            Step::WaitingMerge { number, url } => {
                out["number"] = json!(number);
                out["url"] = json!(url);
                "waiting_merge"
            }
            Step::Restoring => "restoring",
            Step::Done => "done",
            Step::Declined => "declined",
            Step::BackupHeld { .. } => "backup_held",
        };
        out["step"] = json!(step);
        if is_running(&record.step) {
            // It started already: what keeps it is in `last_error`.
            out["refusal"] = Value::Null;
        }
        out["old_home"] = json!(record.old_home);
        out["files"] = json!(record.files);
        out["set_aside"] = json!(
            record
                .set_aside
                .as_deref()
                .map(|name| restore::set_aside_path(&dir, name))
                .filter(|path| path.is_dir())
                .map(|path| path.display().to_string())
        );
        if record.step == Step::Done {
            out["finished_at"] = json!(restore::finished_at(&dir));
        }
        let progress = self.reflection_restore_progress(domain);
        out["last_error"] = progress["last_error"].clone();
        out["next_try"] = match record.step {
            Step::ChangingHome | Step::WaitingMerge { .. } => self.next_takeover_ask(domain),
            _ => progress["next_try"].clone(),
        };
        Ok(out)
    }

    fn next_takeover_ask(&self, domain: &str) -> Value {
        let now = Instant::now();
        let asks = self.takeovers.asks.lock().unwrap();
        let wait = asks
            .get(domain)
            .and_then(|ask| ask.at.checked_duration_since(now))
            .and_then(|wait| i64::try_from(wait.as_secs()).ok());
        json!(wait.map(|secs| (time::now() + time::saturating_seconds(secs)).rfc3339_secs_z()))
    }

    /// [`Engine::reflection_takeover_status`] with what a start would do: the
    /// backup is downloaded and compared with the folder here, and nothing is
    /// written. What refuses a start refuses this too.
    ///
    /// The paths are the ones below the Reflection folder. `direct` says that
    /// the new home goes onto the connected branch without a pull request,
    /// unless the branch refuses it.
    pub async fn reflection_takeover_preview(&self, domain: &str) -> Result<Value> {
        let entry = self.domain_entry(domain)?;
        let Some(mode) = self.takeover_mode(domain, &entry) else {
            return Err(not_connected(domain));
        };
        self.takeover_allowed(domain).await?;
        let new_home = self.takeover_address()?;
        let provider = self.resolve_origin_provider()?;
        let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
        let (home, evolve_home) = homes(
            &answers_logged_quietly(takeover::manifest_text(provider.as_ref(), &spec))
                .await
                .map_err(as_refusal)?,
        );
        let (fetched, made_at) =
            answers_logged_quietly(restore::fetch_dated(provider.as_ref(), &spec))
                .await
                .map_err(as_refusal)?;
        if fetched.is_empty() {
            return Err(no_backup(domain));
        }
        let mut diff = restore::difference(&spec, &root, &fetched).map_err(as_refusal)?;
        if mode == "restore" {
            let held = self.held_in_reflection(domain, &spec, &root).await?;
            diff.only_here.retain(|path| !held.contains(path));
            diff.differs.retain(|path| !held.contains(path));
        }
        let direct = crystalline_core::sharing_at(&root) == crystalline_core::Sharing::Direct
            && OriginState::load(&dir)?.is_none_or(|state| state.direct_refused.is_empty());
        let mut out = self.reflection_takeover_status(domain).await?;
        out["evolve_moves"] =
            json!(mode == "take_over" && evolve_home.is_some() && evolve_home == home);
        out["home"] = json!(home);
        out["new_home"] = json!(new_home);
        out["evolve_home"] = json!(evolve_home);
        out["backup_at"] = json!(made_at.map(|at| at.rfc3339_secs_z()));
        out["files"] = json!(diff.files);
        out["only_here"] = json!(diff.only_here);
        out["differs"] = json!(diff.differs);
        out["too_large"] = json!(diff.too_large);
        out["direct"] = json!(direct);
        Ok(out)
    }

    /// Start: change the home and restore, or only restore when the home is
    /// here. `actor` is the admin as a share sees them, `by` their account.
    /// Answers the status. A step that fails is in it, and the daemon goes on
    /// with it; an error here means that nothing was started. While one runs,
    /// also one another admin starts right now, the answer is its status.
    pub async fn start_reflection_takeover(
        &self,
        domain: &str,
        actor: ShareActor,
        by: &str,
    ) -> Result<Value> {
        let lock = self.takeovers.step_lock(domain);
        let Ok(_guard) = lock.try_lock() else {
            drop(lock.lock().await);
            return self.reflection_takeover_status(domain).await;
        };
        let entry = self.domain_entry(domain)?;
        let Some(mode) = self.takeover_mode(domain, &entry) else {
            return Err(not_connected(domain));
        };
        let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
        // One that cannot be read is written over, which is the way out.
        let before = takeover::read(&dir).ok().flatten();
        if before.as_ref().is_some_and(|r| is_running(&r.step)) {
            return self.reflection_takeover_status(domain).await;
        }
        self.takeover_allowed(domain).await?;
        let new_home = self.takeover_address()?;
        require_mounted(domain, &root)?;
        let provider = self.resolve_origin_provider()?;
        let fetched = answers_logged_quietly(restore::fetch(provider.as_ref(), &spec))
            .await
            .map_err(as_refusal)?;
        if fetched.is_empty() {
            return Err(no_backup(domain));
        }
        let mut record = Takeover {
            v: takeover::TAKEOVER_VERSION,
            step: Step::Restoring,
            old_home: Some(new_home.clone()),
            new_home: new_home.clone(),
            by: by.to_string(),
            started_at: time::now().rfc3339_secs_z(),
            branch: None,
            set_aside: None,
            commit: None,
            files: 0,
        };
        tracing::info!(domain = %domain, by = %by, mode, "reflection takeover: started for {domain}");
        if mode == "restore" {
            self.restore_for_takeover(domain, record).await?;
            return self.reflection_takeover_status(domain).await;
        }
        let text = answers_logged_quietly(takeover::manifest_text(provider.as_ref(), &spec))
            .await
            .map_err(as_refusal)?;
        record.old_home = homes(&text)
            .0
            .filter(|home| *home != new_home)
            .or_else(|| crystalline_core::reflection_home_at(&root));
        record.step = Step::ChangingHome;
        record.branch = Some(takeover::takeover_branch(domain));
        takeover::save(&dir, &record)?;
        self.expect_restore_decision(domain);
        self.takeovers.forget(domain);
        let now = Instant::now();
        let changed = self.change_reflection_home(domain, &actor).await;
        self.settle_takeover_step(domain, &changed, now);
        self.reflection_takeover_status(domain).await
    }

    /// End a takeover whose new home is not on the connected branch yet: the
    /// pull request is closed, and nothing has changed. Later there is only
    /// the way back of a running restore
    /// ([`Engine::skip_reflection_restore`]).
    pub async fn cancel_reflection_takeover(&self, domain: &str) -> Result<Value> {
        let lock = self.takeovers.step_lock(domain);
        let _guard = lock.lock().await;
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        self.refuse_read_only_flag(domain, &crate::scope::Scope::Unrestricted)
            .await?;
        let entry = self.domain_entry(domain)?;
        if entry.origin.is_none() {
            return Err(not_connected(domain));
        }
        let (spec, _, dir) = self.origin_spec_for_domain(domain)?;
        let nothing_waits = || {
            EngineError::Refused(format!(
                "no takeover of the Reflection of '{domain}' waits, so there is nothing to cancel"
            ))
        };
        let landed = || {
            EngineError::Refused(format!(
                "the new home of the Reflection of '{domain}' is on GitHub already, so it cannot be cancelled; the restore runs next and can be stopped"
            ))
        };
        let record = takeover::read(&dir)
            .map_err(as_refusal)?
            .ok_or_else(nothing_waits)?;
        let (provider, _) = self
            .resolve_share_provider(&admin(&record.by), &spec.repo)
            .await?;
        let provider = provider.as_ref();
        let number = match &record.step {
            Step::WaitingMerge { number, .. } => Some(*number),
            Step::ChangingHome => {
                let text = takeover::manifest_text(provider, &spec)
                    .await
                    .map_err(as_refusal)?;
                if homes(&text).0.as_deref() == Some(record.new_home.as_str()) {
                    return Err(landed());
                }
                let branch = record.branch.as_deref().unwrap_or_default();
                takeover::note_branch(provider, &spec, &dir, branch).await?;
                match takeover::open_proposal(provider, &spec, branch).await? {
                    Some(HomeChange::Proposed { number, .. }) => Some(number),
                    _ => None,
                }
            }
            _ => return Err(nothing_waits()),
        };
        if let Some(number) = number {
            if provider.proposal_state(&spec, number).await? == ProposalState::Open {
                provider.close_proposal(&spec, number).await?;
            }
            if provider.proposal_state(&spec, number).await? == ProposalState::Merged {
                return Err(landed());
            }
        }
        self.end_takeover_unchanged(domain, &dir, &record)?;
        if let Err(e) = takeover::retire_branches(provider, &spec, &dir).await {
            tracing::debug!(domain = %domain, "reflection takeover: the branch stays for now: {e}");
        }
        self.reflection_takeover_status(domain).await
    }

    /// Settle a backup that is held ([`Step::BackupHeld`]) the way an admin
    /// chose. Answers the status.
    pub async fn resolve_reflection_backup(
        &self,
        domain: &str,
        choice: BackupChoice,
    ) -> Result<Value> {
        let lock = self.takeovers.step_lock(domain);
        let _guard = lock.lock().await;
        let entry = self.domain_entry(domain)?;
        if self.takeover_mode(domain, &entry).is_none() {
            return Err(not_connected(domain));
        }
        let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
        let held = takeover::read(&dir)
            .map_err(as_refusal)?
            .filter(|r| matches!(r.step, Step::BackupHeld { .. }))
            .ok_or_else(|| {
                EngineError::Refused(format!(
                    "the backup of the Reflection of '{domain}' is not held, so there is nothing to choose"
                ))
            })?;
        self.takeover_allowed(domain).await?;
        let provider = self.resolve_origin_provider()?;
        match choice {
            BackupChoice::RestoreAgain => {
                require_mounted(domain, &root)?;
                let fetched = answers_logged_quietly(restore::fetch(provider.as_ref(), &spec))
                    .await
                    .map_err(as_refusal)?;
                if fetched.is_empty() {
                    return Err(no_backup(domain));
                }
                // This server is the home by now, and a new run keeps a copy
                // of its own.
                let record = Takeover {
                    step: Step::Restoring,
                    old_home: Some(held.new_home.clone()),
                    started_at: time::now().rfc3339_secs_z(),
                    set_aside: None,
                    commit: None,
                    files: 0,
                    ..held
                };
                self.restore_for_takeover(domain, record).await?;
            }
            BackupChoice::KeepHere => {
                let origin = self.origin_lock(domain);
                let _origin = origin.lock().await;
                let head = provider
                    .branch_ref(&spec, crystalline_remote::reflections_backup::BACKUP_BRANCH)
                    .await?;
                if let Some(head) = head {
                    crystalline_remote::reflections_backup::accept_head(&dir, &head)?;
                }
                takeover::save(
                    &dir,
                    &Takeover {
                        step: Step::Done,
                        ..held
                    },
                )?;
                self.backup_marks.clear(domain);
                self.mark_reflection_dirty(domain, BackupCause::Settled);
                tracing::info!(
                    domain = %domain,
                    "reflection takeover: this server's files of {domain} go to the backup branch over the head another server left there"
                );
            }
        }
        self.reflection_takeover_status(domain).await
    }

    /// `take_over` or `restore`, or `None` when neither is offered.
    fn takeover_mode(&self, domain: &str, entry: &DomainEntry) -> Option<&'static str> {
        if entry.origin.is_none()
            || entry.is_virtual()
            || self.reflection_switch(domain) == ReflectionSwitch::Off
        {
            return None;
        }
        Some(if self.names_this_instance_home(domain) {
            "restore"
        } else {
            "take_over"
        })
    }

    /// This server's address as a home.
    fn takeover_address(&self) -> Result<String> {
        self.own_public_url()
            .filter(|url| crystalline_core::validate_reflection_home(url).is_ok())
            .ok_or_else(|| {
                EngineError::Refused(
                    "this server has no public address other servers know it by; set service.public_url, then try again".to_string(),
                )
            })
    }

    /// Why no takeover or restore may start on `domain` now, or nothing. Asks
    /// GitHub nothing.
    async fn takeover_allowed(&self, domain: &str) -> Result<()> {
        let refused = |text: String| Err(EngineError::Refused(text));
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        if self.is_renaming(domain) {
            return refused(format!(
                "'{domain}' is being renamed; try again once that is done"
            ));
        }
        self.refuse_read_only_flag(domain, &crate::scope::Scope::Unrestricted)
            .await?;
        if !self.config.read().unwrap().github_enabled() {
            return Err(RemoteError::NotEnabled.into());
        }
        self.resolve_origin_provider()?;
        self.takeover_address()?;
        let another = |label: Option<String>| {
            let host = label.unwrap_or_else(|| "another instance".to_string());
            refused(format!(
                "'{domain}' is served by {host} right now; do this there"
            ))
        };
        match self.reflection_state_before_restore(domain, false).await? {
            ReflectionState::HostedElsewhere { label } => return another(label),
            ReflectionState::Pending { engrams } => {
                return refused(format!(
                    "the Reflection folder of '{domain}' still holds engrams; move them out first: {}",
                    engrams.join(", ")
                ));
            }
            _ => {}
        }
        if let Some(label) = self.confirm_reflection_host(domain).await? {
            return another(Some(label));
        }
        if self.host_move_unresolved(domain).await {
            return refused(format!(
                "'{domain}' moved to this server and some of its files are still missing here; copy the folder over and sync, then try again"
            ));
        }
        let dir = self.origin_state_dir(domain)?;
        let conflicts = OriginState::load(&dir)?.map_or(Vec::new(), |state| state.conflicts);
        if !conflicts.is_empty() {
            let paths: Vec<&str> = conflicts.iter().map(|c| c.path.as_str()).collect();
            return refused(format!(
                "'{domain}' has open sync conflicts; resolve them first: {}",
                paths.join(", ")
            ));
        }
        // With a record that cannot be read a new start is the way out.
        if restore::is_pending(&dir) && self.names_this_instance_home(domain) {
            match takeover::read(&dir) {
                Ok(Some(r)) if matches!(r.step, Step::BackupHeld { .. }) => {
                    return refused(format!(
                        "the old Reflection folder of '{domain}' is being put back; try again once that is done"
                    ));
                }
                Ok(None) => {
                    return refused(format!(
                        "the Reflection of '{domain}' is being restored from GitHub already"
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The restore question of `domain` is open again.
    fn expect_restore_decision(&self, domain: &str) {
        self.restore_settled.lock().unwrap().remove(domain);
        self.restore_idle.lock().unwrap().remove(domain);
        self.restore_errors.lock().unwrap().remove(domain);
        self.restore_failures.succeeded(domain);
        self.restore_marks.clear(domain);
    }

    /// Save `record`, whose step is [`Step::Restoring`], close the gate and
    /// restore. A restore that fails is left to the restore pass.
    async fn restore_for_takeover(&self, domain: &str, mut record: Takeover) -> Result<()> {
        let lock = self.origin_lock(domain);
        let _guard = lock.lock().await;
        let dir = self.origin_state_dir(domain)?;
        record.set_aside = Some(restore::set_aside_name());
        self.expect_restore_decision(domain);
        takeover::save(&dir, &record)?;
        restore::begin(&dir)?;
        let now = Instant::now();
        self.restore_marks.mark(domain, BackupCause::Settled, now);
        let provider = self.resolve_origin_provider()?;
        let attempt = self.run_reflection_restore(domain, provider.as_ref()).await;
        self.settle_restore_attempt(domain, &attempt, now);
        Ok(())
    }

    /// Save `next` when the record still stands at `from`, and say whether it
    /// did: the pass, an admin and a gate can see the same step at once.
    fn move_takeover_step(&self, dir: &Path, from: &Step, next: &Takeover) -> Result<bool> {
        let _record = self.takeovers.record.lock().unwrap();
        let stands = takeover::read(dir)
            .map_err(as_refusal)?
            .is_some_and(|r| r.step == *from && r.started_at == next.started_at);
        if stands {
            takeover::save(dir, next)?;
        }
        Ok(stands)
    }

    /// The takeover's part of [`Engine::decide_reflection_restore`], before
    /// every other rule: the folder of a takeover holds files, and they are
    /// replaced all the same. `None` leaves the question to the other rules.
    pub(super) async fn decide_reflection_takeover(
        &self,
        domain: &str,
        dir: &Path,
    ) -> Result<Option<RestoreDecision>> {
        let Ok(Some(record)) = takeover::read(dir) else {
            return Ok(None);
        };
        let pending = restore::is_pending(dir);
        match &record.step {
            Step::ChangingHome | Step::WaitingMerge { .. } => {}
            Step::Restoring if pending => return Ok(Some(RestoreDecision::Due)),
            Step::Restoring => {}
            _ => return Ok(None),
        }
        if !self.restore_possible_in_principle() || !self.restore_runs_here(domain).await? {
            return Ok(Some(RestoreDecision::NotHome));
        }
        let next = Takeover {
            step: Step::Restoring,
            ..record.clone()
        };
        if self.move_takeover_step(dir, &record.step, &next)? {
            restore::begin(dir)?;
        }
        Ok(Some(if restore::is_pending(dir) {
            RestoreDecision::Due
        } else {
            RestoreDecision::NotHome
        }))
    }

    /// Whether a takeover waits for the home or for its restore, so the
    /// restore question is open although an earlier restore finished.
    pub(super) fn reflection_takeover_runs(&self, dir: &Path) -> bool {
        matches!(takeover::read(dir), Ok(Some(r)) if is_running(&r.step))
    }

    /// Whether the folder work of a takeover goes on where an ordinary restore
    /// waits: a half replaced folder can look like one that holds engrams on a
    /// new index (its old files are in the copy), and an old folder goes back
    /// whatever home the MANIFEST names by now.
    pub(super) async fn takeover_goes_on(&self, domain: &str) -> Result<bool> {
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
    pub(super) async fn run_reflection_takeover(
        &self,
        domain: &str,
        provider: &dyn Provider,
    ) -> Result<Option<RestoreOutcome>> {
        let dir = self.origin_state_dir(domain)?;
        // Not an ordinary restore: the folder may be half replaced.
        let Some(record) = takeover::read(&dir).map_err(as_refusal)? else {
            return Ok(None);
        };
        match record.step {
            Step::BackupHeld { .. } => {
                self.put_old_reflection_back(domain, &record).await?;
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
        record.step = Step::Restoring;
        record.commit = fetched.commit().map(str::to_string);
        takeover::save(&dir, &record)?;

        // The rooms' last save is the one write the closed gate lets
        // through, so what somebody typed is in the copy.
        {
            let _draining = self.takeovers.drain(domain);
            self.end_reflection_rooms(domain, "internal").await;
        }
        // Only a home of its own holds pages the backup lacks on purpose.
        let keep = if record.old_home.as_deref() == Some(record.new_home.as_str()) {
            self.held_in_reflection(domain, &spec, &root).await?
        } else {
            BTreeSet::new()
        };

        let gate = self.close_swap_gate(domain).await?;
        let (at, state, copy) = (root.clone(), dir.clone(), name.clone());
        let gate = on_folder(gate, move || {
            restore::set_aside(&at, &state, &copy).map_err(as_refusal)
        })
        .await?;
        self.take_swap_hold().await;
        let backup = Arc::new(fetched);
        let (from, to, at, state) = (backup.clone(), spec.clone(), root.clone(), dir.clone());
        let gate = on_folder(gate, move || {
            repeated(|| restore::replace(&to, &at, &state, &name, &from, &keep))
        })
        .await?;
        drop(gate);
        self.sync(Some(domain)).await?;

        // Before the marker goes: a record that still said `Restoring` then
        // would start over.
        record.step = Step::Done;
        record.files = backup.files();
        takeover::save(&dir, &record)?;
        let finished =
            self.finish_reflection_restore(domain, &spec, &root, &dir, (*backup).clone());
        if finished.is_err() {
            record.step = Step::Restoring;
            takeover::save(&dir, &record)?;
        }
        let finished = finished?;
        // The gate took the mark away while it was closed.
        self.mark_reflection_dirty(domain, BackupCause::Settled);
        Ok(finished)
    }

    /// The way back out of a takeover's restore, under the domain's origin
    /// lock: the old folder again, and no backup until an admin decides what
    /// happens to the branch. The choice is recorded first, so a restart goes
    /// on with it.
    pub(super) async fn stop_reflection_takeover(&self, domain: &str) -> Result<bool> {
        let dir = self.origin_state_dir(domain)?;
        let Some(mut record) = takeover::read(&dir).map_err(as_refusal)? else {
            return Ok(false);
        };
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
        self.put_old_reflection_back(domain, &record).await?;
        Ok(true)
    }

    /// Give the domain its set-aside folder again and open the gate.
    async fn put_old_reflection_back(&self, domain: &str, record: &Takeover) -> Result<()> {
        let (_, root, dir) = self.origin_spec_for_domain(domain)?;
        if let Some(name) = record.set_aside.clone() {
            require_mounted(domain, &root)?;
            let gate = self.close_swap_gate(domain).await?;
            let state = dir.clone();
            let gate = on_folder(gate, move || {
                repeated(|| restore::put_back(&root, &state, &name))
            })
            .await?;
            drop(gate);
            self.sync(Some(domain)).await?;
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
        tokio::time::timeout(SWAP_WAIT, self.takeovers.swap_gate(domain).write_owned())
            .await
            .map_err(|_| {
                EngineError::Refused(format!(
                    "the index of '{domain}' is being updated, so its Reflection was not replaced yet; this server tries again by itself"
                ))
            })
    }

    /// The files of `domain`'s Reflection the source rules keep off the
    /// backup branch, by their paths below the folder.
    async fn held_in_reflection(
        &self,
        domain: &str,
        spec: &OriginSpec,
        root: &Path,
    ) -> Result<BTreeSet<String>> {
        let files = crystalline_remote::reflections_backup::collect_backup(spec, root)?;
        Ok(self.held_from_backup(domain, spec, &files).await?.1)
    }

    /// Write this server into the MANIFEST on GitHub, and pull it when it is
    /// on the connected branch at once. Repeated after a failure with the
    /// same branch name, which finds what an earlier call did.
    async fn change_reflection_home(&self, domain: &str, actor: &ShareActor) -> Result<()> {
        let entry = self.domain_entry(domain)?;
        {
            let lock = self.origin_lock(domain);
            let _guard = lock.lock().await;
            let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
            let Some(record) = takeover::read(&dir)
                .map_err(as_refusal)?
                .filter(|r| r.step == Step::ChangingHome)
            else {
                return Ok(());
            };
            let (provider, login) = self.resolve_share_provider(actor, &spec.repo).await?;
            let state = OriginState::load(&dir)?;
            let refused = state
                .as_ref()
                .is_some_and(|s| s.direct_refusal_for(login.as_deref()).is_some());
            let direct = crystalline_core::sharing_at(&root) == crystalline_core::Sharing::Direct
                && !refused;
            let branch = record.branch.clone().unwrap_or_default();
            let new_home = record.new_home.clone();
            let edit = move |text: &str| move_home(text, &new_home);
            let change = answers_logged_quietly(takeover::change_home(
                provider.as_ref(),
                &spec,
                domain,
                &branch,
                direct,
                &edit,
            ))
            .await
            .map_err(as_refusal)?;
            if let HomeChange::Proposed { number, url, .. } = change {
                if direct && let Some(mut state) = state {
                    // As a share remembers it, so the next one spares the try.
                    state.record_direct_refusal(DirectRefusal {
                        login,
                        branch: spec.branch.clone(),
                        message: "The branch takes changes by pull request only.".to_string(),
                        refused_at: time::now(),
                    });
                    if let Err(e) = state.save(&dir) {
                        tracing::warn!(
                            "the refused direct commit on {} could not be remembered: {e}",
                            spec.branch
                        );
                    }
                }
                takeover::note_branch(provider.as_ref(), &spec, &dir, &branch).await?;
                let next = Takeover {
                    step: Step::WaitingMerge { number, url },
                    ..record.clone()
                };
                self.move_takeover_step(&dir, &record.step, &next)?;
                return Ok(());
            }
        }
        self.pull_new_home(domain, &entry).await
    }

    /// Pull the MANIFEST that names this server, which starts the restore. An
    /// error says why the home is still not here.
    async fn pull_new_home(&self, domain: &str, entry: &DomainEntry) -> Result<()> {
        self.origin_update_one(domain, entry).await?;
        if self.names_this_instance_home(domain) {
            let dir = self.origin_state_dir(domain)?;
            // An earlier pull may have brought it.
            if self.reflection_takeover_runs(&dir) && !restore::is_pending(&dir) {
                self.reflection_restore_after_change(domain, false).await;
            }
            return Ok(());
        }
        let dir = self.origin_state_dir(domain)?;
        let conflict = OriginState::load(&dir)?.is_some_and(|state| {
            state
                .conflicts
                .iter()
                .any(|c| c.path.eq_ignore_ascii_case(MANIFEST_PATH))
        });
        Err(EngineError::Refused(if conflict {
            format!(
                "MANIFEST.md of '{domain}' has a sync conflict; resolve it with this server as the reflection_home, then the takeover goes on"
            )
        } else {
            format!(
                "the new home is on GitHub, but MANIFEST.md of '{domain}' here still names another one; take over the text from GitHub, then the takeover goes on"
            )
        }))
    }

    /// Ask what became of the pull request.
    async fn ask_takeover_proposal(
        &self,
        domain: &str,
        record: &Takeover,
        number: u64,
    ) -> Result<()> {
        let provider = self.resolve_origin_provider()?;
        let (spec, _, dir) = self.origin_spec_for_domain(domain)?;
        let state = answers_logged_quietly(provider.proposal_state(&spec, number)).await?;
        match state {
            ProposalState::Open => Ok(()),
            ProposalState::Merged => {
                self.pull_new_home(domain, &self.domain_entry(domain)?)
                    .await?;
                self.tidy_takeover_branches(domain, &dir).await;
                Ok(())
            }
            ProposalState::Declined => {
                self.end_takeover_unchanged(domain, &dir, record)?;
                tracing::info!(
                    domain = %domain,
                    "reflection takeover: pull request #{number} was closed without a merge, so the home of {domain} stays as it was"
                );
                self.tidy_takeover_branches(domain, &dir).await;
                Ok(())
            }
        }
    }

    /// The change never reached the connected branch.
    fn end_takeover_unchanged(&self, domain: &str, dir: &Path, record: &Takeover) -> Result<()> {
        let next = Takeover {
            step: Step::Declined,
            ..record.clone()
        };
        if !self.move_takeover_step(dir, &record.step, &next)? {
            return Err(EngineError::Conflict(format!(
                "the takeover of '{domain}' went on meanwhile; look at it again"
            )));
        }
        self.takeovers.forget(domain);
        self.restore_errors.lock().unwrap().remove(domain);
        self.restore_failures.succeeded(domain);
        Ok(())
    }

    /// Book what one attempt at a waiting step did, and say whether GitHub's
    /// rate limit ends the pass.
    fn settle_takeover_step(&self, domain: &str, attempt: &Result<()>, now: Instant) -> bool {
        let Err(e) = attempt else {
            self.takeovers.asked(domain, now);
            return false;
        };
        self.takeovers.failed(domain, now);
        if let EngineError::Remote(RemoteError::RateLimited { reset, .. }) = e {
            let until = reset.unwrap_or_else(|| time::now() + time::hours(1));
            self.origin_poller.set_rate_limited_until(Some(until));
        }
        self.restore_errors
            .lock()
            .unwrap()
            .insert(domain.to_string(), e.to_string());
        self.restore_failures
            .failed(domain, &crate::failure_watch::job_error(e), now);
        matches!(e, EngineError::Remote(RemoteError::RateLimited { .. }))
    }

    /// The takeovers' part of the restore pass: try a home change again, ask
    /// about a pull request, delete the branch of one that ended. Each domain
    /// at most every [`ASK_EVERY`], and only one that waits for GitHub.
    pub(super) async fn reflection_takeover_tick(&self, now: Instant) {
        for (domain, entry) in self.registered_domain_entries() {
            if entry.origin.is_none() || self.takeovers.waits(&domain, now) {
                continue;
            }
            let Ok(dir) = self.origin_state_dir(&domain) else {
                continue;
            };
            let lock = self.takeovers.step_lock(&domain);
            // Somebody works on it right now.
            let Ok(_guard) = lock.try_lock() else {
                continue;
            };
            let record = takeover::read(&dir).ok().flatten();
            let attempt = match record.as_ref().map(|r| (r, &r.step)) {
                Some((record, Step::ChangingHome)) => {
                    self.restore_errors.lock().unwrap().remove(&domain);
                    self.change_reflection_home(&domain, &admin(&record.by))
                        .await
                }
                Some((record, Step::WaitingMerge { number, .. })) => {
                    self.restore_errors.lock().unwrap().remove(&domain);
                    self.ask_takeover_proposal(&domain, record, *number).await
                }
                _ if takeover::has_branches(&dir) => {
                    self.tidy_takeover_branches(&domain, &dir).await;
                    Ok(())
                }
                _ => continue,
            };
            if self.settle_takeover_step(&domain, &attempt, now) {
                break;
            }
        }
    }

    /// Delete the branches of ended takeovers. A failure waits for the next
    /// pass and is nobody's problem.
    async fn tidy_takeover_branches(&self, domain: &str, dir: &Path) {
        let (Ok(provider), Ok((spec, _, _))) = (
            self.resolve_origin_provider(),
            self.origin_spec_for_domain(domain),
        ) else {
            return;
        };
        let retired =
            answers_logged_quietly(takeover::retire_branches(provider.as_ref(), &spec, dir)).await;
        if let Err(e) = retired {
            tracing::debug!(domain = %domain, "reflection takeover: a branch stays for now: {e}");
        }
    }

    /// Whether the backup of `domain` waits for an admin's choice.
    pub(super) fn reflection_backup_waits(&self, dir: &Path) -> bool {
        matches!(
            takeover::read(dir),
            Ok(Some(Takeover {
                step: Step::BackupHeld { .. },
                ..
            }))
        )
    }

    /// The backup found files of another server on the branch: hold it for an
    /// admin. An error leaves the backup to try again and find the same.
    pub(super) fn hold_reflection_backup(
        &self,
        domain: &str,
        dir: &Path,
        head: &str,
    ) -> Result<()> {
        let Some(record) = takeover::read(dir).map_err(as_refusal)? else {
            return Ok(());
        };
        let next = Takeover {
            step: Step::BackupHeld {
                head: head.to_string(),
            },
            ..record
        };
        takeover::save(dir, &next)?;
        tracing::warn!(
            domain = %domain,
            head = %head,
            "reflection backup: another server wrote the Reflection of {domain} to the backup branch, so nothing was written over it; an admin decides in the settings of the domain whether to restore again or to keep this server's copy"
        );
        Ok(())
    }

    /// `domain` was unregistered: its record goes, and the copies of its old
    /// folders stay on disk. After a restore that runs, which still writes
    /// the record.
    pub(super) async fn drop_reflection_takeover(&self, domain: &str) {
        let lock = self.origin_lock(domain);
        let _guard = lock.lock().await;
        self.takeovers.forget(domain);
        let removed = self
            .origin_state_dir(domain)
            .and_then(|dir| takeover::remove(&dir).map_err(Into::into));
        if let Err(e) = removed {
            tracing::warn!(
                domain = %domain,
                "the record of the Reflection takeover of the removed domain {domain} could not be removed: {e}"
            );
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

    /// The text of a share's refusal would send the admin to the wrong place.
    #[test]
    fn a_branch_that_moves_has_a_sentence_of_the_takeover() {
        let branch = "main".to_string();
        let said = as_refusal(RemoteError::NotFastForward { branch }).to_string();
        assert!(said.contains("the new home could not be written"), "{said}");
        assert!(!said.contains("share"), "{said}");
    }
}
