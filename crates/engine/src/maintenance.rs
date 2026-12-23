//! The maintenance state file: the small throttle record that tells a Stop
//! hook whether this machine owes the human a consolidation sweep.
//!
//! One JSON file, `<state_dir>/hooks/maintenance.json`, holding which domains
//! were written by a human since the last sweep, when that backlog started,
//! when a sweep last ran and when the human was last nudged about it. It is
//! machine state rather than knowledge: nothing here is ever an engram, it
//! never syncs anywhere and deleting it costs at most one delayed nudge.
//!
//! The writers, all outside this module:
//!
//! - the REST write handlers (`crate::rest::engrams`), which mark a domain
//!   pending when a human creates, saves or retires an engram in it;
//! - the evolve run recorder (`Engine::evolve_engrams`), which stamps
//!   `last_run_at` and drops the swept domains from the pending list - or,
//!   when the sweep named no scope at all and so covered every registered
//!   domain, empties that list outright;
//! - the Stop hook, which reads the file to decide whether to nudge, starts
//!   the machine's clock with [`record_first_seen`] on its very first call and
//!   stamps `last_nudge_at` with [`record_nudge`] when it asks.
//! - the daemon's reflect count tick (`Engine::record_reflect_counts`), which
//!   replaces `reflect_open` with the open reflect items it counted, and the
//!   Stop hook's reflect ask, which stamps `last_reflect_nudge_at` with
//!   [`record_reflect_nudge`].
//!
//! Every one of them writes through a recorder here rather than saving a state
//! it loaded earlier, and that is a correctness rule rather than a convention:
//! a caller that decides between its read and its write - the Stop hook is the
//! one that does - would otherwise install the file as it was before the
//! decision and erase whatever landed meanwhile.
//!
//! Concurrency has two halves, and only one of them is last-write-wins.
//!
//! Within this process every write - load, merge, encode, install - runs under
//! `WRITE_LOCK`, a plain mutex held for the few microseconds the sequence
//! takes and never across an `.await`. That is not tidiness: the atomic write
//! underneath ([`crystalline_core::config::save_bytes`]) names its temporary
//! sibling after the process id alone, so two writers in one process share one
//! temporary path, and two unsynchronized handlers could interleave their
//! truncating writes into it and rename the splice into place. The lock is
//! what makes "the file a reader sees is one writer's complete bytes" true
//! here; the rename itself is what makes it true against a reader.
//!
//! Across processes it stays last-write-wins, and deliberately so. Two
//! installs writing at the same instant can lose one of the two merges - the
//! temporary names differ, so the loser is a whole coherent file rather than a
//! splice - and the loser costs a nudge that arrives one session later. The
//! alternative, a lock file around a throttle record, would let a stuck lock
//! block the write path it exists to annotate.
//!
//! For the same reason every writer treats failure as log-and-continue.
//! [`record_pending`], [`record_run`], [`record_nudge`] and
//! [`record_first_seen`] swallow their errors at
//! `tracing::debug` and nothing louder: a knowledge write that succeeded must
//! never be reported as failed because a throttle record could not be
//! updated.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crystalline_core::config::{self, ConfigError};
use crystalline_core::time::{self, Stamp};
use serde::{Deserialize, Serialize};

/// The file name under the state directory's `hooks` folder.
pub const MAINTENANCE_FILE: &str = crystalline_core::config::write_fence::MAINTENANCE_FILE;

/// The folder the hook-facing state files live in, beside the daemon's own
/// state rather than mixed into it. The same folder the Stop hook already
/// keeps its per-session files in (`crates/cli/src/hook.rs`), which is why a
/// per-machine file here needs a fixed name rather than a session id.
const HOOKS_DIR: &str = "hooks";

/// The schema version [`save`] stamps. A reader that finds a higher one is
/// reading a file a newer install wrote; every field is optional, so the
/// worst case is a nudge decided on fewer facts than the writer had.
const STATE_VERSION: u32 = 1;

/// How long one kind of MCP nudge stays quiet for one identity after it was
/// carried on a write receipt: four hours.
///
/// Shorter than the Stop hook's day ([`crate::maintenance`] is shared with it)
/// because the surfaces differ. The hook speaks once at the end of a person's
/// session; a write receipt speaks to an agent mid-task, and an agent that
/// works through a morning, shares, and then works through an afternoon should
/// meet the ask again in the afternoon rather than once a day.
pub const MCP_NUDGE_COOLDOWN_HOURS: i64 = 4;

/// Which ride-along a write receipt carried. One throttle record per kind per
/// identity, so an agent that was asked to share is still asked to sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NudgeKind {
    /// "This work is not shared yet."
    Share,
    /// "Knowledge maintenance is due."
    Evolve,
    /// "A Reflection has open items."
    Reflect,
}

impl NudgeKind {
    /// The word this kind is keyed by in [`MaintenanceState::mcp_nudges`].
    /// Stable, because it is written to a file an older install reads.
    fn word(self) -> &'static str {
        match self {
            NudgeKind::Share => "share",
            NudgeKind::Evolve => "evolve",
            NudgeKind::Reflect => "reflect",
        }
    }
}

/// The key one kind-and-identity pair is recorded under: `<kind>:<identity>`.
///
/// The identity half is the account an HTTP call authenticated as, or the
/// instance key a stdio session stands in with (see
/// [`crate::nudge::identity_key`]). A colon cannot appear in the kind, so the
/// first one splits the key and an identity carrying colons of its own is
/// still one key.
fn nudge_key(kind: NudgeKind, identity: &str) -> String {
    format!("{}:{identity}", kind.word())
}

/// Whether `kind` is due for `identity` at `now`.
///
/// Due when nothing was ever recorded for that pair, and again once
/// [`MCP_NUDGE_COOLDOWN_HOURS`] have passed since the last one. A stamp in the
/// future suppresses the ask until the clock passes it, deliberately unclamped
/// for the reason the Stop hook's own throttle gives: a record that reads as
/// nonsense costs delayed asks rather than an ask decided on a stamp nobody
/// wrote.
pub fn mcp_nudge_due(
    state: &MaintenanceState,
    kind: NudgeKind,
    identity: &str,
    now: Stamp,
) -> bool {
    match state.mcp_nudges.get(&nudge_key(kind, identity)) {
        Some(last) => now.since(*last) >= time::hours(MCP_NUDGE_COOLDOWN_HOURS),
        None => true,
    }
}

/// What this machine owes the human, and when it last said so.
///
/// Every field is `#[serde(default)]` so a file written by any version of
/// this struct loads, and so a truncated or hand-edited file degrades to the
/// fields it still carries rather than to nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenanceState {
    /// The schema version, `1` for everything [`save`] writes.
    #[serde(default)]
    pub v: u32,
    /// The domains a human has written to since the last sweep, in the order
    /// they were first written to. Never duplicated.
    #[serde(default)]
    pub pending_domains: Vec<String>,
    /// When the current backlog started: the moment the first domain of this
    /// round went pending, not the most recent one. It is what a "the backlog
    /// is getting old" nudge measures against.
    #[serde(default, with = "time::serde::stamp_option")]
    pub pending_since: Option<Stamp>,
    /// When a consolidation sweep last ran on this machine.
    #[serde(default, with = "time::serde::stamp_option")]
    pub last_run_at: Option<Stamp>,
    /// When the human was last nudged about the backlog. Written by the Stop
    /// hook through [`record_nudge`], which is the only thing that nudges.
    #[serde(default, with = "time::serde::stamp_option")]
    pub last_nudge_at: Option<Stamp>,
    /// When this file was first written on this machine. Written by the Stop
    /// hook through [`record_first_seen`], which owns it: the other recorders
    /// round-trip it untouched, so a human write is never the thing that starts
    /// the clock.
    #[serde(default, with = "time::serde::stamp_option")]
    pub first_seen: Option<Stamp>,
    /// When each MCP nudge was last carried on a write receipt, keyed
    /// `<kind>:<identity>` (see `nudge_key`). Written by
    /// [`record_mcp_nudge`], read by [`mcp_nudge_due`], and untouched by every
    /// other recorder here.
    ///
    /// A map rather than two stamps because the cadence is per person: two
    /// agents writing through one daemon each meet the ask once, and neither
    /// spends the other's quiet hours. Ordered, so the file's bytes do not
    /// depend on hashing.
    #[serde(default, with = "time::serde::stamp_map")]
    pub mcp_nudges: BTreeMap<String, Stamp>,
    /// Open reflect items per domain whose Reflection is on here, as the
    /// daemon last counted them for the machine owner
    /// (`Engine::record_reflect_counts`, every `REFLECT_COUNT_HEARTBEAT`). Zero
    /// counts are left out. The hooks read it; a server narrows it to the
    /// domains each account curates before it answers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reflect_open: BTreeMap<String, u64>,
    /// When the Stop hook last asked for the Reflection queue. Written by
    /// [`record_reflect_nudge`], read by the hook's own cooldown. Always this
    /// machine's, for its own and its mounted domains, like `last_nudge_at`.
    #[serde(default, with = "time::serde::stamp_option")]
    pub last_reflect_nudge_at: Option<Stamp>,
}

/// What a connected Crystalline's Stop hook asks this server for
/// (`hook_status` on `POST /api/v1/ctl`): one member per nudge the hook can
/// raise.
///
/// **Shaped to grow.** Reflection (0.26.0) adds the `reflect` member beside
/// `evolve`. Every member is `#[serde(default)]` and unknown members are
/// ignored, so an older client reading a newer server skips what it does not
/// know and a newer client reading an older server sees nothing due there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookStatus {
    /// The evolve nudge's server half.
    #[serde(default)]
    pub evolve: EvolveStatus,
    /// The reflect nudge's server half (0.26.0). Absent in a 0.23.0 answer
    /// or cache, which reads as nothing open.
    #[serde(default)]
    pub reflect: ReflectStatus,
    /// The share nudge's server half (0.39.0): the team domains the caller
    /// may share there that hold substantive unshared changes, as a write
    /// receipt's share ask counts them on that server. Absent in an older
    /// answer or cache, which reads as nothing to share.
    #[serde(default)]
    pub unshared: Vec<UnsharedDomain>,
    /// The domains the caller may see there that ship artifacts to
    /// provision and that the caller's account has not decided on (0.39.0),
    /// by the server's names, for a connected machine's session start.
    /// Absent in an older answer or cache, which reads as none.
    #[serde(default)]
    pub undecided: Vec<String>,
}

/// One team domain's unshared work on a server, for [`HookStatus::unshared`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsharedDomain {
    /// The domain, by the server's name.
    pub domain: String,
    /// Its substantive unshared changes.
    pub changes: usize,
}

/// The server half of the evolve nudge: the backlog of human writes and the
/// last sweep, narrowed to the domains the caller may see. The cooldown
/// (`last_nudge_at`) and the quiet first week (`first_seen`) stay on the
/// client's machine, in its own `maintenance.json`, and the client appends
/// `pending_domains` to its own backlog
/// ([`MaintenanceState::with_remote_pending`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvolveStatus {
    /// Domains a human wrote to since the last sweep, that the caller may see.
    #[serde(default)]
    pub pending_domains: Vec<String>,
    /// When the backlog started. Null whenever the caller's own pending list
    /// is empty: the record keeps one time for the whole backlog, so a time
    /// beside an empty list would tell a caller that somebody wrote to a
    /// domain it cannot see.
    #[serde(default, with = "time::serde::stamp_option")]
    pub pending_since: Option<Stamp>,
    /// When a sweep last ran on the server. A global sweep time, not narrowed
    /// to the caller's domains: it says nothing about any one domain.
    #[serde(default, with = "time::serde::stamp_option")]
    pub last_run_at: Option<Stamp>,
}

/// The server half of the reflect nudge: open reflect items per domain whose
/// Reflection the caller curates. The cooldown (`last_reflect_nudge_at`)
/// stays on the client's machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflectStatus {
    /// Domain name to open item count, zero counts left out.
    #[serde(default)]
    pub domains: BTreeMap<String, u64>,
}

impl ReflectStatus {
    /// The recorded counts, narrowed to `curated`.
    pub fn from_state(state: &MaintenanceState, curated: &BTreeSet<String>) -> ReflectStatus {
        ReflectStatus {
            domains: state
                .reflect_open
                .iter()
                .filter(|(domain, _)| curated.contains(domain.as_str()))
                .map(|(domain, n)| (domain.clone(), *n))
                .collect(),
        }
    }
}

impl HookStatus {
    /// The status `state` implies for a caller who may see `visible`.
    pub fn from_state(
        state: &MaintenanceState,
        visible: &std::collections::HashSet<String>,
    ) -> HookStatus {
        let pending_domains: Vec<String> = state
            .pending_domains
            .iter()
            .filter(|d| visible.contains(d.as_str()))
            .cloned()
            .collect();
        let pending_since = if pending_domains.is_empty() {
            None
        } else {
            state.pending_since
        };
        HookStatus {
            evolve: EvolveStatus {
                pending_domains,
                pending_since,
                last_run_at: state.last_run_at,
            },
            // Filled by the caller, which knows whose curate right to narrow
            // by.
            reflect: ReflectStatus::default(),
            // Filled by the caller, which knows whose share right to narrow
            // by.
            unshared: Vec::new(),
            // Filled by the caller, which knows whose decisions to read.
            undecided: Vec::new(),
        }
    }
}

impl MaintenanceState {
    /// The state the Stop hook decides from on a machine with connected
    /// servers: this machine's backlog with every server's pending domains
    /// appended (already translated to their local names, never twice), and
    /// this machine's own cooldown, quiet week and weekly clock (decision D4).
    pub fn with_remote_pending(&self, remote: &[String]) -> MaintenanceState {
        let mut merged = self.clone();
        for domain in remote {
            if !merged.pending_domains.contains(domain) {
                merged.pending_domains.push(domain.clone());
            }
        }
        merged
    }
}

/// The maintenance state path, `<state_dir>/hooks/maintenance.json`.
///
/// Errors only when the state directory itself cannot be resolved, which is a
/// broken environment rather than a missing file: the file not existing yet is
/// the normal first-run case and [`load`] answers it with a fresh state.
pub fn path() -> Result<PathBuf, ConfigError> {
    Ok(config::state_dir()?.join(HOOKS_DIR).join(MAINTENANCE_FILE))
}

/// The stored state, or a fresh one on any failure: no state directory, no
/// file, an unreadable file, or bytes that are not this schema.
///
/// Deliberately infallible. Every caller wants the same thing from a failure -
/// treat this machine as owing nothing yet - and a corrupt file heals on the
/// next write rather than blocking it.
pub fn load() -> MaintenanceState {
    match path() {
        Ok(p) => load_from(&p),
        Err(e) => {
            tracing::debug!("maintenance state path unresolved: {e}");
            MaintenanceState::default()
        }
    }
}

/// Write the state atomically, stamping the current schema version.
///
/// The error type is [`ConfigError`] rather than a bare unit so a caller that
/// does care (the hook's own diagnostics) can say what went wrong; every
/// caller in this crate discards it.
pub fn save(state: &MaintenanceState) -> Result<(), ConfigError> {
    save_to(&path()?, state)
}

/// Mark `domain` as carrying human writes that no sweep has looked at yet.
///
/// Load, merge, save: the domain joins the pending list if it is not already
/// there and `pending_since` is set only when the backlog was empty, so a
/// second write to the same domain never resets the age of the backlog.
/// Failures are logged at debug and swallowed - the write this annotates has
/// already landed.
pub fn record_pending(domain: &str) {
    if let Err(e) = path().and_then(|p| record_pending_at(&p, domain)) {
        tracing::debug!("maintenance state not marked pending for '{domain}': {e}");
    }
}

/// Record that a consolidation sweep just ran over `swept_domains`.
///
/// Stamps `last_run_at`, drops exactly the swept domains from the pending list
/// and clears `pending_since` once the list empties. A sweep scoped to one
/// domain therefore settles that domain and leaves the rest of the backlog
/// standing, with its original age intact. Failures are logged at debug and
/// swallowed, for the same reason [`record_pending`] swallows them.
pub fn record_run(swept_domains: &[String]) {
    if let Err(e) = path().and_then(|p| record_run_at(&p, swept_domains)) {
        tracing::debug!("maintenance state not stamped with the sweep: {e}");
    }
}

/// Record that a consolidation sweep just ran over the whole install.
///
/// The unscoped counterpart of [`record_run`]: it stamps `last_run_at` and
/// empties the pending list outright rather than subtracting a scope from it.
/// That difference is what heals the file. A sweep with no scope looked at
/// every registered domain, so any name still standing afterwards is one no
/// scope can ever cover again (a domain a human wrote to and then
/// unregistered), and subtracting the swept set would leave it pending for
/// ever, with the Stop hook naming a ghost once a day. Failures are logged at
/// debug and swallowed, like every writer here.
pub fn record_run_unscoped() {
    if let Err(e) = path().and_then(|p| record_run_unscoped_at(&p)) {
        tracing::debug!("maintenance state not stamped with the full sweep: {e}");
    }
}

/// Record that the human was nudged about the backlog at `now`.
///
/// The Stop hook's half of the file, and the reason it is a recorder rather
/// than a save: the hook reads the state, decides whether to ask and only then
/// stamps, and a `record_pending` from the daemon can land inside that gap.
/// Writing the whole state the hook had read would erase it; stamping the one
/// field under the lock cannot. `now` is the caller's instant, the same one the
/// decision was made against, rather than a fresh clock read. Failures are
/// logged at debug and swallowed, like every writer here.
pub fn record_nudge(now: Stamp) {
    if let Err(e) = path().and_then(|p| record_nudge_at(&p, now)) {
        tracing::debug!("maintenance state not stamped with the nudge: {e}");
    }
}

/// Start this machine's clock at `now`, unless it is already running.
///
/// The other half of what the Stop hook owns: the first hook call this machine
/// ever makes seeds [`MaintenanceState::first_seen`], which is what the weekly
/// arm measures against until a sweep is recorded. Merging rather than saving
/// for exactly the reason [`record_nudge`] does, and a no-op once the stamp
/// exists, so a later call never restarts the quiet week. Failures are logged
/// at debug and swallowed.
pub fn record_first_seen(now: Stamp) {
    if let Err(e) = path().and_then(|p| record_first_seen_at(&p, now)) {
        tracing::debug!("maintenance state clock not started: {e}");
    }
}

/// Record that `kind` was carried on a write receipt for `identity` at the
/// current instant.
///
/// The MCP half of this file, stamped through a recorder for exactly the
/// reason [`record_nudge`] is: the trailer decides between its read and its
/// write, and a `record_pending` from a human's Fluid write landing inside
/// that gap has to survive.
///
/// Resolves the machine's own state directory, like every public recorder
/// here - and that is the whole of what it adds. **Nothing in this workspace
/// calls it today**: the one writer, the receipt trailer, records against the
/// engine's state directory instead (`crate::nudge`), which is the same file in
/// production and a test's own temporary one under test. It stands as the entry
/// point for a caller that has no engine to ask - another process on this
/// machine, the way the Stop hook reaches [`record_nudge`] - and a reader
/// looking for what writes this field should read `record_mcp_nudge_at`.
pub fn record_mcp_nudge(kind: NudgeKind, identity: &str) {
    if let Err(e) = path().and_then(|p| record_mcp_nudge_at(&p, kind, identity, time::now())) {
        tracing::debug!("maintenance state not stamped with the mcp nudge: {e}");
    }
}

/// Stamp the Stop hook's reflect ask at `now`. A recorder rather than a save
/// for the reason [`record_nudge`] is one; failures are logged at debug and
/// swallowed.
pub fn record_reflect_nudge(now: Stamp) {
    if let Err(e) = path().and_then(|p| record_reflect_nudge_at(&p, now)) {
        tracing::debug!("maintenance state not stamped with the reflect nudge: {e}");
    }
}

/// Record the open reflect counts under `state_dir`, replacing the whole map.
/// Failures are swallowed like every recorder's: a missed record costs a
/// late nudge, never a failed tick.
pub(crate) fn record_reflect_open_under(state_dir: &Path, counts: &BTreeMap<String, u64>) {
    if let Err(e) = record_reflect_open_at(&path_under(state_dir), counts) {
        tracing::debug!("maintenance state not stamped with the reflect counts: {e}");
    }
}

// --- path-taking internals ---------------------------------------------------
//
// The functions above resolve `path()` and swallow; these do the work
// against an explicit file, which is what the unit tests drive so they need
// neither the real state directory nor a process-global environment override.

/// [`load`] against an explicit file.
fn load_from(path: &Path) -> MaintenanceState {
    let Ok(bytes) = std::fs::read(path) else {
        return MaintenanceState::default();
    };
    match serde_json::from_slice(&bytes) {
        Ok(state) => state,
        Err(e) => {
            tracing::debug!("maintenance state at {} did not parse: {e}", path.display());
            MaintenanceState::default()
        }
    }
}

/// Serializes this process's writers. Held across the whole load-merge-write
/// sequence and never across an `.await`, which is why every function that
/// takes it is synchronous and stays that way.
///
/// Poisoning is ignored (`unwrap_or_else(PoisonError::into_inner)`): a writer
/// that panicked mid-sequence installed nothing, since the install is one
/// rename of a fully written temporary file, so the next writer's own
/// load-merge starts from a coherent file. Aborting the whole daemon over a
/// throttle record would be the larger failure by far.
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Take [`WRITE_LOCK`], ignoring poisoning.
fn write_lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// [`save`] against an explicit file, under [`WRITE_LOCK`].
fn save_to(path: &Path, state: &MaintenanceState) -> Result<(), ConfigError> {
    let _write = write_lock();
    write_locked(path, state)
}

/// Encode and install one state. The caller must already hold [`WRITE_LOCK`],
/// which is why this is separate from [`save_to`]: the recorders below hold it
/// across their load-merge, and a second acquisition here would deadlock on a
/// mutex that is not reentrant.
fn write_locked(path: &Path, state: &MaintenanceState) -> Result<(), ConfigError> {
    let stamped = MaintenanceState {
        v: STATE_VERSION,
        ..state.clone()
    };
    // Compact, like the per-session files the Stop hook already writes beside
    // this one. A serialization failure is impossible for this struct, so it
    // is reported as invalid data at the path rather than given an error
    // variant of its own.
    let bytes = serde_json::to_vec(&stamped).map_err(|source| ConfigError::Io {
        path: path.display().to_string(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, source),
    })?;
    config::save_bytes(path, &bytes)
}

/// [`record_pending`] against an explicit file. The read and the write are one
/// critical section, so a concurrent recorder in this process merges onto what
/// this one installed rather than onto what it read.
fn record_pending_at(path: &Path, domain: &str) -> Result<(), ConfigError> {
    let _write = write_lock();
    let mut state = load_from(path);
    if !state.pending_domains.iter().any(|d| d == domain) {
        state.pending_domains.push(domain.to_string());
    }
    if state.pending_since.is_none() {
        state.pending_since = Some(time::now());
    }
    write_locked(path, &state)
}

/// [`record_run`] against an explicit file, one critical section like
/// [`record_pending_at`].
fn record_run_at(path: &Path, swept_domains: &[String]) -> Result<(), ConfigError> {
    let _write = write_lock();
    let mut state = load_from(path);
    state.last_run_at = Some(time::now());
    state
        .pending_domains
        .retain(|d| !swept_domains.iter().any(|swept| swept == d));
    if state.pending_domains.is_empty() {
        state.pending_since = None;
    }
    write_locked(path, &state)
}

/// [`record_nudge`] against an explicit file, one critical section like the
/// recorders above. `now` comes from the caller rather than the clock because
/// the hook decided at a particular instant and stamps that same one.
fn record_nudge_at(path: &Path, now: Stamp) -> Result<(), ConfigError> {
    let _write = write_lock();
    let mut state = load_from(path);
    state.last_nudge_at = Some(now);
    write_locked(path, &state)
}

/// [`record_reflect_nudge`] against an explicit file, one critical section like
/// [`record_nudge_at`].
fn record_reflect_nudge_at(path: &Path, now: Stamp) -> Result<(), ConfigError> {
    let _write = write_lock();
    let mut state = load_from(path);
    state.last_reflect_nudge_at = Some(now);
    write_locked(path, &state)
}

/// [`record_reflect_open_under`] against an explicit file, one critical
/// section like the recorders above. An unchanged map writes nothing, so a
/// count tick with nothing new leaves the file's bytes alone.
fn record_reflect_open_at(path: &Path, counts: &BTreeMap<String, u64>) -> Result<(), ConfigError> {
    let _write = write_lock();
    let mut state = load_from(path);
    if state.reflect_open == *counts {
        return Ok(());
    }
    state.reflect_open = counts.clone();
    write_locked(path, &state)
}

/// [`record_first_seen`] against an explicit file, one critical section like
/// the recorders above. The check is inside it too: the first writer to reach
/// this wins, and a later one leaves the stamp it finds alone.
fn record_first_seen_at(path: &Path, now: Stamp) -> Result<(), ConfigError> {
    let _write = write_lock();
    let mut state = load_from(path);
    if state.first_seen.is_some() {
        return Ok(());
    }
    state.first_seen = Some(now);
    write_locked(path, &state)
}

/// The maintenance file under an explicit state directory, which is how the
/// daemon reaches the same file [`path`] resolves without reading the process
/// environment a second time.
pub(crate) fn path_under(state_dir: &Path) -> PathBuf {
    state_dir.join(HOOKS_DIR).join(MAINTENANCE_FILE)
}

/// [`load`] against an explicit state directory, with the same infallible
/// degrade-to-fresh contract.
pub(crate) fn load_under(state_dir: &Path) -> MaintenanceState {
    load_from(&path_under(state_dir))
}

/// [`record_mcp_nudge`] against an explicit file, one critical section like the
/// recorders above. `now` comes from the caller because the trailer decided at
/// a particular instant and stamps that same one.
pub(crate) fn record_mcp_nudge_at(
    path: &Path,
    kind: NudgeKind,
    identity: &str,
    now: Stamp,
) -> Result<(), ConfigError> {
    let _write = write_lock();
    let mut state = load_from(path);
    state.mcp_nudges.insert(nudge_key(kind, identity), now);
    write_locked(path, &state)
}

/// [`record_run_unscoped`] against an explicit file, one critical section like
/// the two recorders above.
fn record_run_unscoped_at(path: &Path) -> Result<(), ConfigError> {
    let _write = write_lock();
    let mut state = load_from(path);
    state.last_run_at = Some(time::now());
    state.pending_domains.clear();
    state.pending_since = None;
    write_locked(path, &state)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `maintenance.json` files written by 0.33.0, frozen:
    /// every stamp, the nudge map and the counts load, and writing them back
    /// gives the same bytes. A file that stopped loading would reset to
    /// nothing without a word and lose the nudge cooldowns.
    #[test]
    fn a_state_file_from_0_33_0_round_trips_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MAINTENANCE_FILE);
        for written in [
            r#"{"v":1,"pending_domains":["eng","ops"],"pending_since":"2027-01-15T08:00:00Z","last_run_at":"2027-01-03T18:13:20.120Z","last_nudge_at":"2027-01-16T11:46:40.123456789Z","first_seen":"2026-09-21T14:13:20.123456Z","mcp_nudges":{"capture:human:ada":"2027-01-17T15:33:20Z","evolve:agent:bot":"2027-01-17T15:33:21.500Z"},"reflect_open":{"eng":3},"last_reflect_nudge_at":"2027-01-18T19:20:00Z"}"#,
            r#"{"v":1,"pending_domains":[],"pending_since":null,"last_run_at":null,"last_nudge_at":null,"first_seen":null,"mcp_nudges":{},"last_reflect_nudge_at":null}"#,
        ] {
            std::fs::write(&path, written).unwrap();
            let state = load_from(&path);
            assert_eq!(state.v, 1, "{written}");
            save_to(&path, &state).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
        }
        let state = load_from(&path);
        assert_eq!(
            state,
            MaintenanceState {
                v: 1,
                ..MaintenanceState::default()
            }
        );
        std::fs::write(
            &path,
            r#"{"v":1,"pending_domains":["eng"],"pending_since":"2027-01-15T08:00:00Z","last_run_at":null,"last_nudge_at":"2027-01-16T11:46:40.123456789Z","first_seen":null,"mcp_nudges":{"capture:human:ada":"2027-01-17T15:33:20Z"},"last_reflect_nudge_at":null}"#,
        )
        .unwrap();
        let state = load_from(&path);
        assert_eq!(state.pending_domains, ["eng"]);
        assert_eq!(state.pending_since, Stamp::from_unix(1_800_000_000, 0));
        assert_eq!(
            state.last_nudge_at,
            Stamp::from_unix(1_800_100_000, 123_456_789)
        );
        assert_eq!(
            state.mcp_nudges.get("capture:human:ada"),
            Stamp::from_unix(1_800_200_000, 0).as_ref()
        );
    }

    #[test]
    fn hook_status_names_only_what_the_caller_may_see() {
        let state = MaintenanceState {
            pending_domains: vec!["open".to_string(), "lab".to_string()],
            pending_since: Stamp::from_unix(1_800_000_000, 0),
            last_run_at: Stamp::from_unix(1_799_000_000, 0),
            last_nudge_at: Stamp::from_unix(1_800_100_000, 0),
            first_seen: Stamp::from_unix(1_790_000_000, 0),
            ..MaintenanceState::default()
        };
        let visible: std::collections::HashSet<String> = ["open".to_string()].into();
        let status = HookStatus::from_state(&state, &visible);
        assert_eq!(status.evolve.pending_domains, vec!["open".to_string()]);
        assert_eq!(status.evolve.last_run_at, state.last_run_at);
        let json = serde_json::to_value(&status).unwrap();
        assert!(
            json["evolve"].get("last_nudge_at").is_none()
                && json["evolve"].get("first_seen").is_none(),
            "the cooldown and the quiet week are the client's own: {json}"
        );
    }

    /// Decision D4: the servers' backlogs join this machine's; the cooldown,
    /// the quiet week and the weekly clock stay this machine's own.
    #[test]
    fn the_remote_backlog_is_appended_and_the_clocks_stay_local() {
        let local = MaintenanceState {
            pending_domains: vec!["notes".to_string(), "jordi-acme".to_string()],
            last_run_at: Stamp::from_unix(1, 0),
            last_nudge_at: Stamp::from_unix(1_800_100_000, 0),
            first_seen: Stamp::from_unix(1_790_000_000, 0),
            ..MaintenanceState::default()
        };
        let merged = local.with_remote_pending(&["jordi-acme".to_string(), "runbooks".to_string()]);
        assert_eq!(
            merged.pending_domains,
            vec![
                "notes".to_string(),
                "jordi-acme".to_string(),
                "runbooks".to_string()
            ],
            "appended in order, never twice"
        );
        assert_eq!(merged.last_run_at, local.last_run_at);
        assert_eq!(merged.last_nudge_at, local.last_nudge_at);
        assert_eq!(merged.first_seen, local.first_seen);
    }

    /// A write to a domain the caller cannot see leaves no trace in its
    /// answer: no pending time, so the same answer and the same etag.
    #[test]
    fn a_hidden_pending_domain_leaves_no_pending_since() {
        let visible: std::collections::HashSet<String> = ["open".to_string()].into();
        let before = HookStatus::from_state(&MaintenanceState::default(), &visible);
        let after = HookStatus::from_state(
            &MaintenanceState {
                pending_domains: vec!["lab".to_string()],
                pending_since: Stamp::from_unix(1_800_000_000, 0),
                ..MaintenanceState::default()
            },
            &visible,
        );
        assert_eq!(after.evolve.pending_since, None);
        assert_eq!(before, after);
    }

    /// A newer server's extra member (Part B's `reflect`) and an older
    /// server's missing one both read cleanly.
    #[test]
    fn hook_status_tolerates_members_it_does_not_know_and_missing_ones() {
        let newer: HookStatus =
            serde_json::from_str(r#"{"evolve":{"pending_domains":["a"]},"reflect":{"open":3}}"#)
                .unwrap();
        assert_eq!(newer.evolve.pending_domains, vec!["a".to_string()]);
        let older: HookStatus = serde_json::from_str("{}").unwrap();
        assert_eq!(older, HookStatus::default());
    }

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HOOKS_DIR).join(MAINTENANCE_FILE);
        (dir, path)
    }

    /// The file the public API resolves, spelled out: the hook that reads it
    /// from another process finds it by this shape and nothing else.
    #[test]
    fn the_path_is_the_hooks_folder_under_the_state_dir() {
        assert_eq!(
            path().unwrap(),
            config::state_dir()
                .unwrap()
                .join("hooks")
                .join("maintenance.json")
        );
    }

    /// No folder is set here on purpose: a test that forgets one must still
    /// stay out of the state folder of whoever runs it
    /// (`crystalline_core::config`'s test guard, on through this crate's
    /// dev-dependency).
    #[test]
    fn a_test_that_sets_no_folder_gets_a_temporary_one() {
        let path = path().unwrap();
        assert!(
            path.starts_with(std::env::temp_dir()),
            "{}: the guard takes a test binary to be one in a `deps` folder; \
             a cargo change of that layout breaks it",
            path.display()
        );
    }

    #[test]
    fn load_returns_fresh_on_missing_or_corrupt_file() {
        let (dir, path) = scratch();
        assert_eq!(load_from(&path), MaintenanceState::default());

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{ not json at all").unwrap();
        assert_eq!(load_from(&path), MaintenanceState::default());

        // Valid JSON of the wrong shape reads as fresh too rather than as a
        // half-filled state.
        std::fs::write(&path, b"[1, 2, 3]").unwrap();
        assert_eq!(load_from(&path), MaintenanceState::default());
        drop(dir);
    }

    #[test]
    fn record_pending_merges_domains_without_duplicates_and_sets_pending_since_once() {
        let (_dir, path) = scratch();

        record_pending_at(&path, "eng").unwrap();
        let first = load_from(&path);
        assert_eq!(first.v, STATE_VERSION);
        assert_eq!(first.pending_domains, vec!["eng".to_string()]);
        let started = first.pending_since.expect("the backlog started");

        record_pending_at(&path, "ops").unwrap();
        record_pending_at(&path, "eng").unwrap();
        let merged = load_from(&path);
        assert_eq!(
            merged.pending_domains,
            vec!["eng".to_string(), "ops".to_string()],
            "a domain joins once, in the order it was first written to"
        );
        assert_eq!(
            merged.pending_since,
            Some(started),
            "a later write must not reset the age of the backlog"
        );
        assert!(merged.last_run_at.is_none());
    }

    #[test]
    fn record_run_stamps_last_run_and_removes_exactly_the_swept_domains() {
        let (_dir, path) = scratch();
        record_pending_at(&path, "a").unwrap();
        record_pending_at(&path, "b").unwrap();
        let started = load_from(&path).pending_since.unwrap();

        record_run_at(&path, &["a".to_string()]).unwrap();
        let after_first = load_from(&path);
        assert_eq!(after_first.pending_domains, vec!["b".to_string()]);
        assert_eq!(
            after_first.pending_since,
            Some(started),
            "a partial sweep leaves the rest of the backlog at its original age"
        );
        let ran = after_first.last_run_at.expect("the sweep was stamped");

        record_run_at(&path, &["b".to_string()]).unwrap();
        let after_second = load_from(&path);
        assert!(after_second.pending_domains.is_empty());
        assert_eq!(
            after_second.pending_since, None,
            "an empty backlog has no age"
        );
        assert!(after_second.last_run_at.unwrap() >= ran);
    }

    /// A domain nobody marked pending is not invented by sweeping it, and a
    /// sweep over nothing still counts as a run.
    #[test]
    fn record_run_over_an_unpending_or_empty_scope_still_stamps_the_run() {
        let (_dir, path) = scratch();
        record_pending_at(&path, "eng").unwrap();

        record_run_at(&path, &["other".to_string()]).unwrap();
        let after = load_from(&path);
        assert_eq!(after.pending_domains, vec!["eng".to_string()]);
        assert!(after.last_run_at.is_some());

        record_run_at(&path, &[]).unwrap();
        assert_eq!(load_from(&path).pending_domains, vec!["eng".to_string()]);
    }

    /// An unscoped sweep looked at everything this install can reach, so it
    /// empties the backlog rather than subtracting a scope from it. The name
    /// outside the swept scope is the case that matters: a domain a human
    /// wrote to and then unregistered can never appear in any scope again, so
    /// subtracting would leave it pending for ever.
    #[test]
    fn record_run_unscoped_clears_the_whole_backlog_ghosts_included() {
        let (_dir, path) = scratch();
        record_pending_at(&path, "eng").unwrap();
        record_pending_at(&path, "ghost").unwrap();

        record_run_unscoped_at(&path).unwrap();

        let after = load_from(&path);
        assert!(
            after.pending_domains.is_empty(),
            "a full sweep settles the whole backlog: {:?}",
            after.pending_domains
        );
        assert_eq!(after.pending_since, None, "an empty backlog has no age");
        assert!(after.last_run_at.is_some(), "the run was stamped");
    }

    /// The Stop hook's stamp merges rather than overwrites. The hook reads the
    /// file, decides whether to ask, and only then stamps; a daemon-side
    /// `record_pending` landing inside that gap has to survive, which is the one
    /// thing a whole-file save of the state the hook read cannot do.
    #[test]
    fn record_nudge_keeps_a_domain_that_went_pending_after_the_hook_read() {
        let (_dir, path) = scratch();
        record_pending_at(&path, "seed").unwrap();

        // What the Stop hook reads before it decides.
        let read_by_the_hook = load_from(&path);
        assert_eq!(read_by_the_hook.pending_domains, vec!["seed".to_string()]);

        // A human writes through the daemon while the hook is still deciding.
        record_pending_at(&path, "landed-late").unwrap();

        let stamped = time::parse_lenient_stamp("2026-08-20T10:00:00Z").unwrap();
        record_nudge_at(&path, stamped).unwrap();

        let after = load_from(&path);
        assert_eq!(after.last_nudge_at, Some(stamped), "the ask was stamped");
        assert_eq!(
            after.pending_domains,
            vec!["seed".to_string(), "landed-late".to_string()],
            "the domain that went pending during the decision must survive the stamp"
        );
        assert_eq!(
            after.pending_since, read_by_the_hook.pending_since,
            "the backlog keeps its original age"
        );
    }

    /// The machine's clock starts once and merges like the stamp above: a
    /// second call leaves the first instant standing, and neither call touches
    /// a backlog recorded in between.
    #[test]
    fn record_first_seen_starts_the_clock_once_and_keeps_the_backlog() {
        let (_dir, path) = scratch();
        let first = time::parse_lenient_stamp("2026-08-01T09:00:00Z").unwrap();
        let later = time::parse_lenient_stamp("2026-08-20T09:00:00Z").unwrap();

        record_first_seen_at(&path, first).unwrap();
        assert_eq!(load_from(&path).first_seen, Some(first));

        record_pending_at(&path, "eng").unwrap();
        record_first_seen_at(&path, later).unwrap();

        let after = load_from(&path);
        assert_eq!(
            after.first_seen,
            Some(first),
            "a later call never restarts the quiet week"
        );
        assert_eq!(
            after.pending_domains,
            vec!["eng".to_string()],
            "seeding the clock never disturbs the backlog"
        );
    }

    /// Concurrent writers in one process never splice their bytes together and
    /// never lose a domain: the atomic write's temporary sibling is named after
    /// the process id alone, so two handlers writing at once would share one
    /// scratch path without [`WRITE_LOCK`] holding them apart.
    #[test]
    fn concurrent_writers_in_one_process_all_land() {
        let (_dir, path) = scratch();
        let domains: Vec<String> = (0..16).map(|i| format!("d{i}")).collect();

        std::thread::scope(|scope| {
            for domain in &domains {
                let path = path.clone();
                scope.spawn(move || record_pending_at(&path, domain).unwrap());
            }
        });

        let state = load_from(&path);
        assert_eq!(state.v, STATE_VERSION, "the file parsed as this schema");
        let mut landed = state.pending_domains.clone();
        landed.sort();
        let mut expected = domains.clone();
        expected.sort();
        assert_eq!(landed, expected, "every writer's domain survived");
    }

    /// The MCP throttle is per kind AND per identity, and it opens again once
    /// the cooldown has passed.
    #[test]
    fn a_nudge_is_due_once_per_cooldown_per_identity() {
        let (_dir, path) = scratch();
        let now = time::parse_lenient_stamp("2026-09-16T09:00:00Z").unwrap();

        let fresh = load_from(&path);
        assert!(mcp_nudge_due(&fresh, NudgeKind::Share, "ada", now));
        assert!(mcp_nudge_due(&fresh, NudgeKind::Evolve, "ada", now));

        record_mcp_nudge_at(&path, NudgeKind::Share, "ada", now).unwrap();
        let after = load_from(&path);
        assert!(
            !mcp_nudge_due(&after, NudgeKind::Share, "ada", now),
            "the same ask to the same person is throttled"
        );
        assert!(
            mcp_nudge_due(&after, NudgeKind::Evolve, "ada", now),
            "the other ask keeps its own cadence"
        );
        assert!(
            mcp_nudge_due(&after, NudgeKind::Share, "bob", now),
            "another person keeps their own cadence"
        );

        let inside = now + time::hours(MCP_NUDGE_COOLDOWN_HOURS) - time::minutes(1);
        assert!(!mcp_nudge_due(&after, NudgeKind::Share, "ada", inside));
        let past = now + time::hours(MCP_NUDGE_COOLDOWN_HOURS);
        assert!(
            mcp_nudge_due(&after, NudgeKind::Share, "ada", past),
            "once the cooldown has passed the ask is due again"
        );
    }

    #[test]
    fn save_round_trips_every_field() {
        let (_dir, path) = scratch();
        let state = MaintenanceState {
            // Deliberately not 1: `save` stamps the current version over
            // whatever a caller carried, which is the one field that does not
            // round-trip.
            v: 99,
            pending_domains: vec!["eng".to_string(), "ops".to_string()],
            pending_since: Some(time::parse_lenient_stamp("2026-08-01T10:00:00Z").unwrap()),
            last_run_at: Some(time::parse_lenient_stamp("2026-08-02T11:30:00Z").unwrap()),
            last_nudge_at: Some(time::parse_lenient_stamp("2026-08-03T12:45:00Z").unwrap()),
            first_seen: Some(time::parse_lenient_stamp("2026-07-01T09:15:00Z").unwrap()),
            mcp_nudges: BTreeMap::from([(
                "share:ada".to_string(),
                time::parse_lenient_stamp("2026-08-03T13:00:00Z").unwrap(),
            )]),
            reflect_open: BTreeMap::from([("eng".to_string(), 2)]),
            last_reflect_nudge_at: Some(time::parse_lenient_stamp("2026-08-04T08:00:00Z").unwrap()),
        };

        save_to(&path, &state).unwrap();
        let read_back = load_from(&path);
        assert_eq!(
            read_back,
            MaintenanceState {
                v: STATE_VERSION,
                ..state
            }
        );
        assert!(
            path.exists(),
            "the parent folder is created by the atomic write"
        );
    }
    #[test]
    fn the_reflect_status_names_only_the_reflections_the_caller_curates() {
        let state = MaintenanceState {
            reflect_open: BTreeMap::from([("eng".to_string(), 3), ("ops".to_string(), 1)]),
            last_reflect_nudge_at: Stamp::from_unix(1_800_000_000, 0),
            ..MaintenanceState::default()
        };
        let curated: BTreeSet<String> = ["eng".to_string()].into();
        let status = ReflectStatus::from_state(&state, &curated);
        assert_eq!(status.domains, BTreeMap::from([("eng".to_string(), 3)]));
        let json = serde_json::to_value(HookStatus {
            reflect: status,
            ..HookStatus::default()
        })
        .unwrap();
        // The whole member: the reflect cooldown is the client's own and
        // never rides in it.
        assert_eq!(
            json["reflect"],
            serde_json::json!({ "domains": { "eng": 3 } })
        );
    }

    /// A 0.23.0 server's answer and a 0.23.0 cache (no `reflect`) read as
    /// nothing open; a 0.26.0 answer reads in full.
    #[test]
    fn hook_status_with_and_without_the_reflect_member() {
        let old: HookStatus =
            serde_json::from_str(r#"{"evolve":{"pending_domains":["a"]}}"#).unwrap();
        assert_eq!(old.reflect, ReflectStatus::default());
        let new: HookStatus =
            serde_json::from_str(r#"{"evolve":{},"reflect":{"domains":{"eng":2}}}"#).unwrap();
        assert_eq!(
            new.reflect.domains,
            BTreeMap::from([("eng".to_string(), 2)])
        );
    }

    #[test]
    fn recording_the_counts_replaces_the_map_and_keeps_every_other_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_under(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"v":1,"pending_domains":["eng"],"reflect_open":{"gone":4}}"#,
        )
        .unwrap();
        record_reflect_open_at(&path, &BTreeMap::from([("eng".to_string(), 2)])).unwrap();
        let state = load_from(&path);
        assert_eq!(state.reflect_open, BTreeMap::from([("eng".to_string(), 2)]));
        assert_eq!(state.pending_domains, vec!["eng".to_string()]);
        record_reflect_open_at(&path, &BTreeMap::new()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("reflect_open"),
            "an empty map is not written: {text}"
        );
    }
}
