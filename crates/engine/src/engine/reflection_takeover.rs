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
//! - `ChangingHome`, `SendingHome`, `WaitingMerge` and `HomeLanded` belong to
//!   the pass here ([`Engine::reflection_takeover_tick`]). They end when the MANIFEST in
//!   the domain's folder names this server
//!   ([`Engine::decide_reflection_takeover`]).
//!   They end as `Superseded` when the connected branch names another home.
//! - `Restoring` has the restore's marker on disk, so the gate is closed and
//!   the restore pass runs [`Engine::run_reflection_takeover`].
//! - `BackupHeld` stops this server's backup until an admin chooses. With the
//!   marker still there, the old folder is on its way back.
//!
//! The pass asks before every write whether it still may
//! ([`Engine::takeover_may_work`]), and the status says why when it may not.
//!
//! A move of the evolve home alone takes the same steps up to the merge, with
//! a record, a wait and an error of its own: [`HomeKey`] says which home moves,
//! and [`evolve`] has the start, the status and the end of such a move.
//!
//! A swap of the folder and an index pass never overlap ([`Takeovers`]); the
//! file work is in [`swap`].

use std::time::{Duration, Instant};

use crystalline_core::ReflectionSwitch;
use crystalline_core::reflection::ReflectionState;
use crystalline_remote::github::answers_logged_quietly;
use crystalline_remote::provider::ProposalState;
use crystalline_remote::reflections_restore::{self as restore, RestoreOutcome};
use crystalline_remote::reflections_takeover::{
    self as takeover, HomeChange, HomeKey, Step, Takeover,
};
use crystalline_remote::state::{DirectRefusal, OriginState};
use tokio::sync::{OwnedMutexGuard, OwnedRwLockReadGuard, OwnedRwLockWriteGuard};
use tracing::Instrument;

use super::reflection_restore::RestoreDecision;
use super::*;
use crate::reflection_backup::{BackupCause, RETRY_AFTER, RETRY_MAX};

mod evolve;
mod swap;

const MANIFEST_PATH: &str = "MANIFEST.md";

/// How long a waiting step rests between two questions to GitHub.
const ASK_EVERY: Duration = Duration::from_secs(300);

/// How long a swap waits for an index pass that runs.
const SWAP_WAIT: Duration = Duration::from_secs(30);

/// How long the end of a move of the evolve home waits for GitHub to close a
/// pull request nobody needs any more.
const CLOSE_WAIT: Duration = Duration::from_secs(30);

/// How often a caller who waits for another step looks whether the record
/// answers it already.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// Whether a pull request of ours, whose number the record does not hold, may
/// be open while the new home is on GitHub already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SparePullRequest {
    /// Its answer may be lost, so GitHub is asked.
    MayBeOpen,
    /// There is none, so there is nothing to ask.
    None,
}

/// Remember `branch`, so a later pass deletes it, and log a failure. Answers
/// `false` only when GitHub says that there is no such branch.
async fn note_own_branch(
    domain: &str,
    key: HomeKey,
    provider: &dyn Provider,
    spec: &OriginSpec,
    dir: &Path,
    branch: &str,
) -> bool {
    takeover::note_branch(provider, spec, dir, branch)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(
                domain = %domain,
                "{}: the branch {branch} may stay on GitHub, because GitHub did not say what it holds: {e}",
                log_name(key)
            );
            true
        })
}

/// What an admin decides for a backup that is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupChoice {
    /// Restore the Reflection from the backup branch again.
    RestoreAgain,
    /// Keep this server's files: the next backup writes them over the branch
    /// head as it is now.
    KeepHere,
}

/// What a start does, as [`Engine::reflection_takeover_preview`] names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeoverMode {
    /// Make this server the home, then restore.
    TakeOver,
    /// Only restore, because this server is the home.
    Restore,
}

impl TakeoverMode {
    fn name(self) -> &'static str {
        match self {
            TakeoverMode::TakeOver => "take_over",
            TakeoverMode::Restore => "restore",
        }
    }
}

/// What the preview said when the admin confirmed a start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedTakeover {
    /// What the start does.
    pub mode: TakeoverMode,
    /// The home the MANIFEST on GitHub named, `None` for no home.
    pub home: Option<String>,
}

/// A takeover or restore whose record is saved, with what is left to do and
/// the locks it keeps until that is done.
struct Begun {
    left: Left,
    _step: OwnedMutexGuard<()>,
    /// For a restore, the origin lock its record was saved under: neither a
    /// pull nor the restore pass comes in between.
    _origin: Option<OwnedMutexGuard<()>>,
}

enum Left {
    /// Send the change of this home to GitHub as this admin.
    SendHome(HomeKey, ShareActor),
    /// Replace the Reflection folder with the backup.
    Restore,
}

/// When a waiting step may ask GitHub again, and its failures in a row.
#[derive(Debug, Clone, Copy)]
struct Ask {
    at: Instant,
    failures: u32,
}

/// A lock of its own for each domain.
type PerDomain<L> = std::sync::Mutex<HashMap<String, Arc<L>>>;

/// What the takeovers and the moves of the evolve home keep in memory. All of
/// it can be lost: the records on disk say where each one stands.
#[derive(Default)]
pub(super) struct Takeovers {
    asks: std::sync::Mutex<HashMap<(String, HomeKey), Ask>>,
    /// The error of the last failed step of a move of the evolve home, by
    /// domain. A takeover's is in `Engine::restore_errors`, which
    /// `crystalline status` reads as a restore's.
    pub(super) move_errors: std::sync::Mutex<HashMap<String, String>>,
    /// Held by whoever starts, continues, cancels or resolves, so two admins
    /// never open two pull requests.
    steps: PerDomain<tokio::sync::Mutex<()>>,
    /// Held for a read-check-write of a record's step.
    record: std::sync::Mutex<()>,
    /// Read by each index pass of the domain, written by a swap of its
    /// folder: a pass in between would drop the row of a page that is
    /// missing for a moment.
    swaps: PerDomain<tokio::sync::RwLock<()>>,
    /// How many admins wait to stop the restore of a domain.
    stops: std::sync::Mutex<HashMap<String, usize>>,
    /// The domains whose rooms are saved for the last time.
    draining: std::sync::Mutex<HashSet<String>>,
    #[cfg(any(test, feature = "testing"))]
    swap_wait: std::sync::Mutex<Option<Duration>>,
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

    /// How long a swap waits for an index pass that runs.
    fn swap_wait(&self) -> Duration {
        #[cfg(any(test, feature = "testing"))]
        if let Some(wait) = *self.swap_wait.lock().unwrap() {
            return wait;
        }
        SWAP_WAIT
    }

    /// Count an index pass into `domain`, or `None` while its Reflection
    /// folder is swapped.
    pub(super) fn try_enter_pass(&self, domain: &str) -> Option<OwnedRwLockReadGuard<()>> {
        self.swap_gate(domain).try_read_owned().ok()
    }

    fn waits(&self, domain: &str, key: HomeKey, now: Instant) -> bool {
        let asks = self.asks.lock().unwrap();
        asks.get(&(domain.to_string(), key))
            .is_some_and(|ask| now < ask.at)
    }

    fn asked(&self, domain: &str, key: HomeKey, now: Instant) {
        let ask = Ask {
            at: now + ASK_EVERY,
            failures: 0,
        };
        let mut asks = self.asks.lock().unwrap();
        asks.insert((domain.to_string(), key), ask);
    }

    fn failed(&self, domain: &str, key: HomeKey, now: Instant) {
        let mut asks = self.asks.lock().unwrap();
        let of = (domain.to_string(), key);
        let failures = asks.get(&of).map_or(0, |ask| ask.failures);
        let wait = RETRY_AFTER.saturating_mul(1u32 << failures.min(16));
        let ask = Ask {
            at: now + wait.min(RETRY_MAX),
            failures: failures + 1,
        };
        asks.insert(of, ask);
    }

    fn forget(&self, domain: &str, key: HomeKey) {
        let mut asks = self.asks.lock().unwrap();
        asks.remove(&(domain.to_string(), key));
    }

    /// The domain `old` is now called `new`.
    pub(super) fn rename(&self, old: &str, new: &str) {
        let mut asks = self.asks.lock().unwrap();
        for key in HomeKey::ALL {
            if let Some(ask) = asks.remove(&(old.to_string(), key)) {
                asks.insert((new.to_string(), key), ask);
            }
        }
        let mut errors = self.move_errors.lock().unwrap();
        if let Some(error) = errors.remove(old) {
            errors.insert(new.to_string(), error);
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
    waits_for_home(step) || *step == Step::Restoring
}

/// Whether a takeover at `step` waits for this server to be the home.
fn waits_for_home(step: &Step) -> bool {
    matches!(
        step,
        Step::ChangingHome | Step::SendingHome | Step::WaitingMerge { .. } | Step::HomeLanded
    )
}

/// The record of the move of the home `key` names, while it waits for this
/// server to be that home.
fn waiting_move(dir: &Path, key: HomeKey) -> Option<Takeover> {
    takeover::read_move(dir, key)
        .ok()
        .flatten()
        .filter(|r| waits_for_home(&r.step))
}

/// The home of `domain` that `key` names, as a sentence says it.
fn home_of(key: HomeKey, domain: &str) -> String {
    match key {
        HomeKey::Reflection => format!("home of the Reflection of '{domain}'"),
        HomeKey::Evolve => format!("evolve home of '{domain}'"),
    }
}

/// What a sentence calls the change of the home `key` names.
fn change_of(key: HomeKey) -> &'static str {
    match key {
        HomeKey::Reflection => "takeover",
        HomeKey::Evolve => "move",
    }
}

/// What the log lines about the change of the home `key` names start with.
fn log_name(key: HomeKey) -> &'static str {
    match key {
        HomeKey::Reflection => "reflection takeover",
        HomeKey::Evolve => "evolve home move",
    }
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

/// The MANIFEST `text` with `new_home` as the home `key` names. With the
/// Reflection home the evolve home goes along, but only when it was the same
/// server.
fn move_home(text: &str, key: HomeKey, new_home: &str) -> std::result::Result<String, RemoteError> {
    let (old_home, evolve_home) = homes(text);
    if key.home_of(text).as_deref() == Some(new_home) {
        return Ok(text.to_string());
    }
    let line = key.manifest_key();
    let mut out = set_frontmatter_field(text, line, new_home);
    if key == HomeKey::Reflection && evolve_home.is_some() && evolve_home == old_home {
        out = set_frontmatter_field(&out, crystalline_core::EVOLVE_HOME_KEY, new_home);
    }
    if key.home_of(&out).as_deref() != Some(new_home) {
        return Err(RemoteError::Refused(format!(
            "the frontmatter of the MANIFEST.md on GitHub cannot be changed here; set {line} to {new_home} there by hand"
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

/// Why a takeover, or a move of the evolve home, ended that found another home
/// on GitHub.
fn superseded(key: HomeKey, domain: &str, home: Option<&str>, left_open: Option<u64>) -> String {
    let names = match home {
        Some(home) => format!("names {home} as"),
        None => "names no server as".to_string(),
    };
    let open = left_open
        .map(|number| {
            format!(
                "; pull request #{number} of this {} is still open, so close it on GitHub",
                change_of(key)
            )
        })
        .unwrap_or_default();
    let ended = match key {
        HomeKey::Reflection => "the takeover ended and nothing was replaced",
        HomeKey::Evolve => "the move ended and nothing was changed here",
    };
    format!(
        "MANIFEST.md on GitHub {names} the {} now, so {ended}; start it again if this server should be the home{open}",
        home_of(key, domain)
    )
}

/// A start whose admin read another preview than the one of now. `mode` is
/// what the start would do.
fn not_what_was_confirmed(domain: &str, mode: &str, home: Option<&str>) -> EngineError {
    let names = match home {
        Some(home) => format!("names {home} as"),
        None => "names no server as".to_string(),
    };
    let does = if mode == "restore" {
        "only restore the backup"
    } else {
        "take the Reflection over"
    };
    EngineError::Refused(format!(
        "MANIFEST.md on GitHub {names} the home of the Reflection of '{domain}' now, and a start would {does}; that is not what you confirmed, so nothing was started. Look at the preview again"
    ))
}

/// The step changed under the caller: a pull or another admin was faster.
fn went_on(key: HomeKey, domain: &str) -> EngineError {
    let change = match key {
        HomeKey::Reflection => format!("takeover of '{domain}'"),
        HomeKey::Evolve => format!("move of the {}", home_of(key, domain)),
    };
    EngineError::Conflict(format!("the {change} went on meanwhile; look at it again"))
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
    /// `can_cancel` says whether [`Engine::cancel_reflection_takeover`] has
    /// something to cancel.
    pub async fn reflection_takeover_status(&self, domain: &str) -> Result<Value> {
        let entry = self.domain_entry(domain)?;
        let mode = self.takeover_mode(domain, &entry);
        let refusal = match mode {
            Some(mode) => self.takeover_start_allowed(domain, mode).await.err(),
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
            "can_cancel": false,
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
            Step::ChangingHome | Step::SendingHome | Step::HomeLanded => "changing_home",
            Step::WaitingMerge { number, url } => {
                out["number"] = json!(number);
                out["url"] = json!(url);
                "waiting_merge"
            }
            Step::Restoring => "restoring",
            Step::Done => "done",
            Step::Declined | Step::Superseded { .. } => "declined",
            Step::BackupHeld { .. } => "backup_held",
        };
        out["step"] = json!(step);
        if is_running(&record.step) {
            // It started already: what keeps it is in `last_error`.
            out["refusal"] = Value::Null;
        }
        out["can_cancel"] = json!(self.can_cancel_move(domain, &record).await);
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
        out["next_try"] = if waits_for_home(&record.step) {
            self.next_takeover_ask(domain, HomeKey::Reflection)
        } else {
            progress["next_try"].clone()
        };
        if let Step::Superseded { home, left_open } = &record.step {
            out["last_error"] = json!(superseded(
                HomeKey::Reflection,
                domain,
                home.as_deref(),
                *left_open
            ));
        }
        // It goes on by itself once the reason is gone, so there is no time.
        if (is_running(&record.step) || restore::is_pending(&dir))
            && let Err(e) = self.takeover_may_work(domain, HomeKey::Reflection).await
        {
            out["last_error"] = json!(e.to_string());
            out["next_try"] = Value::Null;
        }
        Ok(out)
    }

    /// Whether a cancel has something to cancel in `record`. After the change
    /// landed it is refused, and so it is while nothing may be written. A
    /// merge nobody has seen here yet refuses it too, and only GitHub knows of
    /// that one.
    async fn can_cancel_move(&self, domain: &str, record: &Takeover) -> bool {
        waits_for_home(&record.step)
            && record.step != Step::HomeLanded
            && !self.read_only
            && self
                .refuse_read_only_flag(domain, &crate::scope::Scope::Unrestricted)
                .await
                .is_ok()
    }

    fn next_takeover_ask(&self, domain: &str, key: HomeKey) -> Value {
        let now = Instant::now();
        let asks = self.takeovers.asks.lock().unwrap();
        let wait = asks
            .get(&(domain.to_string(), key))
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
    /// unless the branch refuses it. `backup_at` is `null` when the branch
    /// also holds the backup of another domain, whose commit the time may be.
    pub async fn reflection_takeover_preview(&self, domain: &str) -> Result<Value> {
        let entry = self.domain_entry(domain)?;
        let mode = self.offered_takeover(domain, &entry)?;
        self.takeover_start_allowed(domain, mode).await?;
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
    /// Answers the status once the first try is over. A step that fails is in
    /// it, and the daemon goes on with it; an error here means that nothing
    /// was started. While one runs, also one another admin starts right now,
    /// the answer is its status. It takes what GitHub says now, without a
    /// question to compare it with.
    pub async fn start_reflection_takeover(
        &self,
        domain: &str,
        actor: ShareActor,
        by: &str,
    ) -> Result<Value> {
        if let Some(begun) = self.begin_takeover(domain, None, actor, by).await? {
            self.go_on_with(domain, begun).await;
        }
        self.reflection_takeover_status(domain).await
    }

    /// [`Engine::start_reflection_takeover`] for a caller that cannot wait for
    /// a restore: answers the status as soon as the first step is saved, and
    /// the rest runs on a task of its own. An error means that nothing was
    /// started, as there; later ones are in the status.
    ///
    /// Refused when a start would do something else by now than what the admin
    /// `confirmed`, or take the home from another server.
    pub async fn begin_reflection_takeover(
        self: &Arc<Self>,
        domain: &str,
        confirmed: &ConfirmedTakeover,
        actor: ShareActor,
        by: &str,
    ) -> Result<Value> {
        let begun = self
            .begin_takeover(domain, Some(confirmed), actor, by)
            .await?;
        self.answer_and_go_on(domain, begun).await
    }

    /// The status of the takeover as it is now, with what is left of `begun`
    /// on a task of its own.
    async fn answer_and_go_on(
        self: &Arc<Self>,
        domain: &str,
        begun: Option<Begun>,
    ) -> Result<Value> {
        let status = self.reflection_takeover_status(domain).await;
        self.go_on_alone(domain, begun);
        status
    }

    /// Do what is left of `begun` on a task of its own.
    fn go_on_alone(self: &Arc<Self>, domain: &str, begun: Option<Begun>) {
        if let Some(begun) = begun {
            let (engine, domain) = (self.clone(), domain.to_string());
            let work = async move { engine.go_on_with(&domain, begun).await };
            tokio::spawn(
                crate::request_id::within(crate::request_id::current(), work).in_current_span(),
            );
        }
    }

    async fn go_on_with(&self, domain: &str, begun: Begun) {
        match &begun.left {
            Left::SendHome(key, actor) => self.send_new_home(domain, *key, actor).await,
            Left::Restore => {
                let now = Instant::now();
                let attempt = match self.resolve_origin_provider() {
                    Ok(provider) => self.run_reflection_restore(domain, provider.as_ref()).await,
                    Err(e) => Err(e),
                };
                self.settle_restore_attempt(domain, &attempt, now);
            }
        }
    }

    /// The step lock of `domain`, or `None` once the step in the record of
    /// `key` is `enough` for the caller's answer: who holds the lock may
    /// restore for minutes.
    async fn step_lock_unless(
        &self,
        domain: &str,
        key: HomeKey,
        enough: impl Fn(Option<&Step>) -> bool,
    ) -> Result<Option<OwnedMutexGuard<()>>> {
        let dir = self.origin_state_dir(domain)?;
        let mut lock = std::pin::pin!(self.takeovers.step_lock(domain).lock_owned());
        loop {
            tokio::select! {
                biased;
                guard = &mut lock => return Ok(Some(guard)),
                () = tokio::time::sleep(LOOK_EVERY) => {}
            }
            let record = takeover::read_move(&dir, key).ok().flatten();
            if enough(record.as_ref().map(|r| &r.step)) {
                return Ok(None);
            }
        }
    }

    /// What `wait` for the step lock answers, or `None` as soon as the
    /// takeover or restore of the Reflection is at a step that is `busy`: it
    /// may hold the lock for minutes, and a change of the evolve home does not
    /// hang behind it.
    async fn unless_reflection_at<T>(
        &self,
        dir: &Path,
        busy: impl Fn(&Step) -> bool,
        wait: impl Future<Output = T>,
    ) -> Option<T> {
        let is_busy = || matches!(takeover::read(dir), Ok(Some(r)) if busy(&r.step));
        let mut wait = std::pin::pin!(wait);
        while !is_busy() {
            tokio::select! {
                biased;
                answer = &mut wait => return Some(answer),
                () = tokio::time::sleep(LOOK_EVERY) => {}
            }
        }
        None
    }

    /// The step lock for a start, or `None` when somebody else's takeover or
    /// move of the same home runs or ran while this start waited. A wait for
    /// the pass or for a start that was refused is no reason not to try.
    async fn step_lock_for_start(
        &self,
        domain: &str,
        key: HomeKey,
    ) -> Result<Option<OwnedMutexGuard<()>>> {
        if let Ok(guard) = self.takeovers.step_lock(domain).try_lock_owned() {
            return Ok(Some(guard));
        }
        let dir = self.origin_state_dir(domain)?;
        let record = || takeover::read_move(&dir, key).ok().flatten();
        let before = record();
        if before.as_ref().is_some_and(|r| is_running(&r.step)) {
            return Ok(None);
        }
        let guard = self
            .step_lock_unless(domain, key, |step| step.is_some_and(is_running))
            .await?;
        Ok(guard.filter(|_| record() == before))
    }

    /// The part of a start before its first step is saved, which refuses, and
    /// the save. `None` when there is nothing left to do.
    async fn begin_takeover(
        &self,
        domain: &str,
        confirmed: Option<&ConfirmedTakeover>,
        actor: ShareActor,
        by: &str,
    ) -> Result<Option<Begun>> {
        self.domain_entry(domain)?;
        let Some(step) = self
            .step_lock_for_start(domain, HomeKey::Reflection)
            .await?
        else {
            return Ok(None);
        };
        let entry = self.domain_entry(domain)?;
        let mode = self.offered_takeover(domain, &entry)?;
        let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
        // One that cannot be read is written over, which is the way out.
        let before = takeover::read(&dir).ok().flatten();
        if let Some(before) = before.filter(|r| is_running(&r.step)) {
            return self
                .resume_move(domain, &spec, &dir, before, actor, by, step)
                .await;
        }
        self.takeover_start_allowed(domain, mode).await?;
        let new_home = self.takeover_address()?;
        if mode == "take_over" {
            // Before the record, or a takeover nobody can finish would wait.
            self.resolve_share_provider(&actor, &spec.repo).await?;
        }
        let provider = self.resolve_origin_provider()?;
        let fetched = answers_logged_quietly(restore::fetch(provider.as_ref(), &spec))
            .await
            .map_err(as_refusal)?;
        if fetched.is_empty() {
            return Err(no_backup(domain));
        }
        // Last before anything is saved, so what the admin confirmed is held
        // against what GitHub says now and not against an older pull.
        let mut named = None;
        if mode == "take_over" || confirmed.is_some() {
            let text = answers_logged_quietly(takeover::manifest_text(provider.as_ref(), &spec))
                .await
                .map_err(as_refusal)?;
            named = homes(&text).0;
        }
        if confirmed.is_some_and(|c| c.mode.name() != mode || c.home != named) {
            return Err(not_what_was_confirmed(domain, mode, named.as_deref()));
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
            key: HomeKey::Reflection,
        };
        tracing::info!(domain = %domain, by = %by, mode, "reflection takeover: started for {domain}");
        if mode == "restore" {
            let origin = self.begin_restore(domain, &entry, record).await?;
            return Ok(Some(Begun {
                left: Left::Restore,
                _step: step,
                _origin: Some(origin),
            }));
        }
        // An earlier change may be on GitHub and not here yet.
        record.old_home = match named {
            Some(home) if home == new_home => crystalline_core::reflection_home_at(&root),
            home => home,
        };
        record.step = Step::ChangingHome;
        record.branch = Some(takeover::takeover_branch(HomeKey::Reflection, domain));
        {
            let lock = self.origin_lock(domain);
            let _guard = lock.lock().await;
            self.same_registration(domain, &entry)?;
            takeover::save(&dir, &record)?;
            self.expect_restore_decision(domain);
            self.forget_failures(domain, HomeKey::Reflection);
        }
        Ok(Some(Begun {
            left: Left::SendHome(HomeKey::Reflection, actor),
            _step: step,
            _origin: None,
        }))
    }

    /// A start while `before` runs, under the step lock `step`. One that waits
    /// for its change goes on with this admin's credential, which may be the
    /// one that works; `None` for one that is past it.
    #[allow(clippy::too_many_arguments)]
    async fn resume_move(
        &self,
        domain: &str,
        spec: &OriginSpec,
        dir: &Path,
        before: Takeover,
        actor: ShareActor,
        by: &str,
        step: OwnedMutexGuard<()>,
    ) -> Result<Option<Begun>> {
        if !matches!(before.step, Step::ChangingHome | Step::SendingHome) {
            return Ok(None);
        }
        let key = before.key;
        self.takeover_allowed(domain, key).await?;
        self.resolve_share_provider(&actor, &spec.repo).await?;
        let next = Takeover {
            by: by.to_string(),
            ..before.clone()
        };
        self.move_takeover_step(dir, &before.step, &next)?;
        self.forget_failures(domain, key);
        Ok(Some(Begun {
            left: Left::SendHome(key, actor),
            _step: step,
            _origin: None,
        }))
    }

    /// Forget the last error and the wait it booked, for a new try.
    fn forget_failures(&self, domain: &str, key: HomeKey) {
        self.takeovers.forget(domain, key);
        self.note_move_error(domain, key, None);
    }

    /// Keep `error` as the last one of the change of the home `key` names, or
    /// forget it. `crystalline status` names a takeover's as the restore's,
    /// so one of the evolve home has a place of its own.
    fn note_move_error(&self, domain: &str, key: HomeKey, error: Option<String>) {
        let errors = match key {
            HomeKey::Reflection => &self.restore_errors,
            HomeKey::Evolve => &self.takeovers.move_errors,
        };
        let mut errors = errors.lock().unwrap();
        match error {
            Some(error) => errors.insert(domain.to_string(), error),
            None => errors.remove(domain),
        };
    }

    /// Where the failures of the change of the home `key` names are counted.
    fn home_failures(&self, key: HomeKey) -> &FailureWatch {
        match key {
            HomeKey::Reflection => &self.restore_failures,
            HomeKey::Evolve => &self.move_failures,
        }
    }

    /// Try the change of the home now and book what came of it.
    async fn send_new_home(&self, domain: &str, key: HomeKey, actor: &ShareActor) {
        let now = Instant::now();
        let changed = self.change_home(domain, key, actor).await;
        self.settle_takeover_step(domain, key, &changed, now);
    }

    /// Whether `domain` is still what `entry` says, asked under its origin
    /// lock before a record is written: a rename or a removal during a
    /// download would leave the record to a later domain of the same name.
    fn same_registration(&self, domain: &str, entry: &DomainEntry) -> Result<()> {
        let same = self
            .domain_entry(domain)
            .is_ok_and(|now| now.path == entry.path && now.origin == entry.origin);
        if same && !self.is_renaming(domain) {
            return Ok(());
        }
        Err(EngineError::Refused(format!(
            "'{domain}' was renamed, removed or connected anew meanwhile, so nothing was started; look at the domain again"
        )))
    }

    /// [`Engine::takeover_mode`], or why there is none. A folder that is not
    /// mounted reads like a Reflection that is switched off, so it is asked
    /// first.
    fn offered_takeover(&self, domain: &str, entry: &DomainEntry) -> Result<&'static str> {
        if entry.origin.is_some()
            && let ContentSource::File { root } = self.read_source(domain)
        {
            require_mounted(domain, &root)?;
        }
        self.takeover_mode(domain, entry)
            .ok_or_else(|| not_connected(domain))
    }

    /// Whether the pass may write for a takeover of `domain` right now, or for
    /// a move of its evolve home, on GitHub or in the folder. What was true at
    /// the start can change while one waits, and a restart can be a read-only
    /// one.
    pub(super) async fn takeover_may_work(&self, domain: &str, key: HomeKey) -> Result<()> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        if self.is_renaming(domain) {
            return Err(EngineError::Refused(format!(
                "'{domain}' is being renamed; try again once that is done"
            )));
        }
        self.refuse_read_only_flag(domain, &crate::scope::Scope::Unrestricted)
            .await?;
        if let ContentSource::File { root } = self.read_source(domain) {
            require_mounted(domain, &root)?;
        }
        if key == HomeKey::Reflection && self.reflection_switch(domain) == ReflectionSwitch::Off {
            return Err(EngineError::Refused(format!(
                "the Reflection of '{domain}' is switched off, so its takeover waits; it goes on once the Reflection is on again"
            )));
        }
        Ok(())
    }

    /// End a takeover whose new home is not on the connected branch: its pull
    /// request is closed, and nothing has changed. Any instance admin may,
    /// with their own credential or the instance's. Once the branch names this
    /// server there is only the way back of the restore
    /// ([`Engine::skip_reflection_restore`]).
    pub async fn cancel_reflection_takeover(
        &self,
        domain: &str,
        actor: ShareActor,
        by: &str,
    ) -> Result<Value> {
        let _step = self
            .cancel_home_change(domain, HomeKey::Reflection, actor, by)
            .await?;
        self.reflection_takeover_status(domain).await
    }

    /// End a change of the home `key` names that is not on the connected
    /// branch, see [`Engine::cancel_reflection_takeover`]. Answers the step
    /// lock, for a caller that reads what the cancel left.
    async fn cancel_home_change(
        &self,
        domain: &str,
        key: HomeKey,
        actor: ShareActor,
        by: &str,
    ) -> Result<OwnedMutexGuard<()>> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        self.refuse_read_only_flag(domain, &crate::scope::Scope::Unrestricted)
            .await?;
        let entry = self.domain_entry(domain)?;
        let nothing_waits = || {
            let change = match key {
                HomeKey::Reflection => format!("takeover of the Reflection of '{domain}'"),
                HomeKey::Evolve => format!("move of the {}", home_of(key, domain)),
            };
            EngineError::Refused(format!("no {change} waits, so there is nothing to cancel"))
        };
        if entry.origin.is_none() {
            return Err(match key {
                HomeKey::Reflection => not_connected(domain),
                HomeKey::Evolve => nothing_waits(),
            });
        }
        let dir = self.origin_state_dir(domain)?;
        let lock = self.step_lock_unless(domain, key, |step| !step.is_some_and(waits_for_home));
        let guard = match key {
            HomeKey::Reflection => lock.await?,
            HomeKey::Evolve => self
                .unless_reflection_at(&dir, |step| *step == Step::Restoring, lock)
                .await
                .ok_or_else(|| {
                    if waiting_move(&dir, key).is_none() {
                        return nothing_waits();
                    }
                    EngineError::Refused(format!(
                        "a restore of the Reflection of '{domain}' runs; wait until it is done, then cancel the move"
                    ))
                })??,
        }
        .ok_or_else(nothing_waits)?;
        let (spec, _, dir) = self.origin_spec_for_domain(domain)?;
        let mut record = takeover::read_move(&dir, key)
            .map_err(as_refusal)?
            .filter(|r| waits_for_home(&r.step))
            .ok_or_else(nothing_waits)?;
        // Before the first call nothing can be on GitHub, so it is not asked.
        if record.step != Step::ChangingHome {
            let provider = self.resolve_origin_provider()?;
            let provider = provider.as_ref();
            self.refuse_landed_home(domain, provider, &spec, &record)
                .await?;
            let number = match &record.step {
                Step::WaitingMerge { number, .. } => Some(*number),
                _ => {
                    let branch = record.branch.as_deref().unwrap_or_default();
                    takeover::note_branch(provider, &spec, &dir, branch).await?;
                    match takeover::open_proposal(provider, &spec, branch).await? {
                        Some(HomeChange::Proposed { number, url, .. }) => {
                            // Before it is closed: a step that still says
                            // "sent" would open another one when the cancel
                            // stops half way.
                            let next = Takeover {
                                step: Step::WaitingMerge { number, url },
                                ..record.clone()
                            };
                            if !self.move_takeover_step(&dir, &record.step, &next)? {
                                return Err(went_on(key, domain));
                            }
                            record = next;
                            Some(number)
                        }
                        _ => None,
                    }
                }
            };
            let closed = match number {
                Some(number)
                    if provider.proposal_state(&spec, number).await? == ProposalState::Open =>
                {
                    self.close_takeover_proposal(provider, &actor, &spec, number)
                        .await
                }
                _ => Ok(()),
            };
            // A merge can come between any two calls, so this is the last one.
            // It also says more than a close a merge refused.
            self.refuse_landed_home(domain, provider, &spec, &record)
                .await?;
            closed?;
        }
        self.end_takeover_unchanged(domain, &dir, &record, Step::Declined)?;
        tracing::info!(domain = %domain, by = %by, "{}: cancelled for {domain}", log_name(key));
        if takeover::has_branches(&dir) {
            self.tidy_takeover_branches(domain, &dir, key).await;
        }
        Ok(guard)
    }

    /// Refuse a cancel once the connected branch names this server, and also
    /// when GitHub cannot say whether it does.
    async fn refuse_landed_home(
        &self,
        domain: &str,
        provider: &dyn Provider,
        spec: &OriginSpec,
        record: &Takeover,
    ) -> Result<()> {
        let key = record.key;
        let new_home = format!("the new {}", home_of(key, domain));
        let text = takeover::manifest_text(provider, spec).await.map_err(|e| {
            EngineError::Refused(format!(
                "{new_home} may be on GitHub already, and GitHub cannot say right now ({e}); try again later"
            ))
        })?;
        if key.home_of(&text).as_deref() == Some(record.new_home.as_str()) {
            return Err(EngineError::Refused(match key {
                HomeKey::Reflection => format!(
                    "{new_home} is on GitHub already, so it cannot be cancelled; the restore runs next, and this stops it: crystalline reflect restore --skip {domain}"
                ),
                HomeKey::Evolve => {
                    format!("{new_home} is on GitHub already, so the move cannot be cancelled")
                }
            }));
        }
        Ok(())
    }

    /// Close the pull request as `actor`, or as this instance when that fails.
    async fn close_takeover_proposal(
        &self,
        instance: &dyn Provider,
        actor: &ShareActor,
        spec: &OriginSpec,
        number: u64,
    ) -> Result<()> {
        let closed = match self.resolve_share_provider(actor, &spec.repo).await {
            Ok((own, _)) => own.close_proposal(spec, number).await.map_err(Into::into),
            Err(e) => Err(e),
        };
        if let Err(e) = closed {
            tracing::debug!(
                "home change: pull request #{number} is closed with the instance's credential: {e}"
            );
            instance.close_proposal(spec, number).await?;
        }
        Ok(())
    }

    /// Another server became the home: close the pull request whose answer was
    /// lost, if there is one, or it would wait on GitHub with nobody told. An
    /// error means that GitHub cannot say, and the takeover does not end yet.
    async fn superseded_by(
        &self,
        domain: &str,
        spec: &OriginSpec,
        record: &Takeover,
        home: Option<String>,
    ) -> Result<Step> {
        let instance = self.resolve_origin_provider()?;
        let branch = record.branch.as_deref().unwrap_or_default();
        let open = answers_logged_quietly(takeover::open_proposal(instance.as_ref(), spec, branch))
            .await
            .map_err(as_refusal)?;
        let mut left_open = None;
        if let Some(HomeChange::Proposed { number, .. }) = open
            && let Err(e) = self
                .close_takeover_proposal(instance.as_ref(), &admin(&record.by), spec, number)
                .await
        {
            tracing::warn!(
                domain = %domain,
                "{}: pull request #{number} of the ended {} of {domain} could not be closed: {e}",
                log_name(record.key),
                change_of(record.key)
            );
            left_open = Some(number);
        }
        Ok(Step::Superseded { home, left_open })
    }

    /// Settle a backup that is held ([`Step::BackupHeld`]) the way an admin
    /// chose. Answers the status once the first try is over.
    pub async fn resolve_reflection_backup(
        &self,
        domain: &str,
        choice: BackupChoice,
    ) -> Result<Value> {
        if let Some(begun) = self.settle_held_backup(domain, choice).await? {
            self.go_on_with(domain, begun).await;
        }
        self.reflection_takeover_status(domain).await
    }

    /// [`Engine::resolve_reflection_backup`] for a caller that cannot wait for
    /// a restore: the restore runs on a task of its own, as in
    /// [`Engine::begin_reflection_takeover`].
    pub async fn begin_reflection_backup_choice(
        self: &Arc<Self>,
        domain: &str,
        choice: BackupChoice,
    ) -> Result<Value> {
        let begun = self.settle_held_backup(domain, choice).await?;
        self.answer_and_go_on(domain, begun).await
    }

    /// Save what an admin chose for a held backup. A restore is left to do.
    async fn settle_held_backup(
        &self,
        domain: &str,
        choice: BackupChoice,
    ) -> Result<Option<Begun>> {
        let entry = self.domain_entry(domain)?;
        let not_held = || {
            EngineError::Refused(format!(
                "the backup of the Reflection of '{domain}' is not held, so there is nothing to choose"
            ))
        };
        let step = self
            .step_lock_unless(domain, HomeKey::Reflection, |step| {
                !matches!(step, Some(Step::BackupHeld { .. }))
            })
            .await?
            .ok_or_else(not_held)?;
        self.offered_takeover(domain, &entry)?;
        let (spec, _, dir) = self.origin_spec_for_domain(domain)?;
        let held = takeover::read(&dir)
            .map_err(as_refusal)?
            .filter(|r| matches!(r.step, Step::BackupHeld { .. }))
            .ok_or_else(not_held)?;
        self.takeover_allowed(domain, HomeKey::Reflection).await?;
        let provider = self.resolve_origin_provider()?;
        match choice {
            BackupChoice::RestoreAgain => {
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
                let origin = self.begin_restore(domain, &entry, record).await?;
                Ok(Some(Begun {
                    left: Left::Restore,
                    _step: step,
                    _origin: Some(origin),
                }))
            }
            BackupChoice::KeepHere => {
                let origin = self.origin_lock(domain);
                let _origin = origin.lock().await;
                self.same_registration(domain, &entry)?;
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
                Ok(None)
            }
        }
    }

    /// The domains whose Reflection another server is the home of and this
    /// one could take over, or takes over right now, sorted by name, each
    /// with where its takeover stands. A domain that refuses one says why in
    /// `refusal`, and `home` is the old home also while a takeover runs. Asks
    /// GitHub nothing.
    pub async fn reflection_takeovers(&self) -> Result<Value> {
        self.home_moves(HomeKey::Reflection).await
    }

    /// The domains with another server as the home `key` names, see
    /// [`Engine::reflection_takeovers`].
    async fn home_moves(&self, key: HomeKey) -> Result<Value> {
        let mut domains: Vec<(String, DomainEntry)> =
            self.registered_domain_entries().into_iter().collect();
        domains.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = Vec::new();
        for (domain, entry) in domains {
            let (home, status) = match key {
                HomeKey::Reflection => {
                    let Some(home) = self.taken_from(&domain, &entry) else {
                        continue;
                    };
                    (home, self.reflection_takeover_status(&domain).await)
                }
                HomeKey::Evolve => {
                    let Some(home) = self.evolve_home_from(&domain, &entry) else {
                        continue;
                    };
                    (home, self.evolve_home_move_status(&domain).await)
                }
            };
            let status = match status {
                Ok(status) => status,
                // Removed since the names were read.
                Err(EngineError::UnknownDomain { .. }) => continue,
                Err(e) => json!({ "refusal": e.to_string() }),
            };
            let mut row = json!({ "domain": domain, "home": home });
            for field in ["step", "refusal", "number", "url", "last_error", "next_try"] {
                row[field] = status[field].clone();
            }
            row["can_cancel"] = json!(status["can_cancel"] == true);
            out.push(row);
        }
        Ok(json!({ "domains": out }))
    }

    /// The other server `domain`'s Reflection is taken over from, by a
    /// takeover that runs or by one that could start.
    fn taken_from(&self, domain: &str, entry: &DomainEntry) -> Option<String> {
        entry.origin.as_ref()?;
        let record = self
            .origin_state_dir(domain)
            .ok()
            .and_then(|dir| takeover::read(&dir).ok().flatten());
        if let Some(running) = record.filter(|r| is_running(&r.step)) {
            // With this server as the old home it is a restore.
            return running.old_home.filter(|home| *home != running.new_home);
        }
        if self.takeover_mode(domain, entry) != Some("take_over") {
            return None;
        }
        let ContentSource::File { root } = self.read_source(domain) else {
            return None;
        };
        crystalline_core::reflection_home_at(&root)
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

    /// Why no takeover or restore, whichever `mode` names, may start on
    /// `domain` now, or nothing. A restore changes no MANIFEST, so a move of
    /// the evolve home does not refuse it.
    async fn takeover_start_allowed(&self, domain: &str, mode: &str) -> Result<()> {
        if mode == "take_over"
            && waiting_move(&self.origin_state_dir(domain)?, HomeKey::Evolve).is_some()
        {
            return Err(EngineError::Refused(format!(
                "the evolve home of '{domain}' is moving to this server, which changes the same file; wait until it is done, or cancel it, then take the Reflection over"
            )));
        }
        self.takeover_allowed(domain, HomeKey::Reflection).await
    }

    /// Why no takeover or restore may start on `domain` now, or no move of its
    /// evolve home, or nothing. Asks GitHub nothing.
    async fn takeover_allowed(&self, domain: &str, key: HomeKey) -> Result<()> {
        let refused = |text: String| Err(EngineError::Refused(text));
        self.takeover_may_work(domain, key).await?;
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
        match key {
            HomeKey::Reflection => {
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
            }
            HomeKey::Evolve => {
                if !self.writes_domain_here(domain, false).await {
                    return another(None);
                }
            }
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
        if key == HomeKey::Reflection
            && restore::is_pending(&dir)
            && self.names_this_instance_home(domain)
        {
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

    /// Save `record`, whose step is [`Step::Restoring`], and close the gate.
    /// The restore is next, under the origin lock this answers.
    async fn begin_restore(
        &self,
        domain: &str,
        entry: &DomainEntry,
        mut record: Takeover,
    ) -> Result<OwnedMutexGuard<()>> {
        let guard = self.origin_lock(domain).lock_owned().await;
        self.same_registration(domain, entry)?;
        let dir = self.origin_state_dir(domain)?;
        record.set_aside = Some(restore::set_aside_name());
        self.expect_restore_decision(domain);
        takeover::save(&dir, &record)?;
        restore::begin(&dir)?;
        self.restore_marks
            .mark(domain, BackupCause::Settled, Instant::now());
        Ok(guard)
    }

    /// Save `next` when the record still stands at `from`, and say whether it
    /// did: the pass, an admin and a gate can see the same step at once.
    fn move_takeover_step(&self, dir: &Path, from: &Step, next: &Takeover) -> Result<bool> {
        let _record = self.takeovers.record.lock().unwrap();
        let stands = takeover::read_move(dir, next.key)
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
            step if waits_for_home(step) => {}
            Step::Restoring if pending => return Ok(Some(RestoreDecision::Due)),
            Step::Restoring => {}
            _ => return Ok(None),
        }
        if !self.restore_possible_in_principle() || !self.restore_runs_here(domain).await? {
            return Ok(Some(RestoreDecision::NotHome));
        }
        // The evolve home came along. Before the step is saved, so a crash in
        // between repeats both.
        if self.is_evolve_home(domain) {
            self.forget_declined_evolve_claim(domain);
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

    /// Write this server into the MANIFEST on GitHub as the home `key` names,
    /// and pull it when it is on the connected branch at once. Repeated after
    /// a failure with the same branch name, which finds what an earlier call
    /// did.
    async fn change_home(&self, domain: &str, key: HomeKey, actor: &ShareActor) -> Result<()> {
        let mut spare = SparePullRequest::MayBeOpen;
        {
            let lock = self.origin_lock(domain);
            let _guard = lock.lock().await;
            self.takeover_may_work(domain, key).await?;
            let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
            let Some(mut record) = takeover::read_move(&dir, key).map_err(as_refusal)? else {
                return Ok(());
            };
            if matches!(record.step, Step::ChangingHome | Step::SendingHome) {
                let (provider, login) = self.resolve_share_provider(actor, &spec.repo).await?;
                let provider = provider.as_ref();
                if record.step == Step::ChangingHome {
                    // Only once GitHub answers: until then a cancel needs no
                    // answer from it either.
                    answers_logged_quietly(takeover::manifest_text(provider, &spec))
                        .await
                        .map_err(as_refusal)?;
                    let next = Takeover {
                        step: Step::SendingHome,
                        ..record.clone()
                    };
                    if !self.move_takeover_step(&dir, &record.step, &next)? {
                        return Ok(());
                    }
                    record = next;
                }
                let next = self
                    .commit_new_home(domain, provider, login, &spec, &root, &dir, &record)
                    .await?;
                if !self.move_takeover_step(&dir, &record.step, &next)? {
                    return Ok(());
                }
                record = next;
                if !waits_for_home(&record.step) {
                    self.forget_failures(domain, key);
                    self.home_failures(key).succeeded(domain);
                }
                // After the step is saved: without it a retry would send the
                // change again.
                let branch = record.branch.as_deref().unwrap_or_default();
                if !note_own_branch(domain, key, provider, &spec, &dir, branch).await {
                    // As after a direct commit.
                    spare = SparePullRequest::None;
                }
            }
            if record.step != Step::HomeLanded {
                return Ok(());
            }
        }
        self.pull_new_home(domain, key, spare).await
    }

    /// Send the change of the MANIFEST and answer the record of what became
    /// of it.
    #[allow(clippy::too_many_arguments)]
    async fn commit_new_home(
        &self,
        domain: &str,
        provider: &dyn Provider,
        login: Option<String>,
        spec: &OriginSpec,
        root: &Path,
        dir: &Path,
        record: &Takeover,
    ) -> Result<Takeover> {
        let state = OriginState::load(dir)?;
        let refused = state
            .as_ref()
            .is_some_and(|s| s.direct_refusal_for(login.as_deref()).is_some());
        let direct =
            crystalline_core::sharing_at(root) == crystalline_core::Sharing::Direct && !refused;
        let branch = record.branch.clone().unwrap_or_default();
        // The admin agreed to take the home from one server. A third one that
        // is named by now stays.
        let third = std::sync::Mutex::new(None);
        let edit = |text: &str| {
            let home = record.key.home_of(text);
            if home != record.old_home && home.as_ref() != Some(&record.new_home) {
                *third.lock().unwrap() = Some(home);
                return Err(RemoteError::Refused("another server is the home".into()));
            }
            move_home(text, record.key, &record.new_home)
        };
        let change = answers_logged_quietly(takeover::change_home(
            provider, spec, record.key, domain, &branch, direct, &edit,
        ))
        .await;
        let step = match (third.into_inner().unwrap(), change) {
            (Some(home), _) => self.superseded_by(domain, spec, record, home).await?,
            (None, change) => match change.map_err(as_refusal)? {
                HomeChange::Committed { .. } | HomeChange::AlreadyHome => Step::HomeLanded,
                HomeChange::Proposed { number, url, .. } => {
                    if direct && let Some(mut state) = state {
                        // As a share remembers it, so the next one spares the
                        // try.
                        state.record_direct_refusal(DirectRefusal {
                            login,
                            branch: spec.branch.clone(),
                            message: "The branch takes changes by pull request only.".to_string(),
                            refused_at: time::now(),
                        });
                        if let Err(e) = state.save(dir) {
                            tracing::warn!(
                                "the refused direct commit on {} could not be remembered: {e}",
                                spec.branch
                            );
                        }
                    }
                    Step::WaitingMerge { number, url }
                }
            },
        };
        Ok(Takeover {
            step,
            ..record.clone()
        })
    }

    /// Pull the MANIFEST that names this server, which starts the restore of a
    /// takeover and ends a move of the evolve home. An error says why the home
    /// is still not here. A home that moved on since ends the takeover or the
    /// move.
    async fn pull_new_home(
        &self,
        domain: &str,
        key: HomeKey,
        spare: SparePullRequest,
    ) -> Result<()> {
        let entry = self.domain_entry(domain)?;
        let (spec, _, dir) = self.origin_spec_for_domain(domain)?;
        let provider = self.resolve_origin_provider()?;
        let text = answers_logged_quietly(takeover::manifest_text(provider.as_ref(), &spec))
            .await
            .map_err(as_refusal)?;
        let home = key.home_of(&text);
        let Some(record) = takeover::read_move(&dir, key)
            .map_err(as_refusal)?
            .filter(|r| r.step == Step::HomeLanded)
        else {
            return Ok(());
        };
        if home.as_ref() != Some(&record.new_home) {
            let end = self.superseded_by(domain, &spec, &record, home).await?;
            return self.end_takeover_unchanged(domain, &dir, &record, end);
        }
        self.origin_update_one(domain, &entry).await?;
        let is_here = match key {
            HomeKey::Reflection => self.names_this_instance_home(domain),
            HomeKey::Evolve => self.finish_evolve_home_move(domain, &record, spare).await?,
        };
        if is_here {
            // An earlier pull may have brought it.
            if key == HomeKey::Reflection
                && self.reflection_takeover_runs(&dir)
                && !restore::is_pending(&dir)
            {
                self.reflection_restore_after_change(domain, false).await;
            }
            return Ok(());
        }
        let conflict = OriginState::load(&dir)?.is_some_and(|state| {
            state
                .conflicts
                .iter()
                .any(|c| c.path.eq_ignore_ascii_case(MANIFEST_PATH))
        });
        let change = change_of(key);
        Err(EngineError::Refused(if conflict {
            format!(
                "MANIFEST.md of '{domain}' has a sync conflict; resolve it with this server as the {}, then the {change} goes on",
                key.manifest_key()
            )
        } else {
            let new_home = match key {
                HomeKey::Reflection => "the new home",
                HomeKey::Evolve => "the new evolve home",
            };
            format!(
                "{new_home} is on GitHub, but MANIFEST.md of '{domain}' here still names another one; take over the text from GitHub, then the {change} goes on"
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
        let key = record.key;
        let provider = self.resolve_origin_provider()?;
        let (spec, _, dir) = self.origin_spec_for_domain(domain)?;
        let state = answers_logged_quietly(provider.proposal_state(&spec, number)).await?;
        let landed = match state {
            ProposalState::Open => return Ok(()),
            ProposalState::Merged => true,
            // Somebody may have written the change by hand and closed the pull
            // request, and the next pull makes this server the home then.
            ProposalState::Declined => {
                let text =
                    answers_logged_quietly(takeover::manifest_text(provider.as_ref(), &spec))
                        .await
                        .map_err(as_refusal)?;
                key.home_of(&text).as_deref() == Some(record.new_home.as_str())
            }
        };
        if landed {
            let next = Takeover {
                step: Step::HomeLanded,
                ..record.clone()
            };
            if self.move_takeover_step(&dir, &record.step, &next)? {
                // Merged or closed, so none is left.
                self.pull_new_home(domain, key, SparePullRequest::None)
                    .await?;
            }
        } else {
            self.end_takeover_unchanged(domain, &dir, record, Step::Declined)?;
            tracing::info!(
                domain = %domain,
                "{}: pull request #{number} was closed without a merge, so the {} of {domain} stays as it was",
                log_name(key),
                match key {
                    HomeKey::Reflection => "home",
                    HomeKey::Evolve => "evolve home",
                }
            );
        }
        self.tidy_takeover_branches(domain, &dir, key).await;
        Ok(())
    }

    /// The takeover, or the move of the evolve home, ends as `end`, before
    /// anything here was replaced.
    fn end_takeover_unchanged(
        &self,
        domain: &str,
        dir: &Path,
        record: &Takeover,
        end: Step,
    ) -> Result<()> {
        let key = record.key;
        let next = Takeover {
            step: end,
            ..record.clone()
        };
        if !self.move_takeover_step(dir, &record.step, &next)? {
            return Err(went_on(key, domain));
        }
        self.forget_failures(domain, key);
        self.home_failures(key).succeeded(domain);
        Ok(())
    }

    /// Book what one attempt at a waiting step did, and say whether GitHub's
    /// rate limit ends the pass.
    pub(super) fn settle_takeover_step(
        &self,
        domain: &str,
        key: HomeKey,
        attempt: &Result<()>,
        now: Instant,
    ) -> bool {
        let Err(e) = attempt else {
            self.takeovers.asked(domain, key, now);
            return false;
        };
        self.takeovers.failed(domain, key, now);
        if let EngineError::Remote(RemoteError::RateLimited { reset, .. }) = e {
            let until = reset.unwrap_or_else(|| time::now() + time::hours(1));
            self.origin_poller.set_rate_limited_until(Some(until));
        }
        self.note_move_error(domain, key, Some(e.text_to_keep()));
        self.home_failures(key)
            .failed(domain, &crate::failure_watch::job_error(e), now);
        matches!(e, EngineError::Remote(RemoteError::RateLimited { .. }))
    }

    /// The takeovers' part of the restore pass, and that of the moves of the
    /// evolve home: try a home change again, ask about a pull request, delete
    /// the branch of one that ended. Each home of a domain at most every
    /// [`ASK_EVERY`], and only one that waits for GitHub. A move whose change
    /// an ordinary pull brought ends without that wait.
    pub(super) async fn reflection_takeover_tick(&self, now: Instant) {
        'domains: for (domain, entry) in self.registered_domain_entries() {
            let asked = |key: HomeKey| self.takeovers.waits(&domain, key, now);
            if entry.origin.is_none() {
                continue;
            }
            let Ok(dir) = self.origin_state_dir(&domain) else {
                continue;
            };
            if HomeKey::ALL.into_iter().all(asked) && waiting_move(&dir, HomeKey::Evolve).is_none()
            {
                continue;
            }
            let lock = self.takeovers.step_lock(&domain);
            // Somebody works on it right now.
            let Ok(_guard) = lock.try_lock() else {
                continue;
            };
            for key in HomeKey::ALL {
                // An evolve move is looked at on every pass, see below.
                if key == HomeKey::Reflection && asked(key) {
                    continue;
                }
                let Some(record) = waiting_move(&dir, key) else {
                    continue;
                };
                // The status says why; the next pass asks again.
                if self.takeover_may_work(&domain, key).await.is_err() {
                    continue;
                }
                let finished = match key {
                    HomeKey::Reflection => Ok(false),
                    HomeKey::Evolve => {
                        let spare = SparePullRequest::MayBeOpen;
                        self.finish_evolve_home_move(&domain, &record, spare).await
                    }
                };
                if matches!(finished, Ok(true)) || asked(key) {
                    continue;
                }
                self.note_move_error(&domain, key, None);
                let attempt = match &record.step {
                    _ if finished.is_err() => finished.map(|_| ()),
                    Step::WaitingMerge { number, .. } => {
                        self.ask_takeover_proposal(&domain, &record, *number).await
                    }
                    _ => self.change_home(&domain, key, &admin(&record.by)).await,
                };
                if self.settle_takeover_step(&domain, key, &attempt, now) {
                    break 'domains;
                }
            }
            // The branches of both are in one file, so one look is for both.
            if HomeKey::ALL
                .into_iter()
                .any(|key| asked(key) || waiting_move(&dir, key).is_some())
                || !takeover::has_branches(&dir)
            {
                continue;
            }
            // Where the evolve home moved, a branch goes also while the
            // Reflection is off.
            let key = match takeover::read_move(&dir, HomeKey::Evolve) {
                Ok(None) => HomeKey::Reflection,
                _ => HomeKey::Evolve,
            };
            if self.takeover_may_work(&domain, key).await.is_ok() {
                self.tidy_takeover_branches(&domain, &dir, key).await;
                self.takeovers.asked(&domain, key, now);
            }
        }
    }

    /// Delete the branches of ended takeovers and moves, after the change of
    /// the home `key` names ended. While the other one waits they stay for a
    /// later pass. A failure waits for the next pass and is nobody's problem.
    async fn tidy_takeover_branches(&self, domain: &str, dir: &Path, key: HomeKey) {
        if HomeKey::ALL
            .into_iter()
            .any(|other| other != key && waiting_move(dir, other).is_some())
        {
            return;
        }
        let (Ok(provider), Ok((spec, _, _))) = (
            self.resolve_origin_provider(),
            self.origin_spec_for_domain(domain),
        ) else {
            return;
        };
        let retired =
            answers_logged_quietly(takeover::retire_branches(provider.as_ref(), &spec, dir)).await;
        if let Err(e) = retired {
            tracing::debug!(domain = %domain, "{}: a branch stays for now: {e}", log_name(key));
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystalline_index::TursoStore;

    /// The text of a share's refusal would send the admin to the wrong place.
    #[test]
    fn a_branch_that_moves_has_a_sentence_of_the_takeover() {
        let branch = "main".to_string();
        let said = as_refusal(RemoteError::NotFastForward { branch }).to_string();
        assert!(said.contains("the new home could not be written"), "{said}");
        assert!(!said.contains("share"), "{said}");
    }

    const OLD: &str = "https://old.example.com";
    const NEW: &str = "https://new.example.com";

    fn manifest(reflection_home: &str, evolve_home: &str) -> String {
        format!(
            "---\ntype: manifest\ntitle: Eng\nstatus: current\nreflection: on\nreflection_home: {reflection_home}\nevolve_home: {evolve_home}\n---\n\n# Eng\n"
        )
    }

    #[test]
    fn an_evolve_move_leaves_the_reflection_home_alone() {
        let text = manifest(OLD, OLD);
        let moved = |key| move_home(&text, key, NEW).unwrap();
        assert_eq!(moved(HomeKey::Evolve), manifest(OLD, NEW));
        assert_eq!(moved(HomeKey::Reflection), manifest(NEW, NEW));
        // An evolve home of its own is nobody's to take along.
        let apart = manifest(OLD, "https://runner.example.com");
        assert_eq!(
            move_home(&apart, HomeKey::Reflection, NEW).unwrap(),
            manifest(NEW, "https://runner.example.com")
        );
        // Each one asks only its own home whether it is there already.
        assert_eq!(
            move_home(&manifest(NEW, OLD), HomeKey::Evolve, NEW).unwrap(),
            manifest(NEW, NEW)
        );
        let there = manifest(OLD, NEW);
        assert_eq!(move_home(&there, HomeKey::Evolve, NEW).unwrap(), there);
    }

    #[test]
    fn a_manifest_that_cannot_be_changed_names_the_line_to_set() {
        for (key, line) in [
            (HomeKey::Reflection, "set reflection_home to"),
            (HomeKey::Evolve, "set evolve_home to"),
        ] {
            let said = move_home("no frontmatter", key, "no address")
                .unwrap_err()
                .to_string();
            assert!(said.contains(line), "{said}");
        }
    }

    #[test]
    fn the_two_moves_wait_for_github_on_their_own() {
        let takeovers = Takeovers::default();
        let now = Instant::now();
        takeovers.asked("eng", HomeKey::Reflection, now);
        assert!(takeovers.waits("eng", HomeKey::Reflection, now));
        assert!(!takeovers.waits("eng", HomeKey::Evolve, now));

        takeovers.rename("eng", "ops");
        assert!(takeovers.waits("ops", HomeKey::Reflection, now));
        assert!(!takeovers.waits("eng", HomeKey::Reflection, now));
        assert!(!takeovers.waits("ops", HomeKey::Evolve, now));

        takeovers.failed("ops", HomeKey::Evolve, now);
        takeovers.forget("ops", HomeKey::Reflection);
        assert!(!takeovers.waits("ops", HomeKey::Reflection, now));
        assert!(takeovers.waits("ops", HomeKey::Evolve, now));
    }

    #[test]
    fn a_superseded_move_names_the_home_it_was_about() {
        assert_eq!(
            superseded(HomeKey::Reflection, "eng", Some(OLD), Some(7)),
            "MANIFEST.md on GitHub names https://old.example.com as the home of the Reflection of 'eng' now, so the takeover ended and nothing was replaced; start it again if this server should be the home; pull request #7 of this takeover is still open, so close it on GitHub"
        );
        assert_eq!(
            superseded(HomeKey::Evolve, "eng", Some(OLD), Some(7)),
            "MANIFEST.md on GitHub names https://old.example.com as the evolve home of 'eng' now, so the move ended and nothing was changed here; start it again if this server should be the home; pull request #7 of this move is still open, so close it on GitHub"
        );
    }

    /// An engine with the domain `eng`, whose Reflection is off, and the
    /// folder of its origin state.
    async fn engine_with_eng(tmp: &Path) -> (Engine, PathBuf) {
        let root = tmp.join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join(MANIFEST_PATH),
            "---\ntype: manifest\ntitle: Eng\nstatus: current\n---\n\n# Eng\n",
        )
        .unwrap();
        let mut config = GlobalConfig::default();
        config
            .domains
            .insert("eng".to_string(), DomainEntry::file(root));
        let store = Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
        let engine = Engine::new(store, config, None, None).with_state_dir(tmp.join("state"));
        let dir = engine.origin_state_dir("eng").unwrap();
        (engine, dir)
    }

    fn record(key: HomeKey, step: Step) -> Takeover {
        Takeover {
            v: takeover::TAKEOVER_VERSION,
            step,
            old_home: Some(OLD.to_string()),
            new_home: NEW.to_string(),
            by: "ada".to_string(),
            started_at: "2026-12-28T10:00:00Z".to_string(),
            branch: None,
            set_aside: None,
            commit: None,
            files: 0,
            key,
        }
    }

    #[tokio::test]
    async fn only_a_takeover_waits_for_a_reflection_that_is_off() {
        let tmp = tempfile::tempdir().unwrap();
        let (engine, _) = engine_with_eng(tmp.path()).await;
        let refused = engine
            .takeover_may_work("eng", HomeKey::Reflection)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("is switched off"), "{refused}");
        engine
            .takeover_may_work("eng", HomeKey::Evolve)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_step_is_saved_in_the_record_of_its_own_home() {
        let tmp = tempfile::tempdir().unwrap();
        let (engine, dir) = engine_with_eng(tmp.path()).await;
        for key in HomeKey::ALL {
            takeover::save(&dir, &record(key, Step::ChangingHome)).unwrap();
        }
        let next = record(HomeKey::Evolve, Step::SendingHome);
        assert!(
            engine
                .move_takeover_step(&dir, &Step::ChangingHome, &next)
                .unwrap()
        );
        let step = |key| takeover::read_move(&dir, key).unwrap().unwrap().step;
        assert_eq!(step(HomeKey::Evolve), Step::SendingHome);
        assert_eq!(step(HomeKey::Reflection), Step::ChangingHome);

        // The end of one leaves the other's error and wait alone.
        let now = Instant::now();
        for key in HomeKey::ALL {
            engine.settle_takeover_step("eng", key, &Err(went_on(key, "eng")), now);
        }
        engine
            .end_takeover_unchanged("eng", &dir, &next, Step::Declined)
            .unwrap();
        assert_eq!(step(HomeKey::Evolve), Step::Declined);
        assert_eq!(step(HomeKey::Reflection), Step::ChangingHome);
        assert!(engine.takeovers.move_errors.lock().unwrap().is_empty());
        assert!(engine.restore_errors.lock().unwrap().contains_key("eng"));
        assert!(!engine.takeovers.waits("eng", HomeKey::Evolve, now));
        assert!(engine.takeovers.waits("eng", HomeKey::Reflection, now));
    }

    #[tokio::test]
    async fn the_error_of_an_evolve_move_goes_with_a_rename_and_a_removal() {
        let tmp = tempfile::tempdir().unwrap();
        let (engine, dir) = engine_with_eng(tmp.path()).await;
        let errors = || engine.takeovers.move_errors.lock().unwrap().clone();
        let failed = Err(went_on(HomeKey::Evolve, "eng"));
        engine.settle_takeover_step("eng", HomeKey::Evolve, &failed, Instant::now());
        assert!(engine.restore_errors.lock().unwrap().is_empty());
        let (lines, capture) = crate::failure_watch::tests::capture();
        engine.rename_restore_schedule("eng", "ops");
        drop(capture);
        let lines = lines.take();
        assert!(lines.is_empty(), "nothing recovered: {lines:?}");
        assert_eq!(errors().keys().collect::<Vec<_>>(), ["ops"]);
        engine.rename_restore_schedule("ops", "eng");

        for key in HomeKey::ALL {
            takeover::save(&dir, &record(key, Step::ChangingHome)).unwrap();
        }
        engine.drop_reflection_takeover("eng", None).await;
        assert!(errors().is_empty());
        for key in HomeKey::ALL {
            assert_eq!(takeover::read_move(&dir, key).unwrap(), None, "{key:?}");
            assert!(!engine.takeovers.waits("eng", key, Instant::now()));
        }
    }
}
