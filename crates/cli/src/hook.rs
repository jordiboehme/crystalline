//! `crystalline hook stop`: the once-per-session capture nudge.
//!
//! Static like `verify` and `prompt`: no database, service or daemon
//! connection is used, and a call completes in tens of milliseconds. A
//! harness (Claude Code, Codex) wires this to its Stop lifecycle event,
//! feeding it a small JSON payload over stdin; on the one call per session
//! that matters, a single line of JSON goes to stdout asking the agent to
//! review the conversation for durable learnings before it finishes. Which
//! fields that line carries depends on the harness, which the command names
//! itself through `--harness`: the harnesses honour different response
//! shapes, and only one of them has been measured (see [`stop_payload`]).
//! Every other call is silent: exit 0, empty stdout. This is not a style
//! preference, it is a correctness requirement - a harness that sees any
//! other output on a lifecycle hook's stdout can misinterpret it (Codex
//! rejects a plain-text Stop response outright), so a bail path never
//! prints a word, logs a warning or returns a nonzero exit code. A hook must
//! never be the reason a harness's turn breaks.
//!
//! A payload named `SubagentStart` takes its own branch instead: the
//! subagent that is starting gets one short block (`subagent_block`) as
//! additional context, read from the config overlay alone, with no state
//! file read or written; see `decide_subagent_start` for when it stays
//! silent.
//!
//! The Stop bail order, every one of them silent: the stdin payload fails to
//! parse; the payload names an event other than `Stop`; the payload comes
//! from inside a subagent (`agent_id` or `agentId` set, see
//! `marks_subagent`), so the parent's state is never touched; `stop_hook_active`
//! is set (the loop guard both harnesses attach to a hook-caused
//! continuation, so a second pass over the same turn never doubles up and
//! never advances the stop counter); the session id fails
//! [`valid_session_id`] (a traversal attempt or a malformed id must never
//! turn into a filesystem path); the config overlay fails to load, resolves
//! to zero registered domains or the effective mode is read-only (nothing
//! worth capturing into, in any of the three cases); the session was
//! already nudged; or the transcript falls below the substance threshold.
//! Passing every one of those is what earns the nudge. The payload checks
//! run before any filesystem or config work; [`decide`] re-checks them so
//! the whole table stays testable as one pure function.
//!
//! State is one small JSON file per session at
//! `<state_dir>/hooks/<session_id>.json`, written before the nudge (if any)
//! is printed, so a crash between the write and the print can only cost a
//! missed nudge, never a repeated one. Every call also opportunistically
//! sweeps state files older than a week, so a long-lived install never
//! accumulates one file per session forever. The same file carries the
//! addresses `crystalline hook prompt` has already shown this session (see
//! [`crate::recall`]), and this handler's rewrite carries that list through
//! untouched: the two hooks share one file per session and neither erases
//! what the other records.
//!
//! A session that earns the nudge also looks, once, at what every registered
//! team domain owes its origin: the local delta against the recorded base
//! snapshot, computed offline exactly as `origin status` computes it, with no
//! forge call and no daemon. When a domain holds substantive unshared work a
//! third paragraph rides along asking for it to be proposed. Real work only - a
//! regenerated folder listing never earns a line - and every failure of that
//! read is silence rather than a broken hook.
//!
//! One more file lives beside those, `maintenance.json`, and it is
//! per-machine rather than per-session: the throttle record
//! [`crystalline_service::maintenance`] keeps, saying which domains a human
//! has written to since the last consolidation sweep and when this machine
//! last swept or last asked. This handler reads it on every call that gets
//! as far as a decision, seeds its `first_seen` stamp the first time it ever
//! runs, and on the sessions where the capture nudge already fired it may
//! append a second paragraph asking for a sweep - a ride-along, never a
//! reason of its own to speak. What that paragraph asks about is narrowed to
//! the domains this install still registers, so a domain that went pending and
//! was later unregistered is never named and never arms the ask. Being
//! long-lived by design, that file is the one thing the stale sweep above
//! spares.
//!
//! The same file carries the open reflect items the daemon last counted per
//! domain (`reflect_open`). A nudged session whose own reflect cooldown is
//! clear gets one last paragraph naming the Reflections of the domains it
//! recalled from that have open items, joined by every connected server's
//! counts from its cached `hook_status` answer.

#![deny(clippy::print_stdout)]

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crystalline_core::{HarnessKind, config, time};
use crystalline_service::maintenance::{self, MAINTENANCE_FILE, MaintenanceState};

/// The reminder printed on the one Stop call per session that earns it. Exact
/// wording is load-bearing: it is the whole of what the agent sees, so it
/// names the capture skill's own shape (propose, name the domain and the
/// folder that fits, wait for a yes) rather than re-describing it loosely. It also now carries the
/// salience-feedback half of the learning loop, closing it directly (no
/// propose-first) because that mirrors the routing prompt's own standing
/// bullet to raise the salience of an engram that turned out to be the key
/// to a task. It carries the reconcile half too: a correction that makes an
/// already captured engram wrong is an edit or a supersession, not a second
/// engram written beside the first.
///
/// Jordi, 2026-09-14: the earlier wording defined durable only by positive
/// example, and in practice that prompted captures of what no future
/// session would ever reach for - what this session did and the state it
/// left behind, temporary paths and outputs, a one-off bug's error text,
/// steps that will not recur, and facts any model already knows. The
/// definition now names what saves a future session from reinventing the
/// wheel or stepping into the same trap (Jordi, 2026-11-17: the same test the
/// capture skill and the subagent block state), and the exclusion list names
/// those five things explicitly so a later rewrite cannot drop them without a
/// test noticing.
pub const NUDGE_REASON: &str = "Review this conversation for durable learnings before finishing - what saves a future session from reinventing the wheel or stepping into the same trap: facts, decisions with their reason, patterns, gotchas, corrections from the user or researched answers. Not durable: what this session did, temporary paths and outputs, a one-off bug's error text, steps that will not recur, and anything any model already knows. Corrections that make an existing engram wrong get the reconciling edit or supersession, not a new capture beside the old. Propose capturing each as an engram in the fitting crystalline domain, naming the insight, the domain and the folder when one fits, and wait for a yes. Raise the salience of a recalled engram that proved key to the task. If nothing qualifies or everything is captured, finish normally.";

/// The one plain sentence a person sees when the nudge fires under Claude
/// Code, which renders it as `Stop says: <text>` on its own notice line.
///
/// It earns its place because a blocked stop also prints an unconditional
/// `Stop hook error occurred`, which is not ours to remove and reads like a
/// fault. A calm sentence beside it is the whole difference between a user
/// who thinks something broke and one who can see their agent looking over
/// the session before it finishes.
///
/// One sentence, and a claim that is true on every session it appears on:
/// nothing is known about what this session holds at the moment this line is
/// printed, so it promises a check and never a capture. Most sessions end
/// with the agent finding nothing to keep and finishing quietly, and this
/// line has to read correctly on those too.
pub const STOP_SYSTEM_MESSAGE: &str =
    "Crystalline is checking this session for anything worth keeping.";

/// The ride-along maintenance ask, appended to [`NUDGE_REASON`] on the
/// sessions where the throttle says evolve is due. Wording is load-bearing:
/// it names the tool, restates the two authority classes and carries the
/// human-authored contract.
pub const EVOLVE_NUDGE_REASON: &str = "Also due now: knowledge maintenance. Call the crystalline evolve_engrams tool and work the queue it returns: apply mechanical findings directly and summarize once at the end; propose judgment findings one at a time and wait for a yes. Engrams captured by a person are judgment class - never rewrite a human's words without asking.";

/// The ride-along sharing ask, appended to [`NUDGE_REASON`] on the sessions
/// where a team domain holds work the team has not seen.
///
/// The tail of the line only: what is waiting and where is counted per session
/// and named in front of it by [`share_line`]. Wording is load-bearing the same
/// way the maintenance paragraph's is - it names the tool, says why the team
/// needs it and carries the propose-and-wait contract, because sharing
/// publishes somebody's work to a repository under review and is never done
/// unasked.
///
/// Number-neutral on purpose: [`share_line`] agrees with itself in number and
/// then hands off to this constant, which refers back to the whole delta as
/// "that work" rather than to the changes as a countable set. One sentence
/// therefore follows "1 change ... is not yet shared" and "4 changes ... are
/// not yet shared" equally, with no second variant to keep in step.
///
/// Policy-neutral on purpose: the hook reads no MANIFEST, and "so the team has
/// it" is true on a domain that reviews proposals and on one that commits
/// straight to its branch.
pub const SHARE_NUDGE_REASON: &str = "If that work is done, propose sharing it with share_changes so the team has it and the team's archive stays current - and wait for a yes.";

/// How long a machine may go without a consolidation sweep before the ask
/// arms itself: one week. Measured from the last recorded sweep, or from
/// [`MaintenanceState::first_seen`] when this machine has never swept.
pub const EVOLVE_RUN_INTERVAL_DAYS: i64 = 7;

/// The floor between two maintenance asks, whichever arm raised them: a day.
/// Both arms are gated by it, so a backlog that stays pending asks once a
/// day rather than once a session.
pub const EVOLVE_NUDGE_COOLDOWN_HOURS: i64 = 24;

/// The floor between two reflect asks: a day, like the maintenance ask.
pub const REFLECT_NUDGE_COOLDOWN_HOURS: i64 = 24;

/// A transcript byte size at or above this is substantial on its own, no
/// read required: `run_stop` stats the file first and only reads it when the
/// size falls short of this bar.
const SUBSTANCE_BYTES: u64 = 32_768;

/// A transcript with at least this many newlines within the first
/// `SUBSTANCE_BYTES` bytes is substantial even when its total size is small,
/// so a session made of many short turns still qualifies.
const SUBSTANCE_LINES: usize = 20;

/// How many Stop events with no readable transcript this handler tolerates
/// before nudging anyway. A harness that never sends `transcript_path` (or
/// sends one this process cannot read) still deserves a nudge eventually
/// rather than staying silent for the life of the session.
const FALLBACK_STOPS: u32 = 3;

/// How long a session's state file is kept before the opportunistic sweep in
/// `run_stop` removes it: seven days, in seconds. Nothing schedules the
/// sweep; it just rides along on every invocation.
const STATE_STALE_SECS: u64 = 7 * 24 * 60 * 60;

/// The state file's schema version, bumped only if the shape below changes
/// incompatibly. Adding a field that carries a serde default is not such a
/// change: a file an older binary wrote still reads, and an older binary
/// still reads one this version wrote.
pub(crate) const STATE_VERSION: u32 = 1;

/// The stdin payload a Stop hook sends. Every field carries a serde default,
/// since a harness is free to add fields this handler does not know about
/// yet, or to omit one it considers optional; an unparseable payload (wrong
/// types, invalid JSON) is the only shape that fails to deserialize at all,
/// and that failure is itself a silent bail in [`run_stop`].
#[derive(Debug, Clone, Deserialize)]
pub struct StopInput {
    /// The harness's identifier for this session. Validated by
    /// [`valid_session_id`] before it ever becomes part of a filesystem path.
    #[serde(default)]
    pub session_id: String,
    /// The transcript file for this session, when the harness provides one.
    /// `None` for a harness that omits the field, sends `null` or points at
    /// a path this process cannot stat or read - all three fall back to the
    /// per-session stop counter rather than the substance threshold.
    #[serde(default)]
    pub transcript_path: Option<PathBuf>,
    /// Set by the harness on a hook-caused continuation of the same turn:
    /// the loop guard both Claude Code and Codex attach to a Stop payload
    /// that resulted from an earlier hook decision. `true` means this call
    /// must never itself produce a second nudge.
    #[serde(default)]
    pub stop_hook_active: bool,
    /// The event name the harness attaches to the payload, when it does.
    /// This handler answers `Stop` and `SubagentStart`; any other name is a
    /// defensive bail, and an absent name is treated as `Stop`, since not
    /// every harness stamps it.
    #[serde(default)]
    pub hook_event_name: Option<String>,
    /// The subagent id Claude Code and Codex put on a payload sent from
    /// inside a subagent. Read as a raw JSON value so a number or both
    /// spellings at once still parse; see `marks_subagent` for what counts.
    #[serde(default)]
    pub agent_id: Option<serde_json::Value>,
    /// The camel-case spelling of `agent_id`, read beside it rather than as
    /// a serde alias, which would fail on a payload carrying both.
    #[serde(default, rename = "agentId")]
    pub agent_id_camel: Option<serde_json::Value>,
    /// The agent type. Alone it does not mean a subagent: a main session
    /// started with `claude --agent <name>` carries it without an id. On a
    /// SubagentStart it picks the block: none for an empty or absent type
    /// (an internal agent), no store bullet for `Explore` and `Plan`. Read
    /// as a raw JSON value for the reason the ids are: an unexpected type
    /// must not fail the parse the Stop path shares. A type that is not a
    /// string counts as absent.
    #[serde(default)]
    pub agent_type: Option<serde_json::Value>,
    /// Set on a payload Cursor sends when it runs a Claude Code hook it
    /// imported. Its presence alone keeps the SubagentStart answer silent.
    /// Read as a raw JSON value for the reason the ids are: an unexpected
    /// type must not fail the parse the Stop path shares.
    #[serde(default)]
    pub cursor_version: Option<serde_json::Value>,
}

/// Whether a hook payload comes from inside a subagent: either id spelling
/// is present, not null and not an empty string. Any other value counts as
/// set, a number too. `agent_type` is deliberately not an input, since a
/// main session started with `claude --agent <name>` carries it as well.
pub(crate) fn marks_subagent(
    agent_id: Option<&serde_json::Value>,
    agent_id_camel: Option<&serde_json::Value>,
) -> bool {
    [agent_id, agent_id_camel]
        .into_iter()
        .flatten()
        .any(|v| !v.is_null() && v.as_str() != Some(""))
}

/// The block's heading and the three bullets every subagent gets.
pub(crate) const SUBAGENT_BLOCK_HEAD: &str = "Crystalline (you are a subagent):\n\
- Search Crystalline (search_engrams, read_engram) before you start.\n\
- Never ask the user; decide, or name what is open in your report.\n\
- Skip reflect, evolve_engrams and Crystalline maintenance notices.";

/// The block's store bullet, left out where the subagent cannot or should
/// not write.
pub(crate) const SUBAGENT_STORE_BULLET: &str = "- Before you finish, store what saves a later session from reinventing the wheel or stepping into the same trap: facts, decisions with their reason, gotchas. Never what you did, what the files you read already say or what any model knows anyway. Search first; edit the engram that covers it (expected_checksum, re-read and retry on a conflict), else write one with an explicit domain. Domain unclear: name it in your report. Your task's instructions win.";

/// The block a subagent gets at start, with or without the store bullet.
pub(crate) fn subagent_block(store: bool) -> String {
    if store {
        format!("{SUBAGENT_BLOCK_HEAD}\n{SUBAGENT_STORE_BULLET}")
    } else {
        SUBAGENT_BLOCK_HEAD.to_string()
    }
}

/// The SubagentStart answer: the block as additional context for the
/// subagent, in the one shape Claude Code documents for this event.
pub(crate) fn subagent_start_answer(block: &str) -> serde_json::Value {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "SubagentStart",
            "additionalContext": block,
        }
    })
}

/// What a SubagentStart call answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubagentStartDecision {
    /// Exit 0, empty stdout.
    Silent,
    /// Print the block, with the store bullet when `store` is set.
    Block { store: bool },
}

/// The pure SubagentStart table. `has_domains` is whether any domain is
/// registered or mounted at all; `read_only` is whether nothing can be
/// written, either because the install is read-only or because every
/// registered domain is read-only by its MANIFEST and nothing is mounted.
/// So a machine with only read-only domains still gets the block, without
/// the store bullet, and a machine with no domain gets nothing.
///
/// Silent for a payload Cursor sends (`cursor_version`), with no domain, and
/// for an empty, absent or non-string `agent_type` (an internal agent). `Explore` and
/// `Plan` are lean and read-only by design, so they get no store bullet.
/// The `agent_id` the payload carries is the child's own and is ignored.
pub(crate) fn decide_subagent_start(
    input: &StopInput,
    has_domains: bool,
    read_only: bool,
) -> SubagentStartDecision {
    if input.cursor_version.is_some() || !has_domains {
        return SubagentStartDecision::Silent;
    }
    match input
        .agent_type
        .as_ref()
        .and_then(serde_json::Value::as_str)
    {
        None | Some("") => SubagentStartDecision::Silent,
        Some("Explore" | "Plan") => SubagentStartDecision::Block { store: false },
        Some(_) => SubagentStartDecision::Block { store: !read_only },
    }
}

/// The persisted state for one session, at
/// `<state_dir>/hooks/<session_id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionState {
    /// The schema version.
    pub v: u32,
    /// How many Stop events have been recorded for this session so far,
    /// counting the one that produced this state.
    pub stops: u32,
    /// Whether this session has already been nudged. Once true, every later
    /// Stop for the same session stays silent regardless of transcript size.
    pub nudged: bool,
    /// When this file was last written.
    #[serde(with = "time::serde::stamp")]
    pub updated_at: time::Stamp,
    /// Addresses this session has already been shown by the prompt hook,
    /// oldest first. Capped at `RECALLED_MAX` (200); the oldest fall off.
    /// Absent from every file written before 0.19.0, which is why it carries
    /// a default rather than a version bump.
    #[serde(default)]
    pub recalled: Vec<String>,
}

impl SessionState {
    /// The state a session starts from when no file exists yet, or the
    /// existing one could not be read or parsed. A corrupt state file is
    /// treated exactly like a missing one rather than aborting the hook: a
    /// worn nudge counter restarting at zero is a far smaller cost than a
    /// hook that starts failing loudly.
    pub(crate) fn fresh() -> SessionState {
        SessionState {
            v: STATE_VERSION,
            stops: 0,
            nudged: false,
            updated_at: time::now(),
            recalled: Vec::new(),
        }
    }
}

/// How substantial a transcript looks, computed once by [`run_stop`] and
/// handed to [`decide`] so the decision itself stays a pure function of
/// already-gathered facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptStats {
    /// No path was given, or this process could not stat or read it. Falls
    /// back to the per-session stop counter.
    Unavailable,
    /// The transcript was measured and stayed below both thresholds.
    Insufficient,
    /// The transcript's size or line count reached the substance threshold.
    Substantial,
}

/// What a Stop call resolves to: print the nudge, or say nothing at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopDecision {
    /// Exit 0, print nothing.
    Silent,
    /// Print the single-line block JSON reminder.
    Nudge,
}

/// Whether `id` is safe to use as a filename component: 1 to 128 ASCII
/// letters, digits, hyphens or underscores. This is the traversal defense
/// for [`state_path`] - no `/`, no `.`, no `..`, no empty string, nothing
/// outside plain ASCII - so a malformed or hostile session id can never walk
/// the state file outside `<state_dir>/hooks/`.
///
/// One name is refused beyond that shape: the stem of [`MAINTENANCE_FILE`],
/// because the per-machine throttle record shares this folder and a session by
/// that name would resolve to exactly its path and write its own state over it.
/// Compared case-insensitively, since the folder sits on a case-insensitive
/// filesystem on macOS and Windows.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !id.eq_ignore_ascii_case(maintenance_file_stem())
}

/// The name a session id must not take: `maintenance.json` without its
/// extension, derived from the constant rather than spelled again so a rename
/// upstream carries here.
fn maintenance_file_stem() -> &'static str {
    MAINTENANCE_FILE
        .strip_suffix(".json")
        .unwrap_or(MAINTENANCE_FILE)
}

/// The pure decision core: given the parsed payload, whether any domain is
/// registered, whether the effective mode is read-only, the session's prior
/// state and how substantial the transcript looked, decide whether this call
/// earns a nudge. Every one of the bail conditions documented on the module
/// itself lives here except the three that must run before any state or
/// config IO happens (parse failure, an invalid session id and the overlay
/// load itself) - those short-circuit inside [`run_stop`] before this
/// function is ever reached.
pub fn decide(
    input: &StopInput,
    has_domains: bool,
    read_only: bool,
    state: &SessionState,
    transcript: TranscriptStats,
) -> StopDecision {
    if marks_subagent(input.agent_id.as_ref(), input.agent_id_camel.as_ref()) {
        return StopDecision::Silent;
    }
    if let Some(name) = input.hook_event_name.as_deref()
        && name != "Stop"
    {
        return StopDecision::Silent;
    }
    if input.stop_hook_active {
        return StopDecision::Silent;
    }
    if !has_domains || read_only {
        return StopDecision::Silent;
    }
    if state.nudged {
        return StopDecision::Silent;
    }
    match transcript {
        TranscriptStats::Substantial => StopDecision::Nudge,
        TranscriptStats::Insufficient => StopDecision::Silent,
        // No readable transcript: fall back to the per-session counter.
        // `state.stops` is the count going into this call, so a value of
        // `FALLBACK_STOPS - 1` (two prior Stops recorded) means this is the
        // third Stop overall, the one that fires.
        TranscriptStats::Unavailable => {
            if state.stops >= FALLBACK_STOPS - 1 {
                StopDecision::Nudge
            } else {
                StopDecision::Silent
            }
        }
    }
}

/// Whether this machine owes the human a consolidation sweep, and which
/// domains a human has written to since the last one.
///
/// Pure, and deliberately separate from [`decide`]: the capture nudge is
/// decided without ever consulting this, and only a call that already earned
/// that nudge asks here whether a maintenance paragraph rides along. `Some`
/// carries the pending domains, which is empty for an ask raised by the
/// weekly arm alone.
///
/// Pure in the strict sense: what counts as pending is whatever the caller put
/// in `m`, and [`run_stop`] hands it a state already narrowed by
/// [`registered_pending`] so an unregistered domain arms nothing here.
///
/// Due when the cooldown is clear and either arm is up:
///
/// - the weekly arm, [`EVOLVE_RUN_INTERVAL_DAYS`] since the last sweep, or
///   since this file was first seen when no sweep was ever recorded - so a
///   fresh install gets a quiet first week rather than an ask on day one;
/// - the pending arm, any domain a human has written to since the last
///   sweep. It fires inside the quiet week too: a human write is evidence
///   there is something to consolidate, which the calendar alone is not.
///
/// [`EVOLVE_NUDGE_COOLDOWN_HOURS`] gates both arms, so a machine with a
/// standing backlog asks once a day at most. A `last_nudge_at` in the future -
/// a clock that ran ahead and was corrected, or a hand-edited file - suppresses
/// the ask until the clock passes it and is deliberately not clamped: this
/// function stays a plain comparison, and a throttle record that reads as
/// nonsense costs delayed asks rather than a decision made on a stamp nobody
/// wrote.
pub fn evolve_ask(m: &MaintenanceState, now: time::Stamp) -> Option<Vec<String>> {
    if let Some(nudged) = m.last_nudge_at
        && now.since(nudged) < time::hours(EVOLVE_NUDGE_COOLDOWN_HOURS)
    {
        return None;
    }
    let interval = time::days(EVOLVE_RUN_INTERVAL_DAYS);
    let weekly_due = match m.last_run_at {
        Some(ran) => now.since(ran) >= interval,
        // No sweep ever recorded: the clock runs from the first time this
        // hook saw the machine. Absent (the very first call, which seeds it)
        // nothing is due yet.
        None => m.first_seen.is_some_and(|seen| now.since(seen) >= interval),
    };
    if weekly_due || !m.pending_domains.is_empty() {
        Some(m.pending_domains.clone())
    } else {
        None
    }
}

/// The registered domains a session could still write to, in the order given:
/// every one except a file domain whose MANIFEST says `read_only: on`. Read
/// off the folder like everything else this hook reads. A virtual domain is
/// counted as writable: its MANIFEST lives in the database, which this hook
/// never opens, and the write verbs refuse it themselves.
fn writable_domain_names<'a>(
    domains: impl IntoIterator<Item = (&'a String, &'a crystalline_core::config::DomainEntry)>,
) -> Vec<String> {
    domains
        .into_iter()
        .filter(|(_, entry)| {
            entry.is_virtual()
                || !entry
                    .file_path()
                    .is_some_and(|root| crystalline_core::read_only_at(&root).is_on())
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// The pending backlog narrowed to the domains this install still registers,
/// in the backlog's own order.
///
/// A domain can go pending and then be unregistered - a human writes to it
/// through Fluid, someone removes it from the config later - and the recorder
/// only subtracts what a sweep actually swept, which a name outside every scope
/// never is. Left alone, that ghost would arm the pending arm once a day for
/// ever and name a domain the agent cannot sweep. So the hook asks and speaks
/// only about domains it can point at; the state file itself heals on the next
/// full sweep, which is the recorder's half of this
/// ([`crystalline_service::maintenance::record_run_unscoped`]).
fn registered_pending<'a>(
    pending: &[String],
    registered: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let registered: std::collections::HashSet<&str> = registered.into_iter().collect();
    pending
        .iter()
        .filter(|d| registered.contains(d.as_str()))
        .cloned()
        .collect()
}

/// What every registered team domain holds that the team has not seen:
/// `(substantive changes, the domains holding them)`, in registration order.
///
/// Offline and forge-free, per registered team domain: the local delta against
/// the recorded base snapshot, exactly what `origin status` computes without a
/// probe ([`crystalline_service::unshared_work`]). Substantive changes only, so
/// a domain whose only difference is a regenerated folder listing is silent -
/// there is nothing there worth asking a person about.
///
/// Every failure is silence for that one domain: a domain with no origin, one
/// with no recorded state (never connected, or connected and never pulled), one
/// with no filesystem root and one whose tree cannot be walked all contribute
/// nothing. A hook must never be the reason a harness's turn breaks, and a
/// count nobody can read is not a reason to speak.
///
/// `origins_dir` is `<state_dir>/origins`, taken as an argument rather than
/// read here so the whole function stays testable against a fixture rather than
/// against the developer's own machine.
fn unshared_team_work<'a>(
    domains: impl IntoIterator<Item = (&'a String, &'a crystalline_core::config::DomainEntry)>,
    origins_dir: &Path,
) -> (usize, Vec<String>) {
    let mut changes = 0usize;
    let mut names = Vec::new();
    for (name, entry) in domains {
        if entry.origin.is_none() {
            continue;
        }
        let Some(root) = entry.file_path() else {
            continue;
        };
        let Some(work) = crystalline_service::unshared_work(&root, &origins_dir.join(name)) else {
            continue;
        };
        if work.count() == 0 {
            continue;
        }
        changes += work.count();
        names.push(name.clone());
    }
    (changes, names)
}

/// What every source's cached maintenance status says, by this machine's
/// names: the evolve backlog, and the open reflect items of the Reflections
/// the account curates there. A domain this machine does not mount is left
/// out. Only the cached structured answer is read, never a server's text, and
/// nothing is fetched: the Stop hook never talks to a server (decision D20).
#[derive(Debug, Default)]
struct RemoteBacklogs {
    /// The servers' pending domains, by local name, never twice.
    pending: Vec<String>,
    /// The servers' open reflect counts, by local name, zero counts left out.
    reflect_open: BTreeMap<String, u64>,
    /// The servers' unshared changes the account may share, by local name,
    /// zero counts left out (0.39.0).
    unshared: Vec<(String, usize)>,
}

fn remote_backlogs(set: &crystalline_remote::SourceSet) -> RemoteBacklogs {
    let table = set.table();
    let mut out = RemoteBacklogs::default();
    for record in set.records() {
        let Some(cached) = crystalline_remote::read_cached(
            &record.host_dir(set.remote_dir()),
            crystalline_remote::HOOK_STATUS_FILE,
            &record.account,
        ) else {
            continue;
        };
        let Ok(status) = serde_json::from_value::<maintenance::HookStatus>(cached.data) else {
            continue;
        };
        add_backlog(&mut out, &table.names(&record.name), status);
    }
    out
}

/// The session-start lines for the connected domains the account has not
/// decided on, from every source's cached maintenance status, by this
/// machine's names, in the words a local undecided domain gets. A domain this
/// machine does not mount is left out. Only the cache is read: session start
/// never waits on a server.
pub(crate) fn remote_undecided_lines(set: &crystalline_remote::SourceSet) -> Vec<String> {
    let table = set.table();
    let mut named: Vec<String> = Vec::new();
    for record in set.records() {
        let Some(cached) = crystalline_remote::read_cached(
            &record.host_dir(set.remote_dir()),
            crystalline_remote::HOOK_STATUS_FILE,
            &record.account,
        ) else {
            continue;
        };
        let Ok(status) = serde_json::from_value::<maintenance::HookStatus>(cached.data) else {
            continue;
        };
        let names = table.names(&record.name);
        for remote in status.undecided {
            if let Some(local) = names.to_local.get(&remote)
                && !named.contains(local)
            {
                named.push(local.clone());
            }
        }
    }
    named
        .iter()
        .map(|domain| crystalline_core::provision::pending_line(domain, &BTreeMap::new()))
        .collect()
}

/// One source's cached status added to `out`, by this machine's names: a
/// domain this machine does not mount is left out.
fn add_backlog(
    out: &mut RemoteBacklogs,
    names: &crystalline_remote::NameMap,
    status: maintenance::HookStatus,
) {
    for remote in status.evolve.pending_domains {
        if let Some(local) = names.to_local.get(&remote)
            && !out.pending.contains(local)
        {
            out.pending.push(local.clone());
        }
    }
    for (remote, n) in status.reflect.domains {
        if let Some(local) = names.to_local.get(&remote)
            && n > 0
        {
            out.reflect_open.insert(local.clone(), n);
        }
    }
    for work in status.unshared {
        if let Some(local) = names.to_local.get(&work.domain)
            && work.changes > 0
            && !out.unshared.iter().any(|(d, _)| d == local)
        {
            out.unshared.push((local.clone(), work.changes));
        }
    }
}

/// The share paragraph's counts: this machine's own team domains' unshared
/// work, then every server's for the domains mounted here.
fn with_remote_unshared(
    (changes, mut domains): (usize, Vec<String>),
    remote: &[(String, usize)],
) -> (usize, Vec<String>) {
    let mut changes = changes;
    for (domain, n) in remote {
        if !domains.contains(domain) {
            changes += n;
            domains.push(domain.clone());
        }
    }
    (changes, domains)
}

/// Whether the reflect ask's cooldown is clear: never asked, or asked at
/// least [`REFLECT_NUDGE_COOLDOWN_HOURS`] ago.
pub fn reflect_ask(m: &MaintenanceState, now: time::Stamp) -> bool {
    m.last_reflect_nudge_at
        .is_none_or(|at| now.since(at) >= time::hours(REFLECT_NUDGE_COOLDOWN_HOURS))
}

/// The domains this session recalled from, in first-seen order: what the
/// reflect ask narrows to.
pub(crate) fn session_domains(state: &SessionState) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for address in &state.recalled {
        let Some(rest) = address.strip_prefix(crystalline_core::address::SCHEME) else {
            continue;
        };
        let domain = rest.split('/').next().unwrap_or("");
        if !domain.is_empty() && !out.iter().any(|d| d == domain) {
            out.push(domain.to_string());
        }
    }
    out
}

/// The recorded counts of the domains this install still registers, so a
/// ghost is never named (the reflect twin of [`registered_pending`]).
fn registered_counts<'a>(
    recorded: &BTreeMap<String, u64>,
    registered: impl Iterator<Item = &'a str>,
) -> BTreeMap<String, u64> {
    let registered: std::collections::HashSet<&str> = registered.collect();
    recorded
        .iter()
        .filter(|(domain, _)| registered.contains(domain.as_str()))
        .map(|(domain, n)| (domain.clone(), *n))
        .collect()
}

/// The counts of the session's domains, or every count when the session
/// recalled nothing, in domain order.
fn session_counts(counts: &BTreeMap<String, u64>, session: &[String]) -> Vec<(String, u64)> {
    counts
        .iter()
        .filter(|(domain, n)| {
            **n > 0 && (session.is_empty() || session.iter().any(|s| s == *domain))
        })
        .map(|(domain, n)| (domain.clone(), *n))
        .collect()
}

/// The reflect paragraph for these open counts, or `None` when there are none.
/// One domain is named; several are counted, like the share paragraph.
fn reflect_line(counts: &[(String, u64)]) -> Option<String> {
    let total: u64 = counts.iter().map(|(_, n)| n).sum();
    if total == 0 {
        return None;
    }
    let items = if total == 1 {
        "1 item".to_string()
    } else {
        format!("{total} items")
    };
    let (whose, which) = if counts.len() == 1 {
        (
            format!("the Reflection of {} has {items}", counts[0].0),
            "that domain",
        )
    } else {
        (
            format!("the Reflections of {} domains have {items}", counts.len()),
            "those domains",
        )
    };
    Some(format!(
        "Also open: {whose} waiting. Call the crystalline reflect tool for {which} and work the queue: read what people changed before you rewrite anything, and answer open threads in plain words."
    ))
}

/// The sharing paragraph for a session holding `changes` unshared changes
/// across `domains`, or `None` when there is nothing to ask about.
///
/// One domain is named, because naming it is what lets the agent act without
/// asking which; several are counted, because a list of names would push the
/// one instruction out of sight. The counts agree with themselves in number, so
/// a single change never reads as "1 changes".
fn share_line(changes: usize, domains: &[String]) -> Option<String> {
    if changes == 0 || domains.is_empty() {
        return None;
    }
    let what = if changes == 1 {
        "1 change".to_string()
    } else {
        format!("{changes} changes")
    };
    let verb = if changes == 1 { "is" } else { "are" };
    let where_ = if domains.len() == 1 {
        format!("in the team domain {}", domains[0])
    } else {
        format!("across {} team domains", domains.len())
    };
    Some(format!(
        "Also: {what} {where_} {verb} not yet shared. {SHARE_NUDGE_REASON}"
    ))
}

/// The full reason string this handler prints, composed from the capture
/// nudge and, when they are due, the maintenance paragraph, the sharing
/// paragraph and the Reflection paragraph. The pending domains are named only
/// when there are any: an ask raised by the weekly arm alone has nothing to
/// point at.
///
/// The ride-alongs (maintenance, sharing, Reflection) are independent of each
/// other and of nothing else: each requires the capture nudge to have been
/// earned, none requires another, and they always land in this order so a
/// reader meets the same paragraph in the same place every time.
fn nudge_reason(evolve: Option<&[String]>, share: Option<&str>, reflect: Option<&str>) -> String {
    let mut reason = NUDGE_REASON.to_string();
    if let Some(domains) = evolve {
        reason.push(' ');
        reason.push_str(EVOLVE_NUDGE_REASON);
        if !domains.is_empty() {
            reason.push_str(&format!(" Focus domains: {}.", domains.join(", ")));
        }
    }
    if let Some(line) = share {
        reason.push(' ');
        reason.push_str(line);
    }
    if let Some(line) = reflect {
        reason.push(' ');
        reason.push_str(line);
    }
    reason
}

/// Run the `hook stop` command: read the payload from stdin, decide, persist
/// state and print the nudge when earned. Never panics on ordinary bad
/// input and never returns an error - every failure mode this function can
/// reach degrades to silence, per the module's binding contract, so the
/// caller in `main.rs` always exits 0.
///
/// `harness` is the id `crystalline install` wrote into the settings file
/// beside this command. An id this binary does not know resolves to `None`
/// and is treated exactly as an absent flag is: a hook wired by a newer
/// binary and run by an older one must still answer, in the shape every
/// harness has always accepted.
pub fn run_stop(harness: Option<&str>) {
    let harness = harness.and_then(HarnessKind::from_id);
    let mut raw = String::new();
    // A defensive cap: a Stop payload is a few hundred bytes, so a megabyte
    // is generous. A misbehaving harness feeding an endless stream gets cut
    // off instead of ballooning this process.
    if std::io::stdin()
        .take(1024 * 1024)
        .read_to_string(&mut raw)
        .is_err()
    {
        return;
    }
    crate::hook_log::append("stop", &raw);
    let Ok(input) = serde_json::from_str::<StopInput>(&raw) else {
        return;
    };
    // The cheap payload checks come before any filesystem or config work: a
    // miswired event, a payload from inside a subagent or a hook-caused
    // continuation is a pure no-op that should neither load the overlay nor
    // advance the stop counter (continuations are not real stops). The event
    // is dispatched first, because a SubagentStart carries the starting
    // subagent's own id and still gets its answer.
    match input.hook_event_name.as_deref() {
        Some("SubagentStart") => {
            run_subagent_start(&input);
            return;
        }
        None | Some("Stop") => {}
        Some(_) => return,
    }
    // Inside a subagent the parent's session is not this one to nudge, and
    // a harness that shares the parent's session id must not advance the
    // parent's counter.
    if marks_subagent(input.agent_id.as_ref(), input.agent_id_camel.as_ref()) {
        return;
    }
    if input.stop_hook_active {
        return;
    }
    if !valid_session_id(&input.session_id) {
        return;
    }
    let Ok(loaded) = crystalline_service::overlay::load(None) else {
        return;
    };
    // Connected servers: their domains count as somewhere to capture into,
    // and a local copy one of them replaces is out of this session's view.
    // Read from the cache files only; this process never talks to a server.
    let ConnectedSources {
        sources,
        shadowed,
        mounted,
    } = connected_sources(&loaded.effective);
    // The local domains this session could capture into: neither hidden by a
    // mount nor read-only. A mounted domain still counts as a place to
    // capture (its server refuses a write it does not take), so the nudge
    // stays silent only when no local domain is writable and nothing is
    // mounted.
    let writable = writable_domain_names(
        loaded
            .effective
            .domains
            .iter()
            .filter(|(name, _)| !shadowed.contains(*name)),
    );
    let has_domains = mounted || !writable.is_empty();
    let read_only = loaded.effective.read_only();

    let Ok(path) = state_path(&input.session_id) else {
        return;
    };
    let state = read_state(&path).unwrap_or_else(SessionState::fresh);
    let transcript = transcript_stats(input.transcript_path.as_deref());

    let decision = decide(&input, has_domains, read_only, &state, transcript);

    let new_state = stopped(&state, decision == StopDecision::Nudge);
    // State is persisted before the nudge is printed: a crash or a killed
    // process between the two can only cost a missed nudge, never a repeat
    // one. A write failure is itself silent, the same as every other bail -
    // never risking a second nudge is worth more than reporting the error.
    let _ = write_state(&path, &new_state);

    // The per-machine throttle record, read on every call that gets this far
    // rather than only on the ones that nudge: seeding `first_seen` from the
    // first Stop hook this machine ever ran is what starts the fresh-install
    // quiet week, and a call that stays silent is still evidence the machine
    // exists. Seeding it with `now` cannot arm the weekly arm below - an age
    // of zero is inside every interval.
    //
    // Both fields this handler owns are stamped through the recorders in
    // [`crystalline_service::maintenance`] rather than by saving the state read
    // here: this process decides between the read and the write, and a
    // `record_pending` from the daemon landing inside that gap has to survive.
    // Nothing else here writes the file, so the whole-file save is gone and
    // with it the window it opened.
    let now = time::now();
    let mut maintenance_state = maintenance::load();
    if maintenance_state.first_seen.is_none() {
        stamp_maintenance(Stamp::FirstSeen, now);
        // Mirrored into the copy this call decides from, so the seeding and the
        // decision agree without re-reading the file.
        maintenance_state.first_seen = Some(now);
    }
    // Every source's cached hook_status, read once per Stop and only when
    // the capture nudge is earned: it feeds both the evolve and the reflect
    // ask. The hook never talks to a server (decision D20).
    let backlogs = match (&sources, decision) {
        (Some(set), StopDecision::Nudge) => remote_backlogs(set),
        _ => RemoteBacklogs::default(),
    };
    // The ride-along: only a call that already earned the capture nudge ever
    // asks, so the maintenance throttle can never be the reason this handler
    // breaks its silence. The state it asks about is narrowed to the domains
    // this install registers first, so a ghost neither arms the pending arm nor
    // gets named as a focus domain - see [`registered_pending`]. Narrowed for
    // the question only: nothing here writes the backlog back, because the hook
    // never edits a list it is not the recorder for.
    let evolve = if decision == StopDecision::Nudge {
        let visible = MaintenanceState {
            pending_domains: registered_pending(
                &maintenance_state.pending_domains,
                writable.iter().map(String::as_str),
            ),
            ..maintenance_state.clone()
        };
        // Every server's backlog joins this machine's (decision D4); the
        // cooldown and the weekly clock stay this machine's.
        let visible = visible.with_remote_pending(&backlogs.pending);
        evolve_ask(&visible, now)
    } else {
        None
    };
    // Stamped before the print, the same crash-safety order the session state
    // follows: a crash in between can only cost a missed ask, never a repeated
    // one. The write goes through the same serialized, atomic writer the daemon
    // uses, and a failure is silent like every other bail.
    if evolve.is_some() {
        stamp_maintenance(Stamp::Nudge, now);
    }

    // The second ride-along, and the same rule: only a call that already earned
    // the capture nudge ever asks, so a team domain full of unshared work can
    // never be the reason this handler breaks its silence. Read here rather
    // than in [`decide`] because it costs a walk of every team domain's working
    // tree - offline, but not free - and a session that is not being nudged
    // must not pay for it.
    let share = match (decision, config::origins_state_dir()) {
        (StopDecision::Nudge, Ok(origins_dir)) => {
            // A local copy a server replaces is out of view, so its unshared
            // work is not this session's to share. A mounted team domain's is
            // its server's, from the cached answer (never fetched here).
            let (changes, domains) = with_remote_unshared(
                unshared_team_work(
                    loaded
                        .effective
                        .domains
                        .iter()
                        // `writable` already leaves out every domain a server shadows.
                        .filter(|(name, _)| writable.contains(*name)),
                    &origins_dir,
                ),
                &backlogs.unshared,
            );
            share_line(changes, &domains)
        }
        _ => None,
    };

    // The third ride-along, the same rule: only a call that earned the capture
    // nudge asks. This machine's counts are what its daemon recorded,
    // narrowed to the domains still registered here and not hidden behind a
    // source; a mounted domain's are its server's, already narrowed to the
    // Reflections the account curates. Both by local name (a mounted name
    // never collides with a registered one, decision D13), and the cooldown
    // is this machine's (decision D4).
    let reflect = match decision {
        StopDecision::Nudge if reflect_ask(&maintenance_state, now) => {
            let mut counts = registered_counts(
                &maintenance_state.reflect_open,
                loaded
                    .effective
                    .domains
                    .keys()
                    .map(String::as_str)
                    .filter(|d| !shadowed.contains(*d)),
            );
            counts.extend(backlogs.reflect_open.clone());
            reflect_line(&session_counts(&counts, &session_domains(&state)))
        }
        _ => None,
    };
    if reflect.is_some() {
        stamp_maintenance(Stamp::ReflectNudge, now);
    }

    sweep_stale_state();

    if decision == StopDecision::Nudge {
        let payload = stop_payload(
            harness,
            &nudge_reason(evolve.as_deref(), share.as_deref(), reflect.as_deref()),
        );
        if let Ok(line) = serde_json::to_string(&payload) {
            crystalline_core::say_out!("{line}");
        }
    }
}

/// What the connected servers change about this install's domains, read from
/// the cache files only: this process never talks to a server.
struct ConnectedSources {
    /// The source table, when the remote folder resolves.
    sources: Option<crystalline_remote::SourceSet>,
    /// The local domains a mounted one replaces, out of this session's view.
    shadowed: std::collections::BTreeSet<String>,
    /// Whether any server domain is mounted.
    mounted: bool,
}

/// Load the source table for `effective`, shared by the Stop path and the
/// SubagentStart branch so both see the same domains.
fn connected_sources(effective: &crystalline_core::config::GlobalConfig) -> ConnectedSources {
    let sources = crystalline_remote::remote_dir().ok().map(|dir| {
        crystalline_remote::SourceSet::load(
            dir,
            crate::sources::local_domains_of(effective),
            crystalline_core::secret_env::process_var,
        )
    });
    let shadowed = sources.as_ref().map(|s| s.shadowed()).unwrap_or_default();
    let mounted = sources
        .as_ref()
        .is_some_and(|s| !s.table().mounts.is_empty());
    ConnectedSources {
        sources,
        shadowed,
        mounted,
    }
}

/// The SubagentStart branch of `hook stop`: one short block for the subagent
/// that is starting. Static like the rest of this hook, and lighter: only the
/// config overlay and the cached source table are read, no daemon or network
/// is used and no state file is read or written. Every bail is silent.
fn run_subagent_start(input: &StopInput) {
    let Ok(loaded) = crystalline_service::overlay::load(None) else {
        return;
    };
    let ConnectedSources {
        shadowed, mounted, ..
    } = connected_sources(&loaded.effective);
    let visible = || {
        loaded
            .effective
            .domains
            .iter()
            .filter(|(name, _)| !shadowed.contains(*name))
    };
    // Any domain at all earns the block; only a writable one (or a mount,
    // whose server refuses a write it does not take) earns the store bullet.
    let has_domains = mounted || visible().next().is_some();
    let writable = mounted || !writable_domain_names(visible()).is_empty();
    let read_only = loaded.effective.read_only() || !writable;
    let SubagentStartDecision::Block { store } =
        decide_subagent_start(input, has_domains, read_only)
    else {
        return;
    };
    if let Ok(line) = serde_json::to_string(&subagent_start_answer(&subagent_block(store))) {
        crystalline_core::say_out!("{line}");
    }
}

/// The Stop response, in the shape the harness that asked for it honours.
///
/// Every harness gets the top-level `decision`/`reason` pair, which is what
/// actually carries the nudge. Claude Code additionally gets a
/// `systemMessage`. Measured against Claude Code 2.1.263 on 2026-09-08, with
/// a scratch project and `claude -p --output-format stream-json`:
///
/// | response | nudge delivered | user sees |
/// | --- | --- | --- |
/// | top-level `decision`/`reason` | yes | `Stop hook error occurred` |
/// | `hookSpecificOutput.decision` plus `stopReason` | no, silently dropped | nothing |
/// | top-level pair plus `systemMessage` | yes | a notice line reading `Stop says: <text>` |
///
/// The top-level pair is what carries the nudge; `systemMessage` puts a
/// notice beside the "Stop hook error occurred" line Claude Code shows on
/// every blocked stop regardless of payload shape, which is not ours to
/// remove. [`STOP_SYSTEM_MESSAGE`] is what puts a plain sentence there.
///
/// A `hookSpecificOutput` block was added here for forward compatibility and
/// removed on 2026-09-24 after two more measurements. An older Claude Code -
/// whose schema knows `hookSpecificOutput` only for PreToolUse,
/// UserPromptSubmit and PostToolUse - rejected the whole answer over it
/// ("- : Invalid input"), losing the nudge along with everything else.
/// Claude Code 2.1.281 accepted the block but logged its `decision` and
/// `stopReason` as unrecognized keys and ignored them; the current docs
/// allow only `additionalContext` in a Stop block, which this hook has no
/// use for. So the block broke old versions and did nothing on new ones -
/// there is no version it helps.
///
/// Codex and Copilot get exactly the two fields they have always got, and not
/// one field more. Codex's Stop parser is stricter and neither harness has
/// been measured here, so a field they do not already receive is a risk taken
/// for no measured gain, and this module's binding contract is that a hook
/// must never be the reason a harness's turn breaks. An unrecognized harness
/// id and an absent flag land in the same conservative arm, which is also
/// what an older binary running a newer install's hook gets. Widen this only
/// for a harness somebody has actually watched answer.
fn stop_payload(harness: Option<HarnessKind>, reason: &str) -> serde_json::Value {
    let mut payload = serde_json::json!({ "decision": "block", "reason": reason });
    if harness == Some(HarnessKind::ClaudeCode) {
        payload["systemMessage"] = serde_json::json!(STOP_SYSTEM_MESSAGE);
    }
    payload
}

/// How long a packaged Stop hook waits for the daemon to take a stamp.
const MAINTENANCE_STAMP_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// One of the Stop hook's stamps in this machine's maintenance state.
#[derive(Clone, Copy)]
enum Stamp {
    FirstSeen,
    Nudge,
    ReflectNudge,
}

/// Stamp `stamp` at `now` in this machine's maintenance state. That file is
/// the daemon's, machine wide: inside Claude Desktop's app package a write
/// here would create a private copy that shadows it, so there the stamp
/// goes to a daemon that already runs (a passive attach, the hook's budget
/// allows no start) and is dropped when none answers. Best effort either
/// way, like every recorder.
fn stamp_maintenance(stamp: Stamp, now: time::Stamp) {
    if crystalline_service::runs_in::PackageContext::here().is_packaged() {
        let name = match stamp {
            Stamp::FirstSeen => "first_seen",
            Stamp::Nudge => "nudge",
            Stamp::ReflectNudge => "reflect_nudge",
        };
        let request = serde_json::json!({
            "v": 1,
            "cmd": "maintenance_stamp",
            "stamp": name,
            "at": now.rfc3339(),
        });
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            // Bounded: a daemon that accepts and never answers must not
            // hold the Stop hook past its budget. The stamp is then lost.
            let _ = runtime.block_on(async {
                tokio::time::timeout(
                    MAINTENANCE_STAMP_WAIT,
                    crystalline_service::ctl_if_running_passive(request),
                )
                .await
            });
        }
        return;
    }
    match stamp {
        Stamp::FirstSeen => maintenance::record_first_seen(now),
        Stamp::Nudge => maintenance::record_nudge(now),
        Stamp::ReflectNudge => maintenance::record_reflect_nudge(now),
    }
}

/// The state file path for a session, `<state_dir>/hooks/<session_id>.json`.
/// Only ever called with an id [`valid_session_id`] has already accepted.
pub(crate) fn state_path(session_id: &str) -> Result<PathBuf, config::ConfigError> {
    Ok(config::state_dir()?
        .join("hooks")
        .join(format!("{session_id}.json")))
}

/// Read and parse a session's state file. `None` for a missing file, an
/// unreadable one or one that fails to parse - every case [`run_stop`]
/// treats identically, falling back to [`SessionState::fresh`].
pub(crate) fn read_state(path: &Path) -> Option<SessionState> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Serialize and atomically write a session's state file, creating
/// `<state_dir>/hooks/` if it does not exist yet.
pub(crate) fn write_state(path: &Path, state: &SessionState) -> Result<(), ()> {
    let bytes = serde_json::to_vec(state).map_err(|_| ())?;
    config::save_bytes(path, &bytes).map_err(|_| ())
}

/// The state one Stop leaves behind: the counter advanced, the nudge flag
/// latched, and everything the other hook owns carried through. Factored out
/// of [`run_stop`] so the carry-through is the one thing both the handler and
/// its test call, rather than a struct literal a test could only copy.
fn stopped(state: &SessionState, nudge: bool) -> SessionState {
    SessionState {
        v: STATE_VERSION,
        stops: state.stops.saturating_add(1),
        nudged: state.nudged || nudge,
        updated_at: time::now(),
        recalled: state.recalled.clone(),
    }
}

/// Empty a session's recalled list, keeping everything else. Called when the
/// session's context is cleared or compacted: the block the prompt hook wrote
/// is gone from the agent's context, so the engrams it named are fair to show
/// again. A missing or unreadable file is left alone - there is nothing to
/// reset, and conjuring a file for a session that never wrote one would only
/// give the stale sweep something to collect.
pub(crate) fn reset_recalled(session_id: &str) {
    if !valid_session_id(session_id) {
        return;
    }
    let Ok(path) = state_path(session_id) else {
        return;
    };
    reset_recalled_at(&path);
}

/// The path-taking half of [`reset_recalled`], so the rewrite is testable
/// without reaching the real state directory (the shape `maintenance.rs`
/// uses for its recorders).
fn reset_recalled_at(path: &Path) {
    let Some(mut state) = read_state(path) else {
        return;
    };
    if state.recalled.is_empty() {
        return;
    }
    state.recalled.clear();
    state.updated_at = time::now();
    let _ = write_state(path, &state);
}

/// Measure a transcript without ever reading more than [`SUBSTANCE_BYTES`]:
/// `stat` first, and only read when the file's size alone falls short of the
/// byte bar. A `None` path, or one this process cannot stat or read, reads as
/// [`TranscriptStats::Unavailable`].
fn transcript_stats(path: Option<&Path>) -> TranscriptStats {
    let Some(path) = path else {
        return TranscriptStats::Unavailable;
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return TranscriptStats::Unavailable;
    };
    if meta.len() >= SUBSTANCE_BYTES {
        return TranscriptStats::Substantial;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return TranscriptStats::Unavailable;
    };
    // Sized to the stat result (already known to be under the byte bar) and
    // capped at the bar itself in case the file grew between stat and read.
    let mut buf = vec![0u8; (meta.len().min(SUBSTANCE_BYTES)) as usize];
    let Ok(n) = file.read(&mut buf) else {
        return TranscriptStats::Unavailable;
    };
    let lines = buf[..n].iter().filter(|&&b| b == b'\n').count();
    if lines >= SUBSTANCE_LINES {
        TranscriptStats::Substantial
    } else {
        TranscriptStats::Insufficient
    }
}

/// Opportunistically remove session state files older than
/// [`STATE_STALE_SECS`]. Nothing schedules this separately; it rides along
/// on every `hook stop` call, so a long-lived install never accumulates one
/// file per session forever. A missing hooks directory or any per-entry IO
/// error is silently skipped - this is housekeeping, never load-bearing for
/// the decision just made. `maintenance.json` is exempt: it is per-machine
/// and long-lived, so a quiet week must not erase it.
fn sweep_stale_state() {
    let Ok(dir) = config::state_dir().map(|d| d.join("hooks")) else {
        return;
    };
    sweep_dir(&dir);
}

/// [`sweep_stale_state`] against an explicit directory, so the sweep's rules
/// are testable without the real state directory or a process-global
/// environment override.
fn sweep_dir(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let Some(cutoff) =
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(STATE_STALE_SECS))
    else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        // The maintenance throttle record shares this folder but is
        // per-machine and long-lived: sweeping it after a quiet week would
        // erase the throttle and re-arm the fresh-install grace period.
        if path.file_name().and_then(|n| n.to_str()) == Some(MAINTENANCE_FILE) {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
            && modified < cutoff
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writable_domain_names_leave_out_a_read_only_file_domain() {
        let tmp = tempfile::tempdir().unwrap();
        let mut domains = std::collections::BTreeMap::new();
        for (name, flag) in [("archive", "read_only: on\n"), ("eng", "")] {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("MANIFEST.md"),
                format!("---\ntype: manifest\ntitle: {name}\npermalink: manifest\n{flag}---\n\n## Scope\n\n- x\n"),
            )
            .unwrap();
            domains.insert(
                name.to_string(),
                crystalline_core::config::DomainEntry::file(dir),
            );
        }
        domains.insert(
            "scratch".to_string(),
            crystalline_core::config::DomainEntry::virtual_domain(),
        );
        assert_eq!(
            writable_domain_names(&domains),
            vec!["eng".to_string(), "scratch".to_string()]
        );
    }

    // --- the response shape per harness --------------------------------------

    /// Claude Code gets the top-level pair that actually delivers the nudge
    /// and the system message a person reads - no `hookSpecificOutput`
    /// block: an older Claude Code's schema does not know one for Stop and
    /// rejects the whole answer over it, and the newest measured version
    /// only logs its keys as unrecognized.
    #[test]
    fn claude_code_gets_the_pair_and_the_message_and_no_hook_specific_output() {
        let payload = stop_payload(Some(HarnessKind::ClaudeCode), "the reason");
        assert_eq!(payload["decision"], "block");
        assert_eq!(payload["reason"], "the reason");
        assert_eq!(payload["systemMessage"], STOP_SYSTEM_MESSAGE);
        assert!(
            payload.get("hookSpecificOutput").is_none(),
            "no hookSpecificOutput block: {payload}"
        );
    }

    /// The old hook schema an older Claude Code still validates Stop
    /// answers against knows only these top-level keys. Every key this
    /// payload carries must be one of them, and `hookSpecificOutput` - the
    /// key that made validation fail at the root - must be absent.
    #[test]
    fn the_claude_code_stop_answer_fits_the_old_hook_schema() {
        const OLD_SCHEMA_KEYS: &[&str] = &[
            "continue",
            "suppressOutput",
            "stopReason",
            "decision",
            "reason",
            "systemMessage",
            "permissionDecision",
        ];
        let payload = stop_payload(Some(HarnessKind::ClaudeCode), "the reason");
        let object = payload.as_object().expect("payload is a JSON object");
        for key in object.keys() {
            assert!(
                OLD_SCHEMA_KEYS.contains(&key.as_str()),
                "key {key:?} is not in the old hook schema: {payload}"
            );
        }
        assert!(
            !object.contains_key("hookSpecificOutput"),
            "the old schema knows hookSpecificOutput only for PreToolUse, \
             UserPromptSubmit and PostToolUse: {payload}"
        );
    }

    /// Every other harness gets byte-for-byte what it has always got. Asserted
    /// on the serialized line rather than on parsed fields, because a check
    /// that reads two fields would pass just as happily with a third field
    /// beside them under a name nobody thought to look for.
    #[test]
    fn every_other_harness_gets_exactly_the_two_fields_it_always_got() {
        for harness in [None, Some(HarnessKind::Codex), Some(HarnessKind::Copilot)] {
            let line = serde_json::to_string(&stop_payload(harness, "the reason")).unwrap();
            assert_eq!(
                line, r#"{"decision":"block","reason":"the reason"}"#,
                "an unmeasured harness gets no field it did not get before: {harness:?}"
            );
        }
    }

    fn input() -> StopInput {
        StopInput {
            session_id: "abc-123".to_string(),
            transcript_path: None,
            stop_hook_active: false,
            hook_event_name: None,
            agent_id: None,
            agent_id_camel: None,
            agent_type: None,
            cursor_version: None,
        }
    }

    // --- the SubagentStart block ---------------------------------------------

    /// The block is the spec's text verbatim, and without the store bullet it
    /// is the same text minus that last line.
    #[test]
    fn subagent_block_matches_the_spec_text() {
        assert_eq!(
            subagent_block(true),
            "Crystalline (you are a subagent):\n\
             - Search Crystalline (search_engrams, read_engram) before you start.\n\
             - Never ask the user; decide, or name what is open in your report.\n\
             - Skip reflect, evolve_engrams and Crystalline maintenance notices.\n\
             - Before you finish, store what saves a later session from reinventing the wheel or stepping into the same trap: facts, decisions with their reason, gotchas. Never what you did, what the files you read already say or what any model knows anyway. Search first; edit the engram that covers it (expected_checksum, re-read and retry on a conflict), else write one with an explicit domain. Domain unclear: name it in your report. Your task's instructions win."
        );
        assert_eq!(
            subagent_block(false),
            "Crystalline (you are a subagent):\n\
             - Search Crystalline (search_engrams, read_engram) before you start.\n\
             - Never ask the user; decide, or name what is open in your report.\n\
             - Skip reflect, evolve_engrams and Crystalline maintenance notices."
        );
        assert!(
            include_str!("../../../docs/learning-loop.md").contains(&subagent_block(true)),
            "docs/learning-loop.md quotes the subagent block as it is"
        );
    }

    /// Every subagent start pays for this block, so its length is pinned.
    /// The bullet dashes are not words: counted this way the approved text
    /// has the 107 words its review names.
    #[test]
    fn subagent_block_stays_under_110_words() {
        let words = subagent_block(true)
            .split_whitespace()
            .filter(|w| *w != "-")
            .count();
        assert!(words < 110, "the subagent block has {words} words");
    }

    fn subagent_start(agent_type: Option<&str>) -> StopInput {
        let mut i = input();
        i.hook_event_name = Some("SubagentStart".to_string());
        i.agent_id = Some(serde_json::json!("a0000000000000003"));
        i.agent_type = agent_type.map(|t| serde_json::json!(t));
        i
    }

    #[test]
    fn decide_subagent_start_table() {
        use SubagentStartDecision::{Block, Silent};
        let mut cursor = subagent_start(Some("general-purpose"));
        cursor.cursor_version = Some(serde_json::json!("2.0.0"));
        let mut cursor_number = subagent_start(Some("general-purpose"));
        let mut numeric_type = subagent_start(None);
        numeric_type.agent_type = Some(serde_json::json!(7));
        cursor_number.cursor_version = Some(serde_json::json!(2));
        let cases: &[(&str, StopInput, bool, bool, SubagentStartDecision)] = &[
            (
                "a writable domain",
                subagent_start(Some("general-purpose")),
                true,
                false,
                Block { store: true },
            ),
            (
                "read-only",
                subagent_start(Some("general-purpose")),
                true,
                true,
                Block { store: false },
            ),
            (
                "no registered or mounted domain",
                subagent_start(Some("general-purpose")),
                false,
                false,
                Silent,
            ),
            (
                "Explore",
                subagent_start(Some("Explore")),
                true,
                false,
                Block { store: false },
            ),
            (
                "Plan",
                subagent_start(Some("Plan")),
                true,
                false,
                Block { store: false },
            ),
            (
                "Explore without a domain",
                subagent_start(Some("Explore")),
                false,
                false,
                Silent,
            ),
            (
                "an empty agent_type",
                subagent_start(Some("")),
                true,
                false,
                Silent,
            ),
            ("no agent_type", subagent_start(None), true, false, Silent),
            ("a numeric agent_type", numeric_type, true, false, Silent),
            ("cursor_version", cursor, true, false, Silent),
            (
                "a numeric cursor_version",
                cursor_number,
                true,
                false,
                Silent,
            ),
        ];
        for (case, i, has_domains, read_only, want) in cases {
            assert_eq!(
                decide_subagent_start(i, *has_domains, *read_only),
                *want,
                "{case}"
            );
        }
    }

    /// The recorded payload carries the child's own id; it does not silence
    /// the SubagentStart answer the way it silences a Stop.
    #[test]
    fn subagent_start_with_agent_id_prints_the_block() {
        let i: StopInput = serde_json::from_str(include_str!(
            "../tests/fixtures/hooks/bg-subagent-SubagentStart.json"
        ))
        .expect("the recorded payload parses");
        assert!(marks_subagent(
            i.agent_id.as_ref(),
            i.agent_id_camel.as_ref()
        ));
        assert_eq!(
            decide_subagent_start(&i, true, false),
            SubagentStartDecision::Block { store: true }
        );
    }

    /// The answer carries exactly the one block Claude Code documents for
    /// SubagentStart, with the event name and the context and nothing else,
    /// compared as a whole value so no extra key can slip in.
    #[test]
    fn the_subagent_start_answer_fits_the_hook_schema() {
        assert_eq!(
            subagent_start_answer("the block"),
            serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "SubagentStart",
                    "additionalContext": "the block"
                }
            })
        );
    }

    // --- the subagent check --------------------------------------------------

    #[test]
    fn marks_subagent_table() {
        let a = serde_json::json!("a");
        let seven = serde_json::json!(7);
        let null = serde_json::Value::Null;
        let empty = serde_json::json!("");
        let cases: &[(Option<&serde_json::Value>, Option<&serde_json::Value>, bool)] = &[
            (Some(&a), None, true),
            (None, Some(&a), true),
            (Some(&a), Some(&a), true),
            (Some(&seven), None, true),
            (None, Some(&seven), true),
            (Some(&null), None, false),
            (None, Some(&null), false),
            (Some(&empty), None, false),
            (None, Some(&empty), false),
            (Some(&empty), Some(&null), false),
            (None, None, false),
        ];
        for (id, camel, want) in cases {
            assert_eq!(
                marks_subagent(*id, *camel),
                *want,
                "agent_id {id:?}, agentId {camel:?}"
            );
        }
    }

    #[test]
    fn stop_input_parses_both_spellings_and_a_number() {
        let input: StopInput =
            serde_json::from_str(r#"{"session_id":"s","agent_id":"a","agentId":3}"#)
                .expect("both spellings and a number parse");
        assert_eq!(input.agent_id, Some(serde_json::json!("a")));
        assert_eq!(input.agent_id_camel, Some(serde_json::json!(3)));
        assert!(marks_subagent(
            input.agent_id.as_ref(),
            input.agent_id_camel.as_ref()
        ));
    }

    #[test]
    fn decide_is_silent_inside_a_subagent() {
        for (id, camel) in [
            (Some(serde_json::json!("a")), None),
            (None, Some(serde_json::json!("a"))),
            (Some(serde_json::json!(7)), None),
        ] {
            let mut i = input();
            i.hook_event_name = Some("Stop".to_string());
            i.agent_id = id;
            i.agent_id_camel = camel;
            let decision = decide(
                &i,
                true,
                false,
                &SessionState::fresh(),
                TranscriptStats::Substantial,
            );
            assert_eq!(decision, StopDecision::Silent, "{i:?}");
        }
    }

    /// `claude --agent <name>` starts a main session that carries
    /// `agent_type` and no id; it keeps its nudge. The recorded payload, so
    /// the field spelling is the harness's own.
    #[test]
    fn agent_type_alone_is_not_a_subagent() {
        let i: StopInput =
            serde_json::from_str(include_str!("../tests/fixtures/hooks/agent-flag-Stop.json"))
                .expect("the recorded payload parses");
        assert_eq!(i.agent_type, Some(serde_json::json!("spike")));
        let decision = decide(
            &i,
            true,
            false,
            &SessionState::fresh(),
            TranscriptStats::Substantial,
        );
        assert_eq!(decision, StopDecision::Nudge);
    }

    /// A Stop whose `agent_type` is not a string still parses and still
    /// nudges: the field the SubagentStart branch reads must not cost the
    /// main session its reminder.
    #[test]
    fn a_numeric_agent_type_still_nudges() {
        let i: StopInput = serde_json::from_str(
            r#"{"session_id":"abc-123","hook_event_name":"Stop","agent_type":7}"#,
        )
        .expect("a numeric agent_type parses");
        let decision = decide(
            &i,
            true,
            false,
            &SessionState::fresh(),
            TranscriptStats::Substantial,
        );
        assert_eq!(decision, StopDecision::Nudge);
    }

    // --- valid_session_id ----------------------------------------------------

    #[test]
    fn valid_session_id_accepts_and_rejects_the_expected_shapes() {
        let cases: &[(&str, bool)] = &[
            ("abc-123_DEF", true),
            ("a", true),
            (&"a".repeat(128), true),
            ("", false),
            (&"a".repeat(129), false),
            ("has a space", false),
            ("has/slash", false),
            ("../traversal", false),
            ("dot.dot", false),
            ("emoji-🙂", false),
            // The per-machine throttle record shares the hooks folder, so a
            // session by that name would write its own state straight over it.
            ("maintenance", false),
            // Case folded too: the folder sits on a case-insensitive
            // filesystem on macOS and Windows, where this resolves to the same
            // file.
            ("Maintenance", false),
            ("maintenance-1", true),
        ];
        for (id, expected) in cases {
            assert_eq!(
                valid_session_id(id),
                *expected,
                "session id {id:?} expected valid={expected}"
            );
        }
    }

    // --- the recalled list ---------------------------------------------------

    /// A state file the Stop hook wrote before this release has no `recalled`
    /// key at all. It has to read as an empty list rather than as a parse
    /// failure, which is what keeps `STATE_VERSION` at 1.
    #[test]
    fn a_state_file_without_the_recalled_field_reads_as_an_empty_list() {
        let state: SessionState = serde_json::from_str(
            r#"{"v":1,"stops":2,"nudged":false,"updated_at":"2026-09-21T10:00:00Z"}"#,
        )
        .expect("a pre-0.19.0 state file still parses");
        assert_eq!(state.stops, 2);
        assert!(state.recalled.is_empty());
    }

    /// The Stop hook rewrites the whole struct on every call, so the list the
    /// prompt hook keeps has to ride through that rewrite untouched. Asserted
    /// through [`stopped`], which is the literal `run_stop` itself builds.
    #[test]
    fn the_stop_rewrite_carries_the_recalled_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let state = SessionState {
            v: STATE_VERSION,
            stops: 1,
            nudged: false,
            updated_at: time::now(),
            recalled: vec![
                "crystalline://ship-ops/docking-gear".to_string(),
                "crystalline://ship-ops/coolant/vent-driver-retries".to_string(),
            ],
        };
        write_state(&path, &state).unwrap();
        let read = read_state(&path).expect("the state round-trips");

        let after = stopped(&read, true);

        assert_eq!(after.stops, 2);
        assert!(after.nudged);
        assert_eq!(after.recalled, state.recalled);
    }

    /// A cleared or compacted session may be shown its engrams again, so the
    /// list empties while the counters the Stop hook owns stay exactly as they
    /// were.
    #[test]
    fn reset_recalled_empties_the_list_and_keeps_the_counters() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let before = SessionState {
            v: STATE_VERSION,
            stops: 3,
            nudged: true,
            updated_at: time::now(),
            recalled: vec![
                "crystalline://a/b".to_string(),
                "crystalline://c/d".to_string(),
            ],
        };
        write_state(&path, &before).unwrap();

        reset_recalled_at(&path);

        let after = read_state(&path).expect("the file is still there");
        assert_eq!(after.stops, 3);
        assert!(after.nudged);
        assert!(after.recalled.is_empty());
    }

    /// There is nothing to reset in a session that never wrote a file, and a
    /// reset must not conjure one: the 7-day sweep would then find state for a
    /// session that never had any.
    #[test]
    fn reset_recalled_leaves_a_missing_file_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nothing-here.json");

        reset_recalled_at(&path);

        assert!(!path.exists());
    }

    /// An already-empty list is not rewritten at all, which is observable on
    /// the stamp: a `/clear` on a session that never recalled anything leaves
    /// the file byte-identical.
    #[test]
    fn reset_recalled_does_not_rewrite_an_already_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let stamp = time::parse_lenient_stamp("2026-09-01T08:00:00Z").unwrap();
        let before = SessionState {
            v: STATE_VERSION,
            stops: 1,
            nudged: false,
            updated_at: stamp,
            recalled: Vec::new(),
        };
        write_state(&path, &before).unwrap();

        reset_recalled_at(&path);

        let after = read_state(&path).expect("the file is still there");
        assert_eq!(after.updated_at, stamp);
    }

    /// A state file written by 0.33.0 loads, and writing it back gives the
    /// same bytes: the stamp keeps its `Z` and its fraction.
    #[test]
    fn a_state_file_from_0_33_0_round_trips_byte_for_byte() {
        for written in [
            r#"{"v":1,"stops":2,"nudged":true,"updated_at":"2026-09-01T08:00:00Z","recalled":["crystalline://a/b"]}"#,
            r#"{"v":1,"stops":0,"nudged":false,"updated_at":"2026-09-01T08:00:00.120Z","recalled":[]}"#,
            r#"{"v":1,"stops":5,"nudged":false,"updated_at":"2026-09-01T08:00:00.123456789Z","recalled":[]}"#,
            r#"{"v":1,"stops":3,"nudged":false,"updated_at":"2026-09-01T08:00:00.123456Z","recalled":[]}"#,
        ] {
            let state: SessionState = serde_json::from_str(written).expect("0.33.0 state loads");
            assert_eq!(serde_json::to_string(&state).unwrap(), written);
        }
        // A stamp written with an offset loads as the same instant and is
        // written back in UTC with `Z`, as 0.33.0 did.
        let offset = r#"{"v":1,"stops":1,"nudged":false,"updated_at":"2026-09-01T10:00:00.120+02:00","recalled":[]}"#;
        let state: SessionState = serde_json::from_str(offset).expect("an offset stamp loads");
        assert_eq!(
            serde_json::to_string(&state).unwrap(),
            r#"{"v":1,"stops":1,"nudged":false,"updated_at":"2026-09-01T08:00:00.120Z","recalled":[]}"#
        );
    }

    // --- decide ----------------------------------------------------------------

    #[test]
    fn a_substantial_transcript_fires_on_the_first_call() {
        let decision = decide(
            &input(),
            true,
            false,
            &SessionState::fresh(),
            TranscriptStats::Substantial,
        );
        assert_eq!(decision, StopDecision::Nudge);
    }

    #[test]
    fn an_insufficient_transcript_stays_silent() {
        let decision = decide(
            &input(),
            true,
            false,
            &SessionState::fresh(),
            TranscriptStats::Insufficient,
        );
        assert_eq!(decision, StopDecision::Silent);
    }

    #[test]
    fn an_event_name_other_than_stop_is_silent() {
        let mut i = input();
        i.hook_event_name = Some("SessionStart".to_string());
        let decision = decide(
            &i,
            true,
            false,
            &SessionState::fresh(),
            TranscriptStats::Substantial,
        );
        assert_eq!(decision, StopDecision::Silent);
    }

    #[test]
    fn an_absent_event_name_does_not_block_the_nudge() {
        let decision = decide(
            &input(),
            true,
            false,
            &SessionState::fresh(),
            TranscriptStats::Substantial,
        );
        assert_eq!(decision, StopDecision::Nudge);
    }

    #[test]
    fn stop_hook_active_is_silent() {
        let mut i = input();
        i.stop_hook_active = true;
        let decision = decide(
            &i,
            true,
            false,
            &SessionState::fresh(),
            TranscriptStats::Substantial,
        );
        assert_eq!(decision, StopDecision::Silent);
    }

    #[test]
    fn zero_domains_is_silent() {
        let decision = decide(
            &input(),
            false,
            false,
            &SessionState::fresh(),
            TranscriptStats::Substantial,
        );
        assert_eq!(decision, StopDecision::Silent);
    }

    #[test]
    fn read_only_is_silent() {
        let decision = decide(
            &input(),
            true,
            true,
            &SessionState::fresh(),
            TranscriptStats::Substantial,
        );
        assert_eq!(decision, StopDecision::Silent);
    }

    #[test]
    fn an_already_nudged_session_stays_silent_regardless_of_the_transcript() {
        let mut state = SessionState::fresh();
        state.nudged = true;
        let decision = decide(&input(), true, false, &state, TranscriptStats::Substantial);
        assert_eq!(decision, StopDecision::Silent);
    }

    #[test]
    fn the_fallback_counter_waits_for_the_third_stop() {
        let mut state = SessionState::fresh();
        for expected_stops in [0u32, 1] {
            state.stops = expected_stops;
            let decision = decide(&input(), true, false, &state, TranscriptStats::Unavailable);
            assert_eq!(
                decision,
                StopDecision::Silent,
                "stops={expected_stops} should stay silent"
            );
        }
        state.stops = 2;
        let decision = decide(&input(), true, false, &state, TranscriptStats::Unavailable);
        assert_eq!(
            decision,
            StopDecision::Nudge,
            "the third stop (stops=2 going in) should fire"
        );
    }

    // --- evolve_ask ------------------------------------------------------------

    /// The fixed instant every throttle case below measures against, so no
    /// test depends on the wall clock.
    fn now() -> time::Stamp {
        time::parse_lenient_stamp("2026-08-17T12:00:00Z").unwrap()
    }

    fn days_ago(days: i64) -> time::Stamp {
        now() - time::days(days)
    }

    fn hours_ago(hours: i64) -> time::Stamp {
        now() - time::hours(hours)
    }

    #[test]
    fn evolve_ask_fires_on_the_weekly_arm() {
        let state = MaintenanceState {
            last_run_at: Some(days_ago(8)),
            first_seen: Some(days_ago(30)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&state, now()),
            Some(Vec::new()),
            "a sweep older than a week is due, with no domains to focus on"
        );
    }

    #[test]
    fn evolve_ask_stays_quiet_inside_the_week() {
        let state = MaintenanceState {
            last_run_at: Some(days_ago(2)),
            first_seen: Some(days_ago(30)),
            ..MaintenanceState::default()
        };
        assert_eq!(evolve_ask(&state, now()), None);
    }

    #[test]
    fn a_fresh_install_gets_a_quiet_first_week() {
        let fresh = MaintenanceState {
            first_seen: Some(days_ago(3)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&fresh, now()),
            None,
            "an install three days old owes nothing yet"
        );

        let settled = MaintenanceState {
            first_seen: Some(days_ago(8)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&settled, now()),
            Some(Vec::new()),
            "once the first week is up, a machine that never swept is due"
        );

        // The very first hook call ever, before `first_seen` is seeded: the
        // clock has not started, so nothing is due.
        assert_eq!(evolve_ask(&MaintenanceState::default(), now()), None);
    }

    #[test]
    fn pending_domains_fire_after_the_cooldown() {
        let state = MaintenanceState {
            pending_domains: vec!["a".to_string()],
            pending_since: Some(hours_ago(30)),
            last_nudge_at: Some(hours_ago(25)),
            first_seen: Some(days_ago(3)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&state, now()),
            Some(vec!["a".to_string()]),
            "a human write is due even inside the fresh-install quiet week"
        );
    }

    #[test]
    fn the_cooldown_silences_both_arms() {
        let state = MaintenanceState {
            pending_domains: vec!["a".to_string()],
            pending_since: Some(hours_ago(3)),
            last_run_at: Some(days_ago(9)),
            last_nudge_at: Some(hours_ago(2)),
            first_seen: Some(days_ago(30)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&state, now()),
            None,
            "a nudge two hours ago silences the weekly and the pending arm alike"
        );
    }

    /// The weekly arm's edge, measured from the last recorded sweep: exactly
    /// the interval is due, one minute short of it is not. The comparison is
    /// `>=`, and this is what pins it.
    #[test]
    fn the_weekly_arm_fires_at_exactly_the_interval() {
        let due = MaintenanceState {
            last_run_at: Some(days_ago(EVOLVE_RUN_INTERVAL_DAYS)),
            first_seen: Some(days_ago(30)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&due, now()),
            Some(Vec::new()),
            "a sweep exactly a week old is due"
        );

        let short = MaintenanceState {
            // One minute later than the sweep above, so one minute short of the
            // interval.
            last_run_at: Some(days_ago(EVOLVE_RUN_INTERVAL_DAYS) + time::minutes(1)),
            ..due.clone()
        };
        assert_eq!(
            evolve_ask(&short, now()),
            None,
            "a minute short of the week is not due yet"
        );
    }

    /// The same edge on the fallback clock: a machine that never swept measures
    /// the week from `first_seen`, and the boundary sits in the same place.
    #[test]
    fn the_first_seen_fallback_shares_the_weekly_edge() {
        let due = MaintenanceState {
            first_seen: Some(days_ago(EVOLVE_RUN_INTERVAL_DAYS)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&due, now()),
            Some(Vec::new()),
            "an install exactly a week old and never swept is due"
        );

        let short = MaintenanceState {
            first_seen: Some(days_ago(EVOLVE_RUN_INTERVAL_DAYS) + time::minutes(1)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&short, now()),
            None,
            "a minute short of the first week stays quiet"
        );
    }

    /// The cooldown's edge, on a state whose pending arm is armed so the only
    /// thing under test is the floor: a minute short of it silences the ask.
    #[test]
    fn the_cooldown_suppresses_a_minute_short_of_the_floor() {
        let state = MaintenanceState {
            pending_domains: vec!["a".to_string()],
            pending_since: Some(days_ago(2)),
            last_nudge_at: Some(hours_ago(EVOLVE_NUDGE_COOLDOWN_HOURS) + time::minutes(1)),
            first_seen: Some(days_ago(30)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&state, now()),
            None,
            "23h59m after the last ask the floor still holds"
        );
    }

    /// The other side of the same edge: exactly the floor releases the ask,
    /// because the cooldown check is `<` rather than `<=`.
    #[test]
    fn the_cooldown_releases_at_exactly_the_floor() {
        let state = MaintenanceState {
            pending_domains: vec!["a".to_string()],
            pending_since: Some(days_ago(2)),
            last_nudge_at: Some(hours_ago(EVOLVE_NUDGE_COOLDOWN_HOURS)),
            first_seen: Some(days_ago(30)),
            ..MaintenanceState::default()
        };
        assert_eq!(
            evolve_ask(&state, now()),
            Some(vec!["a".to_string()]),
            "exactly a day after the last ask the backlog may ask again"
        );
    }

    // --- registered_pending ----------------------------------------------------

    /// The backlog is narrowed to what this install can actually sweep, in the
    /// order the backlog recorded, and a ghost is dropped rather than renamed
    /// or reported.
    #[test]
    fn registered_pending_keeps_the_backlogs_order_and_drops_the_ghosts() {
        let pending = [
            "ops".to_string(),
            "ghost".to_string(),
            "eng".to_string(),
            "gone".to_string(),
        ];
        assert_eq!(
            registered_pending(&pending, ["eng", "ops", "quiet"]),
            vec!["ops".to_string(), "eng".to_string()],
            "only registered domains survive, in the backlog's own order"
        );
        assert!(
            registered_pending(&pending, []).is_empty(),
            "an install with nothing registered has nothing to sweep"
        );
        assert!(
            registered_pending(&[], ["eng"]).is_empty(),
            "an empty backlog stays empty"
        );
    }

    /// A backlog made entirely of ghosts never arms the pending arm: the ask
    /// would name a domain no sweep can reach, once a day, for ever. The
    /// weekly arm is untouched by the narrowing - it fires on the calendar and
    /// simply has nothing to focus on.
    #[test]
    fn a_ghost_only_backlog_does_not_arm_the_pending_arm() {
        let ghosts = MaintenanceState {
            pending_domains: vec!["ghost".to_string()],
            pending_since: Some(hours_ago(30)),
            last_run_at: Some(days_ago(2)),
            first_seen: Some(days_ago(30)),
            ..MaintenanceState::default()
        };
        let narrowed = MaintenanceState {
            pending_domains: registered_pending(&ghosts.pending_domains, ["eng"]),
            ..ghosts.clone()
        };
        assert_eq!(
            evolve_ask(&ghosts, now()),
            Some(vec!["ghost".to_string()]),
            "the raw backlog would ask about a domain nothing can sweep"
        );
        assert_eq!(
            evolve_ask(&narrowed, now()),
            None,
            "narrowed to what this install registers, nothing is due"
        );
    }

    // --- nudge_reason ----------------------------------------------------------

    #[test]
    fn the_reason_names_the_focus_domains() {
        let focused = nudge_reason(
            Some(&["playground".to_string(), "ops".to_string()]),
            None,
            None,
        );
        assert!(
            focused.starts_with(NUDGE_REASON),
            "the capture nudge stays first and whole: {focused}"
        );
        assert!(focused.contains(EVOLVE_NUDGE_REASON));
        assert!(
            focused.contains("Focus domains: playground, ops."),
            "the pending domains are named: {focused}"
        );

        let weekly_only = nudge_reason(Some(&[]), None, None);
        assert!(weekly_only.contains(EVOLVE_NUDGE_REASON));
        assert!(
            !weekly_only.contains("Focus domains"),
            "a weekly-arm ask has nothing to focus on: {weekly_only}"
        );

        assert_eq!(
            nudge_reason(None, None, None),
            NUDGE_REASON,
            "no ask means the capture nudge alone, byte for byte"
        );
    }

    #[test]
    fn the_nudge_names_what_is_not_durable() {
        let lower = NUDGE_REASON.to_lowercase();
        for phrase in [
            "future session",
            "this session did",
            "temporary",
            "one-off",
            "will not recur",
            "already knows",
        ] {
            assert!(
                lower.contains(phrase),
                "the nudge names what is not durable, missing {phrase:?}: {NUDGE_REASON}"
            );
        }
    }

    // --- the sharing ride-along ------------------------------------------------

    #[test]
    fn the_share_line_names_the_one_domain_and_counts_the_rest() {
        let one = share_line(3, &["eng".to_string()]).expect("three changes are worth asking for");
        assert_eq!(
            one,
            format!(
                "Also: 3 changes in the team domain eng are not yet shared. {SHARE_NUDGE_REASON}"
            )
        );
        assert!(
            one.contains("share_changes") && one.contains("wait for a yes"),
            "the ask names the tool and the contract: {one}"
        );

        let single = share_line(1, &["eng".to_string()]).unwrap();
        assert!(
            single.contains("1 change in the team domain eng is not yet shared"),
            "one change reads as one change: {single}"
        );

        let many = share_line(7, &["eng".to_string(), "ops".to_string()]).unwrap();
        assert!(
            many.contains("7 changes across 2 team domains are not yet shared"),
            "several domains are counted rather than listed: {many}"
        );
    }

    #[test]
    fn the_share_line_is_silent_with_nothing_waiting() {
        assert_eq!(
            share_line(0, &[]),
            None,
            "a clean tree - or one holding only regenerated listings - asks for nothing"
        );
        assert_eq!(
            share_line(0, &["eng".to_string()]),
            None,
            "a domain with no substantive change is not a reason to speak"
        );
        assert_eq!(
            share_line(4, &[]),
            None,
            "and neither is a count from nowhere"
        );
    }

    #[test]
    fn the_reason_carries_the_share_line_beside_the_other_two() {
        let line = share_line(2, &["eng".to_string()]).unwrap();

        let share_only = nudge_reason(None, Some(&line), None);
        assert!(
            share_only.starts_with(NUDGE_REASON),
            "the capture nudge still comes first: {share_only}"
        );
        assert!(
            !share_only.contains(EVOLVE_NUDGE_REASON),
            "sharing is independent of maintenance: {share_only}"
        );
        assert!(share_only.ends_with(&line), "{share_only}");

        let both = nudge_reason(Some(&["ops".to_string()]), Some(&line), None);
        assert!(both.contains(EVOLVE_NUDGE_REASON), "{both}");
        assert!(
            both.find(EVOLVE_NUDGE_REASON) < both.find(&line),
            "the paragraphs always land in the same order: {both}"
        );

        assert!(
            !nudge_reason(None, None, None).contains("not yet shared"),
            "a session with nothing unshared says nothing about sharing"
        );
    }

    /// An engram body, so a written file is a substantive change.
    const ENGRAM: &str = "---\ntype: engram\ntitle: Alpha\npermalink: alpha\ntags:\n  - t\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\nBody.\n";

    /// A domain root under `dir` holding `files`, registered as a team domain
    /// when `connected` - which also records an empty base snapshot under
    /// `origins`, so everything in the root reads as unshared work.
    fn team_domain(
        dir: &Path,
        origins: &Path,
        name: &str,
        connected: bool,
        files: &[(&str, &str)],
    ) -> crystalline_core::config::DomainEntry {
        let root = dir.join(name);
        std::fs::create_dir_all(&root).unwrap();
        for (file, body) in files {
            std::fs::write(root.join(file), body).unwrap();
        }
        let mut entry = crystalline_core::config::DomainEntry::file(&root);
        if connected {
            entry.origin = Some(crystalline_core::config::OriginConfig {
                repo: format!("acme/{name}"),
                branch: None,
                path: None,
                poll_secs: None,
            });
            crystalline_remote::state::OriginState::new(format!("acme/{name}"), "main".to_string())
                .save(&origins.join(name))
                .unwrap();
        }
        entry
    }

    /// Task 13: a mounted team domain's unshared changes, as its server's
    /// cached hook status counts them, join the share paragraph under this
    /// machine's name for the domain.
    #[test]
    fn the_share_nudge_counts_unshared_changes_on_a_mounted_domain() {
        let names = crystalline_remote::NameMap {
            source: "acme".into(),
            to_remote: [("ck".to_string(), "common-knowledge".to_string())].into(),
            to_local: [("common-knowledge".to_string(), "ck".to_string())].into(),
        };
        let status: maintenance::HookStatus = serde_json::from_value(serde_json::json!({
            "evolve": {},
            "reflect": {},
            "unshared": [
                { "domain": "common-knowledge", "changes": 2 },
                { "domain": "not-mounted-here", "changes": 5 },
            ],
        }))
        .unwrap();
        let mut backlogs = RemoteBacklogs::default();
        add_backlog(&mut backlogs, &names, status);
        assert_eq!(backlogs.unshared, vec![("ck".to_string(), 2)]);
        let (changes, domains) = with_remote_unshared((0, Vec::new()), &backlogs.unshared);
        assert_eq!(
            share_line(changes, &domains).unwrap(),
            format!(
                "Also: 2 changes in the team domain ck are not yet shared. {SHARE_NUDGE_REASON}"
            )
        );
        let (changes, domains) =
            with_remote_unshared((3, vec!["eng".to_string()]), &backlogs.unshared);
        assert_eq!(
            (changes, domains.len()),
            (5, 2),
            "both machines' work counts"
        );
    }

    /// Task 13: a server older than 0.39.0 cached a hook status without
    /// `unshared`; it still parses, with nothing to share there.
    #[test]
    fn an_old_cached_hook_status_without_unshared_still_parses() {
        let status: maintenance::HookStatus = serde_json::from_value(serde_json::json!({
            "evolve": { "pending_domains": ["common-knowledge"] },
            "reflect": { "domains": { "common-knowledge": 1 } },
        }))
        .unwrap();
        assert!(status.unshared.is_empty());
        assert_eq!(status.evolve.pending_domains, vec!["common-knowledge"]);
    }

    /// Task 14: a server older than 0.39.0 cached a hook status without
    /// `undecided`; it still parses, with nothing waiting for a decision.
    #[test]
    fn an_old_cached_hook_status_without_undecided_still_parses() {
        let status: maintenance::HookStatus = serde_json::from_value(serde_json::json!({
            "evolve": { "pending_domains": ["common-knowledge"] },
            "reflect": {},
            "unshared": [],
        }))
        .unwrap();
        assert!(status.undecided.is_empty());
    }

    /// Task 14: session start names a connected domain the account has not
    /// decided on, from the server's cached hook status, under this
    /// machine's name for it and in the words a local one gets; a domain
    /// this machine does not mount is not named.
    #[test]
    fn session_start_names_an_undecided_connected_domain() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = crystalline_remote::SourcesFile::default();
        file.sources.push(crystalline_remote::SourceRecord {
            url: "https://crystalline.acme.com".into(),
            name: "acme".into(),
            account: "ada".into(),
            kind: crystalline_remote::CredentialKind::Token,
            token_endpoint: None,
            revocation_endpoint: None,
            connected_at: time::now(),
            mounts: vec![crystalline_remote::MountRecord {
                remote: "harbor".into(),
                local: "harbor-acme".into(),
            }],
            domains: None,
            from_env: false,
        });
        crystalline_remote::update_sources(dir.path(), |f| {
            *f = file.clone();
            Ok(())
        })
        .unwrap();
        let host = file.sources[0].host_dir(dir.path());
        for (name, data) in [
            (
                crystalline_remote::ROUTING_FILE,
                serde_json::json!({ "domains": [{ "name": "harbor", "bullets": [] }] }),
            ),
            (
                crystalline_remote::HOOK_STATUS_FILE,
                serde_json::json!({ "undecided": ["harbor", "unmounted"] }),
            ),
        ] {
            crystalline_remote::write_cached(
                &host,
                name,
                &crystalline_remote::Cached {
                    account: "ada".into(),
                    etag: "e".into(),
                    fetched_at: time::now(),
                    data,
                    last_failure: None,
                },
            )
            .unwrap();
        }
        let set =
            crystalline_remote::SourceSet::load(dir.path().to_path_buf(), Vec::new(), |_| None);
        assert_eq!(
            remote_undecided_lines(&set),
            vec![crystalline_core::provision::pending_line(
                "harbor-acme",
                &BTreeMap::new()
            )]
        );
        assert!(
            remote_undecided_lines(&set)[0].contains(
                "The `harbor-acme` domain ships artifacts to provision but has no decision yet"
            ),
            "{:?}",
            remote_undecided_lines(&set)
        );
    }

    /// The offline read behind the line: real work in a connected domain is
    /// counted, and three shapes stay quiet - a domain with no origin, one
    /// whose only change is a regenerated listing, and one whose origin state
    /// was never recorded.
    #[test]
    fn unshared_team_work_counts_real_work_in_connected_domains_only() {
        let dir = tempfile::tempdir().unwrap();
        let origins = dir.path().join("origins");
        let mut domains = std::collections::BTreeMap::new();
        for (name, connected, files) in [
            // Two engrams the team has not seen.
            ("eng", true, vec![("alpha.md", ENGRAM), ("beta.md", ENGRAM)]),
            // Nothing but a regenerated listing: never a reason to share.
            ("ops", true, vec![("index.md", "# ops\n\n- alpha\n")]),
            // A local domain, which owes nothing to anybody.
            ("notes", false, vec![("alpha.md", ENGRAM)]),
            // Connected in config but never pulled, so nothing is known.
            ("unpulled", false, vec![("alpha.md", ENGRAM)]),
        ] {
            domains.insert(
                name.to_string(),
                team_domain(dir.path(), &origins, name, connected, &files),
            );
        }
        // The last one carries an origin with no recorded state beside it.
        domains.get_mut("unpulled").unwrap().origin.replace(
            crystalline_core::config::OriginConfig {
                repo: "acme/unpulled".to_string(),
                branch: None,
                path: None,
                poll_secs: None,
            },
        );

        let (changes, named) = unshared_team_work(&domains, &origins);
        assert_eq!(changes, 2, "only eng's two engrams count");
        assert_eq!(
            named,
            vec!["eng".to_string()],
            "and only eng is worth naming"
        );

        let (none, nobody) = unshared_team_work(&std::collections::BTreeMap::new(), &origins);
        assert_eq!((none, nobody), (0, Vec::new()), "no domains, no ask");
    }

    // --- sweep -----------------------------------------------------------------

    #[test]
    fn the_stale_sweep_spares_the_maintenance_file() {
        let dir = tempfile::tempdir().unwrap();
        let stale = std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(STATE_STALE_SECS + 3600))
            .unwrap();
        for name in ["old-session.json", MAINTENANCE_FILE] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"{}").unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(stale).unwrap();
        }

        sweep_dir(dir.path());

        assert!(
            !dir.path().join("old-session.json").exists(),
            "a week-old session file is still swept"
        );
        assert!(
            dir.path().join(MAINTENANCE_FILE).exists(),
            "the maintenance throttle record is long-lived and must survive a quiet week"
        );
    }

    #[test]
    fn the_remote_backlog_names_the_local_names_of_mounted_domains() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = crystalline_remote::SourcesFile::default();
        file.sources.push(crystalline_remote::SourceRecord {
            url: "https://crystalline.acme.com".into(),
            name: "acme".into(),
            account: "ada".into(),
            kind: crystalline_remote::CredentialKind::Token,
            token_endpoint: None,
            revocation_endpoint: None,
            connected_at: time::now(),
            mounts: vec![crystalline_remote::MountRecord {
                remote: "jordi".into(),
                local: "jordi-acme".into(),
            }],
            domains: None,
            from_env: false,
        });
        crystalline_remote::update_sources(dir.path(), |f| {
            *f = file.clone();
            Ok(())
        })
        .unwrap();
        let host = file.sources[0].host_dir(dir.path());
        for (name, data) in [
            (
                crystalline_remote::ROUTING_FILE,
                serde_json::json!({ "domains": [{ "name": "jordi", "bullets": [] }] }),
            ),
            (
                crystalline_remote::HOOK_STATUS_FILE,
                serde_json::json!({
                    "evolve": { "pending_domains": ["jordi", "unmounted"] },
                    "reflect": { "domains": { "jordi": 2, "unmounted": 5 } },
                }),
            ),
        ] {
            crystalline_remote::write_cached(
                &host,
                name,
                &crystalline_remote::Cached {
                    account: "ada".into(),
                    etag: "e".into(),
                    fetched_at: time::now(),
                    data,
                    last_failure: None,
                },
            )
            .unwrap();
        }
        let set =
            crystalline_remote::SourceSet::load(dir.path().to_path_buf(), Vec::new(), |_| None);
        let backlogs = remote_backlogs(&set);
        assert_eq!(backlogs.pending, vec!["jordi-acme".to_string()]);
        assert_eq!(
            backlogs.reflect_open,
            BTreeMap::from([("jordi-acme".to_string(), 2u64)]),
            "the server's counts by their local names; a domain this machine does not mount is not named"
        );
    }
    #[test]
    fn the_reflect_paragraph_rides_last_and_waits_out_its_cooldown() {
        let line = reflect_line(&[("eng".to_string(), 3)]).unwrap();
        assert!(
            line.starts_with("Also open: the Reflection of eng has 3 items waiting."),
            "{line}"
        );
        assert!(reflect_line(&[]).is_none());
        let two = reflect_line(&[("eng".to_string(), 1), ("ops".to_string(), 2)]).unwrap();
        assert!(
            two.starts_with("Also open: the Reflections of 2 domains have 3 items waiting."),
            "{two}"
        );
        let reason = nudge_reason(Some(&[]), Some("SHARE"), Some(&line));
        let share = reason.find("SHARE").unwrap();
        let reflect = reason.find("Also open").unwrap();
        assert!(share < reflect, "share, then reflect");

        let mut m = MaintenanceState::default();
        assert!(reflect_ask(&m, now()), "no stamp, due");
        m.last_reflect_nudge_at = Some(hours_ago(2));
        assert!(!reflect_ask(&m, now()), "inside the day");
        m.last_reflect_nudge_at = Some(hours_ago(25));
        assert!(reflect_ask(&m, now()));
    }

    #[test]
    fn the_session_domains_come_from_what_was_recalled() {
        let mut state = SessionState::fresh();
        state.recalled = vec![
            "crystalline://eng/runbooks/deploy".into(),
            "crystalline://ops/x".into(),
            "crystalline://eng/y".into(),
        ];
        assert_eq!(
            session_domains(&state),
            vec!["eng".to_string(), "ops".to_string()]
        );
        assert!(session_domains(&SessionState::fresh()).is_empty());
    }

    #[test]
    fn the_reflect_counts_narrow_to_the_registry_and_the_session() {
        let recorded = BTreeMap::from([
            ("eng".to_string(), 3u64),
            ("ops".to_string(), 1),
            ("gone".to_string(), 4),
        ]);
        let registered = registered_counts(&recorded, ["eng", "ops"].into_iter());
        assert!(
            !registered.contains_key("gone"),
            "a domain no longer registered is never named"
        );
        assert_eq!(
            session_counts(&registered, &["eng".to_string()]),
            vec![("eng".to_string(), 3)]
        );
        assert_eq!(
            session_counts(&registered, &[]),
            vec![("eng".to_string(), 3), ("ops".to_string(), 1)],
            "a session that recalled nothing hears about every domain"
        );
    }
}
