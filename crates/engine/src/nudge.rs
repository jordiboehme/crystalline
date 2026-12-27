//! The three asks a write receipt carries: share what the team has not seen
//! yet, run the maintenance sweep when it is due, and work a Reflection's
//! queue when it has open items.
//!
//! The Stop hook already gives a person these at the end of a session
//! (`crates/cli/src/hook.rs`). An agent working over MCP never sees a Stop
//! hook - it may be talking to this daemon from another machine, another
//! harness or no harness at all - so the same asks ride along on the one
//! surface every agent does meet: the receipt it gets back from a write.
//!
//! Three rules shape what is emitted, and all three exist so a trailer never
//! becomes noise an agent learns to skip:
//!
//! - **at most one line per receipt.** Share first, because unshared work is
//!   somebody else's problem until it is shared; the maintenance ask gets its
//!   chance only on a receipt the share ask did not take, and the Reflection
//!   ask only on one neither of the two took;
//! - **once per cooldown per identity** ([`crate::maintenance::mcp_nudge_due`]),
//!   so an agent capturing twenty engrams in a row meets each ask once, and two
//!   agents sharing one daemon each meet it on their own clock;
//! - **recorded when emitted, never when merely computed.** A receipt that says
//!   nothing spends nothing, so the ask still lands on the first write after
//!   there is something to say.
//!
//! The share wording is the hook's own, byte for byte
//! ([`MCP_SHARE_NUDGE_REASON`]): `crates/service` cannot depend on
//! `crates/cli`, so the sentence is copied rather than imported, and a test in
//! the CLI's own suite pins the copy against the original.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use crystalline_core::config::GlobalConfig;
use crystalline_core::time::{self, Stamp};

use crate::engine::Engine;
use crate::maintenance::{self, MaintenanceState, NudgeKind, mcp_nudge_due};

/// What every line this module emits starts with, so an agent can tell the
/// knowledge base's own voice from the receipt it is attached to.
///
/// [`MCP_EVOLVE_NUDGE`] spells the same five characters out rather than
/// composing them, because the brief pins that constant as one literal. The two
/// therefore move together or not at all: a prefix changed here alone would
/// leave the maintenance ask on the old one, and the test that counts asks
/// counts this prefix.
pub const MCP_NUDGE_PREFIX: &str = "[crystalline] ";

/// The tail of the sharing ask, a byte-for-byte copy of the Stop hook's
/// `SHARE_NUDGE_REASON` (`crates/cli/src/hook.rs`).
///
/// Copied rather than imported because the dependency direction forbids the
/// import: `crates/service` sits below `crates/cli`, and the hook is the CLI's.
/// The two are pinned equal by `the_mcp_share_nudge_mirrors_the_hook_byte_for_byte`
/// in the CLI's own test suite, so a reword on either side fails there rather
/// than drifting into two dialects of one ask.
///
/// Number-neutral, like the original: [`share_nudge_line`] agrees with itself
/// in number and then hands off to this sentence, which refers back to the
/// whole delta as "that work".
pub const MCP_SHARE_NUDGE_REASON: &str = "If that work is done, propose sharing it with share_changes so the team has it and the team's archive stays current - and wait for a yes.";

/// The maintenance ask, whole. One line rather than the hook's paragraph: a
/// receipt is read mid-task, so it names the tool, the two authority classes
/// and nothing else.
///
/// It opens with [`MCP_NUDGE_PREFIX`]'s five characters, written out rather
/// than composed because the brief pins this literal. Change one and change the
/// other.
pub const MCP_EVOLVE_NUDGE: &str = "[crystalline] Knowledge maintenance is due: call evolve_engrams and work the queue - mechanical findings directly, judgment findings one at a time with a yes.";

/// How long a machine may go without a consolidation sweep before the
/// maintenance ask arms itself: one week, measured from the last recorded
/// sweep or, when none was ever recorded, from the day the Stop hook first saw
/// this machine.
///
/// The Stop hook's `EVOLVE_RUN_INTERVAL_DAYS` under another name, for the
/// reason [`MCP_SHARE_NUDGE_REASON`] is copied: the constant is the CLI's and
/// the dependency direction forbids the import. Both arms below are the arms
/// that hook reads, so the two surfaces ask on the same evidence.
const EVOLVE_RUN_INTERVAL_DAYS: i64 = 7;

/// The Reflection ask, whole. It opens with [`MCP_NUDGE_PREFIX`]'s five
/// characters, written out like [`MCP_EVOLVE_NUDGE`] does.
pub const MCP_REFLECT_NUDGE: &str = "[crystalline] A Reflection you curate has open items: call reflect and work the queue - what people changed first, then what the engrams changed.";

/// What stands in for the identity when a call carries no account: a stdio
/// session, or an HTTP instance that asks nobody to authenticate.
///
/// One key per machine rather than one per session, so a harness that opens a
/// fresh session per task does not meet the same ask on every one of them.
///
/// Reserved, therefore: an account literally named `instance` shares this
/// cadence, which costs it at worst a silent receipt somebody else's session
/// earned. Nothing here is authorization, so that is the whole of the
/// consequence.
pub const INSTANCE_KEY: &str = "instance";

/// Whose cadence a call runs on: the account it authenticated as, or the
/// instance when it has none.
pub(crate) fn identity_key(identity: Option<&str>) -> &str {
    identity.unwrap_or(INSTANCE_KEY)
}

/// The sharing ask for `count` unshared changes across `domains`.
///
/// One domain is named, because naming it is what lets an agent act without
/// asking which; several are counted, because a list of names would push the
/// instruction out of sight. The counts agree with themselves in number, so a
/// single change never reads as "1 changes". Both rules are the Stop hook's
/// `share_line`, which is the line this one has to read like.
///
/// Callers hand it a delta they have already found to be non-empty; it renders
/// what it is given rather than deciding whether there is anything to say.
pub fn share_nudge_line(count: u64, domains: &[String]) -> String {
    let what = if count == 1 {
        "1 change".to_string()
    } else {
        format!("{count} changes")
    };
    let verb = if count == 1 { "is" } else { "are" };
    let where_ = if domains.len() == 1 {
        format!("in the team domain {}", domains[0])
    } else {
        format!("across {} team domains", domains.len())
    };
    format!("{MCP_NUDGE_PREFIX}{what} {where_} {verb} not yet shared. {MCP_SHARE_NUDGE_REASON}")
}

/// How long one team domain's walked answer is trusted before the walk is paid
/// again: a minute.
///
/// Short deliberately, and much shorter than the ask's own cooldown. The
/// unshared work this arm looks for is CREATED by the very writes that carry
/// these receipts, so a memo as long as the cooldown would hide an agent's own
/// work from it for hours. A minute bounds the cost - twenty captures in a row
/// pay for one walk rather than twenty - while keeping the ask within a minute
/// of the work that earned it.
const SHARE_MEMO_TTL: Duration = Duration::from_secs(60);

/// What one team domain is keyed by, in the memo and in the walk counter
/// beside it: its folder, paired with the origin state directory the answer
/// was actually read against. See [`SHARE_MEMO`]'s doc for why the folder
/// alone is not enough.
type DomainKey = (String, String);

/// What the share arm last found for one team domain, and when.
///
/// Keyed by the folder rather than the domain name: the name is per-install
/// configuration and two engines in one process (which is what the test suite
/// is) can register the same name for different folders, while a folder is the
/// thing actually walked. The folder alone is not enough, though: what the
/// walk answers is the folder read against ONE domain's own origin state
/// directory (`Engine::origin_state_dir`), and two domain names can register
/// the very same folder under different origins directories - the same test
/// suite shape again, one process, two engines. The state directory is in the
/// key beside the folder for exactly that reason: without it, the second of
/// two such names to ask would be answered with the first's count for up to
/// [`SHARE_MEMO_TTL`].
///
/// Process-local and deliberately not persisted: it is a cost bound, not a
/// decision record. Losing it on restart costs one walk.
static SHARE_MEMO: LazyLock<Mutex<HashMap<DomainKey, (Instant, u64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// [`DomainKey`] for one team domain's folder and origin state directory.
fn memo_key(root: &Path, state_dir: &Path) -> DomainKey {
    (root.display().to_string(), state_dir.display().to_string())
}

/// Take [`SHARE_MEMO`], ignoring poisoning: a panicking reader leaves a map
/// that is still a map, and a cost bound is no reason to bring a daemon down.
fn memo() -> std::sync::MutexGuard<'static, HashMap<DomainKey, (Instant, u64)>> {
    SHARE_MEMO
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How many times the share arm has gone past the memo to an actual walk, per
/// domain, for the test that pins the memo. A test seam: neither the counter
/// nor its increment is compiled into a released binary.
///
/// **Per domain rather than one total for the process**, under the same key the
/// memo itself uses. Two tests in one binary walk two different temporary
/// domains, and `cargo test` runs a binary's tests as threads in one process,
/// so a single total would make each one's assertion depend on when the other
/// happened to run. Keyed, each test reads only its own domain's walks, and a
/// third test added later changes nothing.
#[cfg(any(test, feature = "testing"))]
static SHARE_WALKS: LazyLock<Mutex<HashMap<DomainKey, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// How many walks this process has paid for on `root`'s folder read against
/// `state_dir`, since it started.
#[cfg(any(test, feature = "testing"))]
pub fn share_walks_for(root: &Path, state_dir: &Path) -> u64 {
    SHARE_WALKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&memo_key(root, state_dir))
        .copied()
        .unwrap_or(0)
}

/// Count one paid walk on `key`. A no-op in a released binary.
#[cfg(any(test, feature = "testing"))]
fn count_walk(key: &DomainKey) {
    *SHARE_WALKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(key.clone())
        .or_default() += 1;
}

/// Count one paid walk on `key`. A no-op in a released binary.
#[cfg(not(any(test, feature = "testing")))]
fn count_walk(_key: &DomainKey) {}

/// The one line a write receipt carries, or `None` when nothing is due:
/// share, then evolve, then reflect - the first that is due and has something
/// to say.
///
/// `scope` is the same caller as the access rules see it: the share ask leaves
/// out every team domain [`Engine::hidden_for`] screens from it.
///
/// `identity` is the account the call authenticated as, `None` for a stdio
/// session and for an instance with MCP authentication off. It answers two
/// questions at once, and they are not the same question:
///
/// - **whose cadence this is** (`identity_key`), where `None` keys on the
///   instance;
/// - **whose drafts to count** in a domain that reviews changes before they
///   land, where `None` means the machine owner
///   ([`crate::engine::OWNER_IDENTITY_NAME`]), which is what
///   [`crate::scope::overlay_actor`] answers for the local surfaces. The one
///   scope where the two disagree is an unauthenticated HTTP caller, and that
///   caller is refused by a reviewing domain's write gate long before it can
///   reach a receipt.
///
/// Cost is bounded on purpose, because this runs on every successful write:
/// both throttles are read FIRST out of one small JSON file and a receipt with
/// neither ask open leaves without reading anything else at all - not even the
/// configuration, which is a whole-snapshot clone. Past that, a domain with no
/// origin is never looked at, a reviewing domain is answered from index rows
/// rather than by staging a share (which pulls, over the network, and has no
/// business inside a write receipt), and the one walk that is left is memoized
/// per folder for a minute (`SHARE_MEMO_TTL`) and run off the runtime's threads.
///
/// **The read and the record are not one atomic step**, and deliberately not:
/// two writes from one identity arriving at once both read "due" and both emit,
/// so a cooldown window can carry two trailers. An agent serializes its own
/// tool calls, so the case is rare; the cost when it happens is one extra
/// sentence; and the alternative is a lock on the path of every write, which is
/// a real cost paid against a cosmetic one.
///
/// The reflect arm asks only when the daemon's record (`reflect_open`, one
/// count tick old at most) names an open Reflection, and then counts live for
/// this caller over the recorded domains alone, so a write while nothing is
/// open costs no queue detection. A count that fails is logged and asks
/// nothing; the write has already landed.
pub async fn write_verb_trailer(
    engine: &Engine,
    identity: Option<&str>,
    scope: &crate::scope::Scope,
) -> Option<String> {
    write_verb_trailer_with(engine, identity, scope, &[]).await
}

/// [`write_verb_trailer`] for a write a connected server answered: `remote`
/// is the unshared work its answer named, by this machine's name for each
/// domain, counted into the share ask beside this machine's own (0.39.0).
pub async fn write_verb_trailer_with(
    engine: &Engine,
    identity: Option<&str>,
    scope: &crate::scope::Scope,
    remote: &[(String, u64)],
) -> Option<String> {
    let state_dir = engine.journal_state_dir().ok()?;
    let key = identity_key(identity);
    let now = time::now();
    let state = maintenance::load_under(&state_dir);

    let share_open = mcp_nudge_due(&state, NudgeKind::Share, key, now);
    let evolve_open = mcp_nudge_due(&state, NudgeKind::Evolve, key, now);
    let reflect_open =
        !state.reflect_open.is_empty() && mcp_nudge_due(&state, NudgeKind::Reflect, key, now);
    if !share_open && !evolve_open && !reflect_open {
        return None;
    }
    // One snapshot for whichever arms are still open, rather than one per arm:
    // `Engine::config` clones the whole configuration.
    let config = engine.config();
    let locked = engine.read_only_domain_names().await;

    if share_open {
        // Resolved only once the ask is open, so a receipt with nothing due
        // still reads nothing else. A scope that cannot be resolved skips the
        // ask rather than widening it: a private team domain the caller may not
        // see is never named or counted here.
        let shared = match engine.hidden_for(scope).await {
            Ok(hidden) => {
                let mut work =
                    unshared_team_work(engine, &config, identity, &hidden, &locked, None).await;
                for (domain, n) in remote.iter().filter(|(_, n)| *n > 0) {
                    if !work.iter().any(|(d, _)| d == domain) {
                        work.push((domain.clone(), *n));
                    }
                }
                Some((
                    work.iter().map(|(_, n)| n).sum::<u64>(),
                    work.into_iter().map(|(d, _)| d).collect::<Vec<_>>(),
                ))
            }
            Err(e) => {
                tracing::debug!("share ask skipped, the caller's scope is unreadable: {e}");
                None
            }
        };
        if let Some((count, domains)) = shared
            && count > 0
            && !domains.is_empty()
        {
            record(&state_dir, NudgeKind::Share, key, now);
            return Some(share_nudge_line(count, &domains));
        }
    }

    if evolve_open && evolve_due(&config, &state, now, &locked) {
        record(&state_dir, NudgeKind::Evolve, key, now);
        return Some(MCP_EVOLVE_NUDGE.to_string());
    }

    if reflect_open {
        // The write's own scope: the count is what this caller may curate.
        // The open tier (an anonymous caller with auth.mcp off) sees what an
        // anonymous caller sees, so it never reaches into a private domain.
        // Only the domains the daemon's record names are counted live, so a
        // write while nothing is open costs no queue detection at all.
        let open_tier = matches!(scope, crate::scope::Scope::Anonymous) && !engine.auth_mcp();
        let caller = crate::scope::ReflectionCaller::agent(
            scope.clone(),
            identity.unwrap_or("agent"),
            open_tier,
        );
        let recorded: Vec<String> = state.reflect_open.keys().cloned().collect();
        match engine.reflect_open_counts(&recorded, &caller).await {
            Ok(counts) if !counts.is_empty() => {
                record(&state_dir, NudgeKind::Reflect, key, now);
                return Some(MCP_REFLECT_NUDGE.to_string());
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!("reflect ask skipped, the open items could not be counted: {e}");
            }
        }
    }

    None
}

/// Stamp an emitted nudge against the state directory this daemon reads, which
/// is the machine's own in production and a test's temporary one under test.
fn record(state_dir: &std::path::Path, kind: NudgeKind, identity: &str, now: Stamp) {
    if let Err(e) =
        maintenance::record_mcp_nudge_at(&maintenance::path_under(state_dir), kind, identity, now)
    {
        // Swallowed at debug like every other writer of this file: the write
        // that earned the receipt has already landed, and a throttle record
        // that could not be stamped costs one repeated ask.
        tracing::debug!("maintenance state not stamped with the mcp nudge: {e}");
    }
}

/// What every team domain holds that the team has not seen, as
/// `(domain, changes)` in registration order, domains with none left out.
///
/// Two dimensions, one per mode, because "not yet shared" means two different
/// things:
///
/// - a domain that takes changes directly owes its origin whatever its working
///   tree holds that the base snapshot does not, which is what `origin status`
///   counts offline and what the Stop hook asks about;
/// - a domain that reviews changes first owes nothing from its folder - every
///   legitimate change is in somebody's draft overlay - so what is unshared is
///   the ACTING identity's own draft delta, and nobody else's.
///
/// A domain with no origin is skipped before anything is read: there is
/// nowhere for its work to be shared to, and skipping it is also what keeps an
/// install with no team domains from paying for this at all. A domain whose
/// origin is mid-operation is skipped too, without waiting for it: an ask is
/// worth no part of the latency of a write that has already landed.
///
/// A read-only domain in `locked` is skipped the same way: nothing local can
/// change there, so there is nothing to share.
///
/// A domain in `hidden` ([`Engine::hidden_for`] of the caller) is skipped the
/// same way and before any walk: a private team domain the caller may not see
/// is neither named in the ask nor counted in it. A folder walk counts
/// everybody's work, so without this any account that writes anywhere would
/// learn that the domain exists and how much it owes.
///
/// `only` narrows the walk to one domain (a write receipt a connected machine
/// gets names the one domain it wrote).
async fn unshared_team_work(
    engine: &Engine,
    config: &GlobalConfig,
    identity: Option<&str>,
    hidden: &HashSet<String>,
    locked: &HashSet<String>,
    only: Option<&str>,
) -> Vec<(String, u64)> {
    let actor = identity.unwrap_or(crate::engine::OWNER_IDENTITY_NAME);
    let mut work = Vec::new();
    for (name, entry) in &config.domains {
        if entry.origin.is_none()
            || hidden.contains(name)
            || locked.contains(name)
            || only.is_some_and(|only| only != name)
        {
            continue;
        }
        let count = if entry.is_overlay() {
            // An index read, per actor, so there is nothing here to memoize:
            // the answer is different for every caller and cheap for all of
            // them.
            engine
                .overlay_counts_by_actor(name)
                .await
                .unwrap_or_default()
                .iter()
                .find(|(who, _)| who == actor)
                .map(|(_, held)| *held)
                .unwrap_or(0)
        } else {
            match entry.file_path() {
                Some(root) => walked_unshared(engine, name, &root).await,
                None => 0,
            }
        };
        if count == 0 {
            continue;
        }
        work.push((name.clone(), count));
    }
    work
}

/// Every team domain holding work `identity` has not shared yet, as
/// `(domain, changes)` in registration order, screened for `scope` as the
/// share ask on a write receipt is ([`write_verb_trailer`]): a domain the
/// caller may not see, a read-only one and one without an origin are left
/// out. `only` narrows it to one domain. Empty when the scope cannot be
/// resolved. What a connected machine's Stop hook and a forwarded write's
/// receipt learn of a server's unshared work (0.39.0).
pub async fn unshared_for(
    engine: &Engine,
    identity: Option<&str>,
    scope: &crate::scope::Scope,
    only: Option<&str>,
) -> Vec<(String, u64)> {
    let Ok(hidden) = engine.hidden_for(scope).await else {
        return Vec::new();
    };
    let config = engine.config();
    let locked = engine.read_only_domain_names().await;
    unshared_team_work(engine, &config, identity, &hidden, &locked, only).await
}

/// One direct-mode team domain's unshared count, from the memo when it holds a
/// fresh answer and from the walk otherwise.
///
/// The key is resolved fresh on every call, against THIS domain name's own
/// origin state directory (`Engine::origin_state_dir`), not just the folder -
/// see [`SHARE_MEMO`]'s doc for why the folder alone would answer a second
/// domain name at the same folder with the first's count.
///
/// Only an answer is memoized. A walk that could not run - an origin operation
/// in flight, an unreadable tree, a state directory that could not be
/// resolved - leaves the memo as it was, so a contended moment is retried on
/// the next receipt rather than cached as "owes nothing" for a minute.
async fn walked_unshared(engine: &Engine, name: &str, root: &Path) -> u64 {
    let Ok(state_dir) = engine.origin_state_dir(name) else {
        return engine.unshared_change_count(name).await.unwrap_or(0);
    };
    let key = memo_key(root, &state_dir);
    if let Some((at, count)) = memo().get(&key)
        && at.elapsed() < SHARE_MEMO_TTL
    {
        return *count;
    }
    count_walk(&key);
    match engine.unshared_change_count(name).await {
        Some(count) => {
            memo().insert(key, (Instant::now(), count));
            count
        }
        None => 0,
    }
}

/// Whether the maintenance sweep is due, on the two arms the Stop hook reads:
/// a week since the last recorded sweep, or any domain a human has written to
/// since one ran. A read-only domain counts for neither arm (`read_only`).
///
/// The pending arm is narrowed to domains this install still registers, for
/// the reason the hook narrows it: a domain that went pending and was then
/// unregistered can never be swept out of the list again, and a ghost must not
/// arm an ask nobody can settle.
///
/// The weekly arm needs a clock to measure against, and on an install that has
/// never run a Stop hook there is none - `first_seen` is the hook's own stamp.
/// Such an install is asked by the pending arm alone, which is the arm with
/// evidence behind it.
fn evolve_due(
    config: &GlobalConfig,
    state: &MaintenanceState,
    now: Stamp,
    read_only: &HashSet<String>,
) -> bool {
    // Only a domain somebody could sweep counts: a read-only one takes no
    // fix, so its pending mark arms nothing, and a machine whose every
    // domain is read-only is never asked.
    if !config.domains.keys().any(|d| !read_only.contains(d)) {
        return false;
    }
    let pending = state
        .pending_domains
        .iter()
        .any(|domain| config.domains.contains_key(domain) && !read_only.contains(domain));
    let interval = time::days(EVOLVE_RUN_INTERVAL_DAYS);
    let weekly = match state.last_run_at {
        Some(ran) => now.since(ran) >= interval,
        None => state
            .first_seen
            .is_some_and(|seen| now.since(seen) >= interval),
    };
    weekly || pending
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maintenance::{self, NudgeKind, mcp_nudge_due};

    /// A session with no account of its own - stdio, or an instance that asks
    /// nobody to authenticate - is still one cadence: it keys on the instance,
    /// and a named account's quiet hours are not spent by it.
    #[test]
    fn an_anonymous_nudge_uses_the_instance_key() {
        let now = time::parse_lenient_stamp("2026-09-16T09:00:00Z").unwrap();
        assert_eq!(identity_key(None), INSTANCE_KEY);
        assert_eq!(identity_key(Some("ada")), "ada");

        let dir = tempfile::tempdir().unwrap();
        let path = maintenance::path_under(dir.path());
        maintenance::record_mcp_nudge_at(&path, NudgeKind::Evolve, identity_key(None), now)
            .unwrap();

        let state = maintenance::load_under(dir.path());
        assert!(
            !mcp_nudge_due(&state, NudgeKind::Evolve, identity_key(None), now),
            "the instance's own cadence is throttled"
        );
        assert!(
            mcp_nudge_due(&state, NudgeKind::Evolve, "ada", now),
            "and an account keeps its own"
        );
    }

    /// **The share arm's tree walk never runs on a runtime thread, and never
    /// waits for the origin lock.**
    ///
    /// Both halves are structural rather than observable: a walk that hashes
    /// every file in a domain root would occupy a tokio worker for as long as
    /// it takes, and the deterministic way to show contention is to hold the
    /// lock from a fixture, which pins the implementation rather than the
    /// behaviour. So the shape itself is pinned, on this repo's own precedent
    /// for a source-scanning guard, and the caller's `.await` is pinned by the
    /// compiler.
    #[test]
    fn the_share_walk_is_handed_to_a_blocking_thread() {
        let source = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join("engine")
                .join("evolve.rs"),
        )
        .expect("the engine's own source");
        let body = source
            .split_once("pub(crate) async fn unshared_change_count")
            .expect("the receipt path's counter")
            .1
            .split_once("\n    }\n")
            .expect("its body ends at the method's closing brace")
            .0;
        assert!(
            body.contains("spawn_blocking"),
            "the walk is handed to a blocking thread, never run on the runtime's: {body}"
        );
        assert!(
            body.contains("try_lock_owned"),
            "and the origin lock is taken without waiting, in a guard the \
             blocking task can own: {body}"
        );
    }

    /// Write a base snapshot straight into an origins directory, bypassing a
    /// real pull: `files` is what the snapshot says is already known, so any
    /// file under `root` on disk that is not named here is unshared.
    fn write_base_snapshot(origins_dir: &std::path::Path, domain: &str, files: &[(&str, &[u8])]) {
        let mut state = crystalline_remote::state::OriginState::new("acme/shared", "main");
        state.base_commit = "deadbeef".to_string();
        for (rel, bytes) in files {
            state.files.insert(
                rel.to_string(),
                crystalline_remote::state::BaseStamp {
                    sha256: crate::engine::sha256_hex(bytes),
                    size: bytes.len() as u64,
                },
            );
        }
        state.save(&origins_dir.join(domain)).unwrap();
    }

    /// One engine, registering one domain at `root` with an origin (no
    /// provider needed - a snapshot read never reaches the network), its
    /// origin state under `origins_dir`.
    async fn engine_over(
        config_path: &std::path::Path,
        origins_dir: &std::path::Path,
        domain: &str,
        root: &std::path::Path,
    ) -> Engine {
        let mut cfg = GlobalConfig::default();
        let mut entry = crystalline_core::config::DomainEntry::file(root.to_path_buf());
        entry.origin = Some(crystalline_core::config::OriginConfig {
            repo: "acme/shared".to_string(),
            path: None,
            branch: Some("main".to_string()),
            poll_secs: None,
        });
        cfg.domains.insert(domain.to_string(), entry);
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        Engine::new(
            std::sync::Arc::new(crystalline_index::StoreLock::new(store)),
            cfg,
            None,
            Some(config_path.to_path_buf()),
        )
        .with_origins_dir(origins_dir.to_path_buf())
        .with_state_dir(origins_dir.parent().unwrap().join("state"))
    }

    /// **The memo is keyed by (folder, state dir), not by folder alone.**
    ///
    /// Two domain names registering the SAME folder, each under its own
    /// origins directory (so its own snapshot), is exactly the shape
    /// [`memo_key`]'s doc names: before the fix the second name's first
    /// question was answered with the first name's already-memoized count,
    /// for up to [`SHARE_MEMO_TTL`], because the memo held only the folder.
    #[tokio::test]
    async fn two_domains_at_one_folder_each_answer_their_own_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("shared");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("manifest.md"), b"shared content").unwrap();
        std::fs::write(root.join("added.md"), b"only on disk").unwrap();

        // Domain A's snapshot has never seen `added.md`: one unshared file.
        let origins_a = tmp.path().join("origins-a");
        write_base_snapshot(&origins_a, "brand-a", &[("manifest.md", b"shared content")]);
        let engine_a = engine_over(&tmp.path().join("a.yaml"), &origins_a, "brand-a", &root).await;

        // Domain B's snapshot already has it: nothing unshared.
        let origins_b = tmp.path().join("origins-b");
        write_base_snapshot(
            &origins_b,
            "brand-b",
            &[
                ("manifest.md", b"shared content"),
                ("added.md", b"only on disk"),
            ],
        );
        let engine_b = engine_over(&tmp.path().join("b.yaml"), &origins_b, "brand-b", &root).await;

        assert_eq!(
            walked_unshared(&engine_a, "brand-a", &root).await,
            1,
            "A's snapshot has not seen the extra file"
        );
        assert_eq!(
            walked_unshared(&engine_b, "brand-b", &root).await,
            0,
            "B's snapshot already has it, at the very same folder"
        );

        // Asked again, in the opposite order and still inside the memo
        // window: each domain's own answer holds, neither crossed into the
        // other's memo entry.
        assert_eq!(walked_unshared(&engine_b, "brand-b", &root).await, 0);
        assert_eq!(walked_unshared(&engine_a, "brand-a", &root).await, 1);
    }

    /// The line agrees with itself in number, names one domain and counts
    /// several, and carries the hook's sentence unchanged.
    #[test]
    fn the_share_line_reads_like_the_hooks() {
        let one = share_nudge_line(1, &["kb".to_string()]);
        assert_eq!(
            one,
            format!(
                "[crystalline] 1 change in the team domain kb is not yet shared. \
                 {MCP_SHARE_NUDGE_REASON}"
            )
        );
        let many = share_nudge_line(4, &["kb".to_string(), "ops".to_string()]);
        assert_eq!(
            many,
            format!(
                "[crystalline] 4 changes across 2 team domains are not yet shared. \
                 {MCP_SHARE_NUDGE_REASON}"
            )
        );
    }

    /// A pending mark on a read-only domain arms nothing, and the weekly arm
    /// stays quiet when every registered domain is read-only.
    #[test]
    fn a_read_only_domain_never_arms_the_maintenance_ask() {
        let now = time::parse_lenient_stamp("2026-10-05T09:00:00Z").unwrap();
        let mut config = GlobalConfig::default();
        config.domains.insert(
            "archive".into(),
            crystalline_core::config::DomainEntry::virtual_domain(),
        );
        let state = MaintenanceState {
            pending_domains: vec!["archive".into()],
            last_run_at: Some(now - time::days(30)),
            ..MaintenanceState::default()
        };
        let locked: HashSet<String> = ["archive".to_string()].into();
        assert!(!evolve_due(&config, &state, now, &locked));
        assert!(evolve_due(&config, &state, now, &HashSet::new()));

        // With a writable domain beside it and a fresh weekly clock, the
        // locked domain's pending mark is the only arm left, and it is quiet.
        config.domains.insert(
            "eng".into(),
            crystalline_core::config::DomainEntry::virtual_domain(),
        );
        let fresh = MaintenanceState {
            last_run_at: Some(now - time::days(1)),
            ..state.clone()
        };
        assert!(!evolve_due(&config, &fresh, now, &locked));
        assert!(evolve_due(&config, &fresh, now, &HashSet::new()));
    }
}
