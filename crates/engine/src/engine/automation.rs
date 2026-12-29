//! The reflect and evolve loops, run headless: whether a loop is due on a
//! domain, the lease a runner takes while it works, the run it records and
//! the pull request it shares its changes in.
//!
//! Status is computed from state alone (R1): what the loop would work now,
//! less what a finished run left for a person at the same version (R3), and
//! nothing while a fresh lease is held. A run shares only the files it
//! changed (R4): the lease keeps the domain's unshared files with their
//! checksums at take time.

use super::*;
use crystalline_core::automation::{
    FailureKind, HELD_AFTER_FAILURES_REASON, LEASE_RENEW_SECS, LEASE_STALE_SECS, Loop, ModelUsage,
    RUNS_KEPT, RunOutcome, RunReport, SUMMARY_MAX_BYTES, USAGE_MAX_ENTRIES, backoff_reason,
    backoff_secs, cap_summary, clean_model,
};
use crystalline_core::metrics;
use crystalline_index::{
    AutomationLease, AutomationRun, DueKey, LeaseClaim, LeaseHolder, PathChecksum, WrittenPath,
};

use crate::scope::{ReflectionCaller, ReflectionRight, Scope};

/// The MANIFEST's path in a domain, as the share and the run's writes name it.
const MANIFEST_FILE: &str = "MANIFEST.md";

/// How the key of a due `stale` item starts (`stale:<page>#:`).
const STALE_KEY: &str = "stale:";

/// Why a domain whose loop can run nowhere here is not due.
const NOT_HOSTED_HERE: &str = "not hosted here";

/// The refusal of a take while another run holds a fresh lease.
const ALREADY_RUNNING: &str = "already running";

/// The error a webhook URL without a secret shows: nothing is sent.
pub const WEBHOOK_NO_SECRET: &str = "no webhook secret is set on this instance, so nothing is sent";

/// The longest runner label a lease keeps.
const RUNNER_MAX_BYTES: usize = 128;

/// How many leases one agent of the loops may try to take in
/// [`AGENT_TAKE_WINDOW`]: a run takes one lease per domain it works on, so
/// this is room for a sweep of thirty domains, and a loop of takes is held
/// back.
pub(crate) const AGENT_TAKE_BUDGET: usize = 30;

/// The window [`AGENT_TAKE_BUDGET`] counts in: ten minutes.
pub(crate) const AGENT_TAKE_WINDOW: std::time::Duration = std::time::Duration::from_secs(600);

/// The lease takes each agent of the loops tried in the last
/// [`AGENT_TAKE_WINDOW`], refused ones included, as a sliding window per
/// agent name.
#[derive(Default)]
pub(crate) struct AgentTakes {
    agents: std::sync::Mutex<HashMap<String, std::collections::VecDeque<std::time::Instant>>>,
}

impl AgentTakes {
    /// Count a take by `agent` at `now`, or answer how many seconds until the
    /// next one is allowed (never zero).
    pub(crate) fn admit(
        &self,
        agent: &str,
        now: std::time::Instant,
    ) -> std::result::Result<(), u64> {
        let mut agents = self.agents.lock().unwrap_or_else(|e| e.into_inner());
        agents.retain(|_, window| {
            window
                .back()
                .is_some_and(|last| now.duration_since(*last) < AGENT_TAKE_WINDOW)
        });
        let window = agents.entry(agent.to_string()).or_default();
        while window
            .front()
            .is_some_and(|oldest| now.duration_since(*oldest) >= AGENT_TAKE_WINDOW)
        {
            window.pop_front();
        }
        if window.len() >= AGENT_TAKE_BUDGET {
            let oldest = *window.front().expect("the budget is never zero");
            let left = AGENT_TAKE_WINDOW.saturating_sub(now.duration_since(oldest));
            return Err(left.as_secs().max(1));
        }
        window.push_back(now);
        Ok(())
    }
}

/// The summary an expired run is recorded with.
const EXPIRED_SUMMARY: &str = "The runner stopped renewing its lease.";

/// Where a loop on a domain may run, seen from this instance.
enum Runs {
    /// Here.
    Here,
    /// On another instance, by its name.
    On(String),
    /// Nowhere right now, for this reason (a Reflection that is off, a
    /// read-only domain).
    Nowhere(EngineError),
}

/// What a loop would work on a domain now: every item with its key and
/// version, before the items a run left are taken out.
#[derive(Default)]
struct Work {
    /// Each item, and for reflect the page it is on.
    items: Vec<(DueKey, String)>,
    /// Judgment findings (evolve), never due.
    judgment: u64,
    /// One sentence per connected server the reflect due check asked and
    /// that did not answer ([`asking_mounts`]): its changes made nothing due.
    notes: Vec<String>,
}

tokio::task_local! {
    static ASKS_MOUNTS: ();
}

/// Run `work` with the reflect loop's due check asking the connected
/// servers, within `remote.deadline_ms`, about the connected domains an
/// owner-private domain's pages cite or its pact covers, so a change there
/// makes a run due. Only the machine's own doors run inside it: the control
/// socket (`crystalline reflect run` and `reflect status`) and the daemon's
/// trigger. The hooks, the session start, the JSON API and a call a
/// connected machine forwards never ask a server for it.
pub async fn asking_mounts<F: std::future::Future>(work: F) -> F::Output {
    ASKS_MOUNTS.scope((), work).await
}

/// Whether the current call runs [`asking_mounts`].
fn asks_mounts() -> bool {
    ASKS_MOUNTS.try_with(|_| ()).is_ok()
}

/// [`Work`] less the items the newest run left for a person.
struct Due {
    items: Vec<(DueKey, String)>,
    /// [`Work::notes`].
    notes: Vec<String>,
    left: usize,
    judgment: u64,
    /// The items the newest run left that are still due at the same
    /// version: what an expired record carries on.
    still_left: Vec<DueKey>,
    /// Held after two failed runs: see [`held_after_failures`].
    held: bool,
}

/// Whether the loop is held: the two newest runs in `runs` (newest first)
/// both failed the deterministic way (their recorded
/// [`FailureKind::Deterministic`], never their summary text) and started
/// with the same items, and every item in `items` (due now) is one of them
/// at the same version. A change (a new item, a new version) ends the hold.
/// A transient failure holds nothing, and neither does a failed run recorded
/// without a kind or a row from before the due set was kept, whose due set
/// is empty. A row from before the kind was recorded got its kind from its
/// summary when the index was migrated.
fn held_after_failures(runs: &[AutomationRun], items: &[(DueKey, String)]) -> bool {
    let [newest, before, ..] = runs else {
        return false;
    };
    let failed = RunOutcome::Failed.as_str();
    let deterministic = |run: &AutomationRun| {
        run.outcome == failed
            && run.failure_kind.as_deref() == Some(FailureKind::Deterministic.as_str())
    };
    let within = |a: &[DueKey], b: &[DueKey]| a.iter().all(|x| b.iter().any(|y| same_item(x, y)));
    !items.is_empty()
        && deterministic(newest)
        && deterministic(before)
        && !newest.due_at_start.is_empty()
        && within(&newest.due_at_start, &before.due_at_start)
        && within(&before.due_at_start, &newest.due_at_start)
        && items
            .iter()
            .all(|(item, _)| newest.due_at_start.iter().any(|seen| same_item(seen, item)))
}

/// The reflection caller a loop's rights are decided for.
fn loop_caller(scope: &Scope) -> ReflectionCaller {
    match scope {
        Scope::Unrestricted => ReflectionCaller::owner(),
        Scope::User { account, .. } => ReflectionCaller::person(scope.clone(), account),
        Scope::Anonymous | Scope::OpenTierIdentity { .. } => {
            ReflectionCaller::person(Scope::Anonymous, "anonymous")
        }
        // Decided under its own scope: its loops, on every domain.
        Scope::Agent { name, .. } => ReflectionCaller::person(scope.clone(), name),
    }
}

/// Who a run shares as.
fn share_actor(scope: &Scope) -> ShareActor {
    match scope {
        Scope::Unrestricted => ShareActor::Machine,
        Scope::User { account, .. } => ShareActor::Account(account.clone()),
        // As the machine's own run, under its own name.
        Scope::Agent { name, .. } => ShareActor::Agent(name.clone()),
        Scope::Anonymous | Scope::OpenTierIdentity { .. } => ShareActor::HttpAgent,
    }
}

/// Who a runner works as, as a lease and a run record keep it: the account,
/// or an agent of the loops under its key (`agent:<name>`,
/// [`crate::scope::agent_key`]), which no account name can be. `None` for
/// the machine's own run.
fn scope_account(scope: &Scope) -> Option<String> {
    match scope {
        Scope::User { account, .. } => Some(account.clone()),
        Scope::Agent { name, .. } => Some(crate::scope::agent_key(name)),
        _ => None,
    }
}

/// A recorded holder (a lease's or a run's `account`) as the answers show
/// it: `account` for a person, `agent` with the agent's unique name for an
/// agent of the loops, so an agent never reads as an account.
fn split_holder(value: &mut Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    let agent = obj
        .get("account")
        .and_then(Value::as_str)
        .and_then(crate::scope::agent_of_key)
        .map(str::to_string);
    if let Some(agent) = agent {
        obj.insert("account".to_string(), Value::Null);
        obj.insert("agent".to_string(), json!(agent));
    }
}

/// How many runs in a row failed, newest first, and when the newest of them
/// ended. A run that expired neither counts nor breaks the row; any other
/// outcome ends it.
fn failed_in_a_row(runs: &[AutomationRun]) -> (u32, Option<&str>) {
    let mut failed = 0u32;
    let mut last = None;
    for run in runs {
        if run.outcome == RunOutcome::Failed.as_str() {
            failed += 1;
            last.get_or_insert(run.ended_at.as_str());
        } else if run.outcome != RunOutcome::Expired.as_str() {
            break;
        }
    }
    (failed, last)
}

fn same_item(a: &DueKey, b: &DueKey) -> bool {
    a.kind == b.kind && a.key == b.key && a.version == b.version
}

/// A sha256 over `parts`, each closed by a NUL.
fn version_of<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    crystalline_index::hex_lower(&hasher.finalize())
}

/// Tell the metrics about a run the store accepted, from the take of its
/// lease to its end. A clock that went back in between gives no time.
fn measure_run(lp: Loop, domain: &str, outcome: RunOutcome, run: &AutomationRun) {
    if !metrics::on() {
        return;
    }
    let at = |text: &str| time::parse_rfc3339(text).map(|at| at.stamp());
    let elapsed = at(&run.started_at)
        .zip(at(&run.ended_at))
        .and_then(|(started, ended)| ended.since(started).to_std())
        .unwrap_or_default();
    metrics::loop_run(lp, outcome, domain, elapsed);
    metrics::loop_usage(lp, domain, &run.usage);
}

/// A run as the answers show it: everything but the items it left and the
/// items it started with, which are bookkeeping keyed by page paths and
/// folder names (`left` counts the first).
fn run_json(run: &AutomationRun) -> Value {
    let mut value = json!(run);
    if let Some(obj) = value.as_object_mut() {
        obj.remove("left_items");
        obj.remove("due_at_start");
    }
    split_holder(&mut value);
    value
}

/// What a status answer shows of a lease that is still fresh.
fn running_json(lease: &AutomationLease) -> Value {
    let mut value = json!({
        "runner": lease.holder.runner,
        "account": lease.holder.account,
        "taken_at": lease.taken_at,
        "renewed_at": lease.renewed_at,
    });
    split_holder(&mut value);
    value
}

impl Engine {
    /// Whether `lp` is due on each of `domains`, or on every domain `scope`
    /// may run it on when none are named: `{loop, domains: [{domain, loop,
    /// due, counts, left_for_person, running, runs_on, reason, last_run,
    /// delivery, next_stale_at, next_stale_in_secs}]}`; `delivery`
    /// ([`Delivery`]) is null unless the MANIFEST turns the loop's webhook
    /// trigger on.
    ///
    /// Reflect counts the queue a headless run works (threads waiting for
    /// the agent, feedback, page updates; no update of a page open in a live
    /// editor), with `counts.stale` on its own: pages whose freshness ran
    /// out, which `updates` and `pages_to_update` leave out (a due page's
    /// own source changes fold into its stale item and count there).
    /// `next_stale_at` (RFC 3339) and `next_stale_in_secs` name when the
    /// next page falls due or a due page enters its next period, also with
    /// `counts` false; both are null for evolve, for a loop that runs
    /// elsewhere and when no page keeps itself current. Evolve counts its
    /// findings and only mechanical ones are due.
    /// An item a finished run left for a person is not due again until it
    /// changes, and is counted in `left_for_person` instead. A held lease
    /// reports `running` and nothing is due; a domain whose loop runs on
    /// another instance names it in `runs_on` and is never due here. A named
    /// domain the caller may not run the loop on is refused; the unnamed
    /// scope leaves it out.
    ///
    /// After failed runs the loop backs off on that domain: it is not due,
    /// and `reason` says "backing off after N failed runs", until 5 minutes
    /// after the last failure, doubled for each further failed run in a row
    /// and at most 6 hours. A run that did not fail ends the row.
    ///
    /// An agent of the loops also gets `token_id`, `token_expires_at` and
    /// `token_expires_in_secs` (on this server's clock) of the token it
    /// called with; nobody else does.
    pub async fn automation_status(
        &self,
        lp: Loop,
        domains: &[String],
        scope: &Scope,
    ) -> Result<Value> {
        self.automation_status_forced(lp, domains, scope, false)
            .await
    }

    /// [`Engine::automation_status`], and with `force` a loop that backs off
    /// after failed runs is due anyway when it has work: what a person who
    /// starts a run by hand (`<loop> run --force`) asks. Nothing else is
    /// skipped.
    pub async fn automation_status_forced(
        &self,
        lp: Loop,
        domains: &[String],
        scope: &Scope,
        force: bool,
    ) -> Result<Value> {
        self.automation_status_with(lp, domains, scope, force, true)
            .await
    }

    /// [`Engine::automation_status_forced`], and with `counts` false the due
    /// work (a sweep of each domain) is skipped altogether: each entry still
    /// says whether a run is going, the last run, where the loop runs, the
    /// backoff and the delivery, with `due`, `counts` and `left_for_person`
    /// null. What a frequent poll asks.
    ///
    /// Every store read goes through the read connections ([`Engine::reader`]),
    /// never the writer lock, and the caller's visibility is folded once for
    /// the whole call.
    pub async fn automation_status_with(
        &self,
        lp: Loop,
        domains: &[String],
        scope: &Scope,
        force: bool,
        counts: bool,
    ) -> Result<Value> {
        // An agent that asks for work is a runner that lives, also when the
        // answer fails or takes long. One without this loop is not its runner.
        if let Scope::Agent { loops, .. } = scope
            && match lp {
                Loop::Reflect => loops.reflect(),
                Loop::Evolve => loops.evolve(),
            }
        {
            metrics::runner_asked(lp);
        }
        let started = tokio::time::Instant::now();
        let answer = super::visibility_memo::within(async {
            let named: Vec<String> = if domains.is_empty() {
                self.loop_domains(lp, scope).await?
            } else {
                let mut once: Vec<String> = Vec::new();
                for name in domains {
                    self.require_loop_right(lp, name, scope).await?;
                    if !once.contains(name) {
                        once.push(name.clone());
                    }
                }
                once
            };
            let mut out = Vec::with_capacity(named.len());
            for domain in &named {
                let mut entry = self.loop_status(lp, domain, scope, counts, force).await?;
                if !counts && let Some(obj) = entry.as_object_mut() {
                    for key in ["due", "counts", "left_for_person"] {
                        obj.insert(key.to_string(), Value::Null);
                    }
                }
                out.push(entry);
            }
            Ok::<_, EngineError>(out)
        })
        .await;
        let named = answer.as_ref().map_or(0, Vec::len);
        crate::log_elapsed!(started, "loop" = ?lp, domains = named, counts, ok = answer.is_ok(), "automation_status answered");
        let mut out = json!({ "loop": lp, "domains": answer? });
        // An agent hears when the token it called with ends, counted on this
        // server's clock, so its runner warns before the runs are refused.
        // Only the agent's own token, and nothing for an account.
        if let Scope::Agent {
            token_id,
            token_expires_at,
            ..
        } = scope
        {
            let left = crate::auth_store::agent_token_secs_left(
                token_expires_at,
                self.automation_clock().stamp(),
            );
            out["token_id"] = json!(token_id);
            out["token_expires_at"] = json!(token_expires_at);
            out["token_expires_in_secs"] = json!(left);
        }
        Ok(out)
    }

    /// What a runner that starts its own agent sets up a run of `lp` on
    /// `domain` with: the filled-in prompt for at most `max_items` items, the
    /// tools the agent may not call, this version and the checksum of the
    /// two ([`crystalline_core::automation::RunnerSetup`]). The rights are
    /// those of [`Engine::automation_status`] for a named domain: the caller
    /// may run `lp` there, and a domain it may not see is unknown.
    ///
    /// The prompt's start calls the `skills` tool unless `skills_loaded`
    /// says the skills are loaded already, or, when it says nothing, this
    /// instance hides the `skills` tool (`skills.serve: false`, read from
    /// the setting frozen at start like the MCP surface it describes).
    ///
    /// An agent of the loops that does not run evolve changes no engram in
    /// its reflect run, so its prompt does not tell it to.
    pub async fn automation_prompt(
        &self,
        lp: Loop,
        domain: &str,
        max_items: u32,
        skills_loaded: Option<bool>,
        scope: &Scope,
    ) -> Result<Value> {
        self.require_loop_right(lp, domain, scope).await?;
        let loaded =
            crystalline_core::automation::skills_loaded(self.skills_serve(), skills_loaded);
        let changes_engrams = match scope {
            Scope::Agent { loops, .. } => loops.evolve(),
            _ => true,
        };
        let setup = crystalline_core::automation::runner_setup_for(
            lp,
            domain,
            max_items,
            loaded,
            changes_engrams,
        );
        Ok(serde_json::to_value(setup).expect("a runner setup is plain JSON"))
    }

    /// What a person may see of the loops on `domain`: `{reflect?, evolve?}`
    /// (just `only` when it names one), each the entry
    /// [`Engine::automation_status`] gives, cut to the caller's share. The
    /// right to see any of it is the right to read the domain: a domain the
    /// caller may not see is refused as an unknown one.
    ///
    /// - Everyone who reads: `last_run` without its `account`, `summary`,
    ///   `pr_url` and `usage`, and `running` without its `account`.
    /// - A caller who may run the loop (curate the Reflection, write the
    ///   knowledge) also gets `summary`, `pr_url`, `account` and `usage`
    ///   (`[]` for a run that reported none), and, when
    ///   `counts` is true, `counts` and `left_for_person`. Both are `null`
    ///   for everyone else and with `counts` false, which skips the due
    ///   work (a sweep of the domain) altogether.
    /// - Only a domain manager or an instance admin gets `delivery`, which
    ///   can name the receiver's host and how this instance is set up.
    pub async fn automation_overview(
        &self,
        domain: &str,
        scope: &Scope,
        only: Option<Loop>,
        counts: bool,
    ) -> Result<Value> {
        let started = tokio::time::Instant::now();
        let answer = super::visibility_memo::within(async {
            self.require_domain(domain, scope).await?;
            let manager = !matches!(scope, Scope::Anonymous)
                && self.domain_right(scope, domain).await? >= crate::scope::DomainRight::Manage;
            let mut out = serde_json::Map::new();
            for lp in [Loop::Reflect, Loop::Evolve] {
                if only.is_some_and(|only| only != lp) {
                    continue;
                }
                let may_run = match self.require_loop_right(lp, domain, scope).await {
                    Ok(()) => true,
                    Err(EngineError::Forbidden(_) | EngineError::DomainReadOnly(_)) => false,
                    Err(e) => return Err(e),
                };
                let counted = may_run && counts;
                let mut entry = self.loop_status(lp, domain, scope, counted, false).await?;
                if let Some(obj) = entry.as_object_mut() {
                    // `null` says "not for you", so a run that used nothing
                    // says so with an empty list to a caller who may know.
                    if may_run
                        && let Some(run) = obj.get_mut("last_run").and_then(Value::as_object_mut)
                    {
                        run.entry("usage").or_insert_with(|| json!([]));
                    }
                    if !may_run {
                        for key in ["last_run", "running"] {
                            if let Some(inner) = obj.get_mut(key).and_then(Value::as_object_mut) {
                                for secret in ["account", "agent", "summary", "pr_url", "usage"] {
                                    inner.remove(secret);
                                }
                            }
                        }
                    }
                    if !counted {
                        obj.insert("left_for_person".to_string(), Value::Null);
                        obj.insert("counts".to_string(), Value::Null);
                    }
                    if !manager {
                        obj.insert("delivery".to_string(), Value::Null);
                    }
                }
                out.insert(lp.as_str().to_string(), entry);
            }
            Ok::<_, EngineError>(Value::Object(out))
        })
        .await;
        crate::log_elapsed!(started, ?domain, "loop" = ?only, counts, ok = answer.is_ok(), "automation_overview answered");
        answer
    }

    /// Take the lease of `lp` on `domain` for `runner`: `{token,
    /// renew_secs}`. Refused with "already running" while another run holds
    /// a fresh lease, and with "runs on" and its name where another instance
    /// runs the loop. A stale lease is taken over, and the run that held it
    /// is recorded as expired, once: the store names the lease the claim
    /// replaced in the claim itself.
    ///
    /// An evolve take on a team domain whose MANIFEST names no
    /// `evolve_home` claims the home for this instance when it has a
    /// `service.public_url` (see `claim_evolve_home`): the answer then
    /// carries `evolve_home` and a `note`, and without an address only the
    /// `note` that every clone may still run evolve.
    /// Why a run by this account could not share at the end, when that can be
    /// told now: the instance shares on personal identities, the domain has a
    /// team origin, and the account has no token on file. Plain words: a runner's
    /// token need not be an admin's. A store that cannot be read says nothing
    /// here, and the share itself answers it.
    fn run_cannot_share(&self, domain: &str, scope: &Scope) -> Option<&'static str> {
        // An agent of the loops shares as the machine's run does, and only
        // `personal` set by name refuses it: it has no identity of its own.
        if let Scope::Agent { .. } = scope {
            let effective = self.share_identity_effective();
            return (self.config.read().unwrap().github_enabled()
                && self.domain_has_origin(domain).unwrap_or(false)
                && effective.mode == ShareIdentityMode::Personal
                && !effective.is_default())
            .then_some(super::AGENT_SHARES_NO_PERSONAL);
        }
        let Scope::User { account, .. } = scope else {
            return None;
        };
        if !self.config.read().unwrap().github_enabled()
            || !self.domain_has_origin(domain).unwrap_or(false)
            || self.share_identity_loaded().mode != ShareIdentityMode::Personal
        {
            return None;
        }
        let identity = personal_identity(account).ok()?;
        let host = self.github_token_host();
        let (_, token) = self
            .github_credential_for(&identity, host.as_deref())
            .ok()?;
        token.is_none().then_some(
            "This account has no GitHub identity, so this run could not share its changes. Ask an admin to link GitHub for this account.",
        )
    }

    /// How an agent of the loops is named where a person reads it: as a
    /// commit's author through the GitHub App, and in its run's pull request.
    /// `<display> (agent:<name>)`, or the key `agent:<name>` alone when its
    /// display name is its name or cannot be read. The key is what keeps the
    /// name unique: no account may be named with it.
    pub(super) async fn agent_author_name(&self, name: &str) -> String {
        let key = crate::scope::agent_key(name);
        let display = match self.domain_access.get() {
            Some(access) => match access.agent_display(name).await {
                Ok(display) => display,
                Err(e) => {
                    tracing::warn!("the display name of agent {name} could not be read: {e}");
                    None
                }
            },
            None => None,
        };
        match display {
            Some(display) if display != name => format!("{display} ({key})"),
            _ => key,
        }
    }

    pub async fn automation_lease_take(
        &self,
        lp: Loop,
        domain: &str,
        runner: &str,
        scope: &Scope,
    ) -> Result<Value> {
        self.automation_lease_take_forced(lp, domain, runner, scope, false)
            .await
    }

    /// [`Engine::automation_lease_take`], and for an agent of the loops
    /// ([`Scope::Agent`]) the three guards of an agent's take: at most 30
    /// tries in ten minutes (`AGENT_TAKE_BUDGET`, `AGENT_TAKE_WINDOW`), a loop the agent
    /// runs only, and only while something is due for the loop on the domain.
    /// `force` lifts the wait after failed runs and nothing else, as
    /// `automation_status` with `force` does. Any other caller takes as
    /// before, and `force` changes nothing for it.
    pub async fn automation_lease_take_forced(
        &self,
        lp: Loop,
        domain: &str,
        runner: &str,
        scope: &Scope,
        force: bool,
    ) -> Result<Value> {
        let runner = runner.trim();
        if runner.is_empty() || runner.len() > RUNNER_MAX_BYTES {
            return Err(EngineError::Invalid(format!(
                "runner must be a label of 1 to {RUNNER_MAX_BYTES} bytes"
            )));
        }
        if let Scope::Agent { name, .. } = scope
            && let Err(wait) = self.agent_takes.admit(name, std::time::Instant::now())
        {
            return Err(EngineError::Refused(format!(
                "This agent tried to take {AGENT_TAKE_BUDGET} leases in the last {} minutes, which is as many as a run needs. Try again in {wait} seconds.",
                AGENT_TAKE_WINDOW.as_secs() / 60
            )));
        }
        self.require_loop_right(lp, domain, scope).await?;
        match self.loop_runs(lp, domain, scope).await {
            Runs::Here => {}
            Runs::On(name) => return Err(EngineError::Refused(format!("runs on {name}"))),
            Runs::Nowhere(e) => return Err(e),
        }
        let id = self.loop_domain_id(domain).await?;
        let due = self.loop_due(lp, domain, id, scope).await?;
        if matches!(scope, Scope::Agent { .. }) {
            self.agent_take_refusal(lp, domain, id, &due, force).await?;
        }
        let still_left = due.still_left.clone();
        let mut unshared_at_start = self.unshared_at_take(lp, domain, id, scope).await?;
        // A claim of the evolve home an earlier run wrote and never shared
        // (it failed, was stopped or ran with --no-share) rides with this
        // run: a MANIFEST unshared at the take would be held back as a
        // person's work, and no later run would carry it.
        // A claim the team declined is withdrawn first, so this run neither
        // carries it nor acts as the home.
        let withdrawn = match lp {
            Loop::Evolve => self.withdraw_declined_evolve_claim(domain).await,
            Loop::Reflect => None,
        };
        let pending_claim = match lp {
            Loop::Evolve if withdrawn.is_none() => self.pending_evolve_claim(domain),
            _ => None,
        };
        if pending_claim.is_some() {
            unshared_at_start.retain(|file| file.path != MANIFEST_FILE);
        }
        let (now, stale_before) = self.automation_window();
        let holder = LeaseHolder {
            instance_id: self.instance_id.clone(),
            account: scope_account(scope),
            runner: runner.to_string(),
            unshared_at_start,
            due_at_start: due.items.into_iter().map(|(key, _)| key).collect(),
        };
        let (mut taken, expired) = self
            .take_lease(lp, id, &holder, &still_left, &now, &stale_before)
            .await?;
        if let Some(run) = &expired {
            measure_run(lp, domain, RunOutcome::Expired, run);
        }
        // An agent account shares on its own GitHub identity. Without one the
        // whole run would end in a refusal, so the runner hears it now. An
        // agent of the loops hears it where `personal` is set by name.
        if let Some(sentence) = self.run_cannot_share(domain, scope)
            && let Value::Object(answer) = &mut taken
        {
            answer.insert("share_refused".to_string(), json!(sentence));
        }
        // After the lease is held, so of two takes racing only the one that
        // won writes the home.
        if withdrawn.is_some() {
            taken["note"] = json!(format!(
                "The team declined this instance's evolve_home claim for '{domain}', so it is withdrawn here and this instance is not the home: every clone of it may run evolve. To claim it again, unset evolve_home here (configure) and run evolve."
            ));
        } else if let Some(own) = pending_claim {
            self.note_claim_written(domain, scope).await;
            taken["note"] = json!(format!(
                "The claim of the evolve home of '{domain}' for this instance (evolve_home: {own}) is not in the team's copy yet, so this run's pull request carries it too."
            ));
        } else if lp == Loop::Evolve {
            let (home, note) = self.claim_evolve_home(domain, scope).await;
            if let Some(home) = home {
                taken["evolve_home"] = json!(home);
            }
            if let Some(note) = note {
                taken["note"] = json!(note);
            }
        }
        Ok(taken)
    }

    /// The unshared changes a run of `lp` finds when it takes its lease and
    /// must take for a person's: a path among them stays out of its pull
    /// request, also when the run changes it.
    ///
    /// What the same runner's runs wrote is not a person's, so it is not
    /// among them:
    ///
    /// - on a domain that reviews changes, an agent's own draft: nobody else
    ///   writes there, and it stays until its pull request is merged;
    /// - a file that is still, byte for byte, what the runner's run of the
    ///   other loop wrote, while that run goes on (its lease is live). A file
    ///   a person changed after that write, one the lease noted without a
    ///   checksum and everything a stopped run left are a person's;
    /// - a file that is still as an open pull request of an earlier run
    ///   carries it.
    ///
    /// A lease with no account cannot tell its writes from a person's, so
    /// there everything unshared counts.
    async fn unshared_at_take(
        &self,
        lp: Loop,
        domain: &str,
        id: DomainId,
        scope: &Scope,
    ) -> Result<Vec<PathChecksum>> {
        if matches!(scope, Scope::Agent { .. }) && self.reviews_changes(domain) {
            return Ok(Vec::new());
        }
        let mut unshared = self.unshared_now(domain, scope).await?;
        let account = scope_account(scope);
        if unshared.is_empty() || account.is_none() {
            return Ok(unshared);
        }
        let other = match lp {
            Loop::Reflect => Loop::Evolve,
            Loop::Evolve => Loop::Reflect,
        };
        let (other_lease, runs) = {
            let store = self.store.lock().await;
            let lease = store.automation_lease(id, other.as_str()).await?;
            let mut runs = Vec::new();
            for kind in [lp, other] {
                runs.extend(store.automation_runs(id, kind.as_str(), RUNS_KEPT).await?);
            }
            (lease, runs)
        };
        let (_, stale_before) = self.automation_window();
        if let Some(other) = other_lease.filter(|other| {
            other.holder.account == account && other.renewed_at.as_str() >= stale_before.as_str()
        }) {
            let found = &other.holder.unshared_at_start;
            unshared.retain(|file| {
                !other.written_checksums.contains(file) || found.iter().any(|f| f.path == file.path)
            });
        }
        let run_urls: HashSet<&str> = runs
            .iter()
            .filter(|run| run.account == account)
            .filter_map(|run| run.pr_url.as_deref())
            .collect();
        if run_urls.is_empty() || unshared.is_empty() {
            return Ok(unshared);
        }
        let state = crystalline_remote::state::OriginState::load(&self.origin_state_dir(domain)?)?;
        for proposal in state.iter().flat_map(|state| &state.proposals) {
            if proposal.status == crystalline_remote::state::ProposalStatus::Open
                && run_urls.contains(proposal.url.as_str())
            {
                unshared.retain(|file| {
                    !proposal.files.iter().any(|carried| {
                        carried.path == file.path
                            && carried.sha256.as_deref().unwrap_or_default() == file.checksum
                    })
                });
            }
        }
        Ok(unshared)
    }

    /// Why an agent of the loops may not take the lease of `lp` on `domain`
    /// now, when it may not: nothing is due, or the loop waits after failed
    /// runs or is held after them and `force` does not lift it. A lease
    /// another run holds is left to the take, which refuses it as for
    /// anybody.
    async fn agent_take_refusal(
        &self,
        lp: Loop,
        domain: &str,
        id: DomainId,
        due: &Due,
        force: bool,
    ) -> Result<()> {
        if due.items.is_empty() {
            return Err(EngineError::Refused(format!(
                "Nothing is due for the {lp} loop on '{domain}', so an agent takes no lease there. Ask automation_status which domains are due."
            )));
        }
        if force {
            return Ok(());
        }
        let runs = {
            let store = self.store.lock().await;
            store.automation_runs(id, lp.as_str(), RUNS_KEPT).await?
        };
        if let Some(failed) = self.backing_off(&runs) {
            return Err(EngineError::Refused(format!(
                "The {lp} loop on '{domain}' is {}, so an agent takes no lease there yet. A person who starts the run by hand passes force to start it anyway.",
                backoff_reason(failed)
            )));
        }
        if due.held {
            return Err(EngineError::Refused(format!(
                "The {lp} loop on '{domain}' is held: {HELD_AFTER_FAILURES_REASON}. An agent takes no lease there until something changes. A person who starts the run by hand passes force to start it anyway."
            )));
        }
        Ok(())
    }

    /// How many runs failed in a row while the loop still waits after them,
    /// or `None` when it does not wait (any more). `runs` is newest first.
    fn backing_off(&self, runs: &[AutomationRun]) -> Option<u32> {
        match failed_in_a_row(runs) {
            (failed, Some(ended)) if failed > 0 => {
                let now = self.automation_clock();
                // A failure "later" than now (the clock went back) starts no
                // wait, so a wait never outlasts its own length.
                time::parse_rfc3339(ended)
                    .filter(|ended| *ended <= now)
                    .filter(|ended| now < *ended + time::seconds(backoff_secs(failed)))
                    .map(|_| failed)
            }
            _ => None,
        }
    }

    /// The store half of [`Engine::automation_lease_take`]: claim the lease
    /// and record a stale lease it replaced as expired, answered beside the
    /// take. The expired record carries `still_left`, what the newest run
    /// left that is still due, so it does not break the chain of left items.
    async fn take_lease(
        &self,
        lp: Loop,
        id: DomainId,
        holder: &LeaseHolder,
        still_left: &[DueKey],
        now: &str,
        stale_before: &str,
    ) -> Result<(Value, Option<AutomationRun>)> {
        let store = self.store.lock().await;
        match store
            .take_automation_lease(id, lp.as_str(), holder, now, stale_before)
            .await?
        {
            LeaseClaim::Held(_) => Err(EngineError::Refused(ALREADY_RUNNING.to_string())),
            LeaseClaim::Acquired { token, replaced } => {
                // A take that lands over a lease means that lease was stale:
                // its runner stopped, and the history says so.
                let mut expired = None;
                if let Some(old) = replaced {
                    let run = AutomationRun {
                        started_at: old.taken_at.clone(),
                        ended_at: old.renewed_at.clone(),
                        runner: old.holder.runner.clone(),
                        account: old.holder.account.clone(),
                        outcome: RunOutcome::Expired.as_str().to_string(),
                        done: 0,
                        left: still_left.len() as u64,
                        judgment_waiting: 0,
                        summary: EXPIRED_SUMMARY.to_string(),
                        pr_url: old.pr_url.clone(),
                        left_items: still_left.to_vec(),
                        due_at_start: old.holder.due_at_start.clone(),
                        failure_kind: None,
                        // Its runner never said what it used.
                        usage: Vec::new(),
                    };
                    store
                        .record_automation_run(id, lp.as_str(), &run, RUNS_KEPT)
                        .await?;
                    expired = Some(run);
                }
                Ok((
                    json!({ "token": token, "renew_secs": LEASE_RENEW_SECS }),
                    expired,
                ))
            }
        }
    }

    /// Renew the lease `token` names: `{renewed: true, renew_secs}`. Refused
    /// when the lease is gone or another run took it.
    pub async fn automation_lease_renew(
        &self,
        lp: Loop,
        domain: &str,
        token: &str,
        scope: &Scope,
    ) -> Result<Value> {
        self.require_loop_right(lp, domain, scope).await?;
        let id = self.loop_domain_id(domain).await?;
        let (now, _) = self.automation_window();
        let renewed = {
            let store = self.store.lock().await;
            store
                .renew_automation_lease(id, lp.as_str(), token, &now)
                .await?
        };
        if !renewed {
            return Err(lease_lost(lp, domain));
        }
        Ok(json!({ "renewed": true, "renew_secs": LEASE_RENEW_SECS }))
    }

    /// Release the lease `token` names: `{released}`, `false` when the lease
    /// is gone or another run holds it.
    pub async fn automation_lease_release(
        &self,
        lp: Loop,
        domain: &str,
        token: &str,
        scope: &Scope,
    ) -> Result<Value> {
        self.require_loop_right(lp, domain, scope).await?;
        let id = self.loop_domain_id(domain).await?;
        let released = {
            let store = self.store.lock().await;
            store
                .release_automation_lease(id, lp.as_str(), token)
                .await?
        };
        Ok(json!({ "released": released.is_some() }))
    }

    /// Record the run that holds `token`, then release its lease: `{run}`.
    ///
    /// The release is the authority: it is a compare-and-delete on the
    /// token, and the run is recorded from the lease it returns, in the same
    /// store lock. A token that no longer holds the lease (it expired and
    /// another run took it, or it was never this lease's) is refused and
    /// records nothing.
    ///
    /// Only a `done` run leaves new items for a person: every item due when
    /// the lease was taken that is still due at the same version (R3). A run
    /// that stopped at its cap, failed or expired leaves no new ones, so what
    /// it did not reach stays due. Every record also carries what the newest
    /// run before it left, so the newest record alone says what is left.
    /// Where the work is counted anyway (a done run, every evolve run, a
    /// capped run), only what is still due at the same version is carried.
    /// A failed run copies it as it is: it may be recorded on a stop signal
    /// with little time left, so it does not count the reflect queue, and
    /// the copy hides nothing the newest row did not hide already. An evolve
    /// run also counts the judgment findings
    /// waiting. The summary keeps its first 2 KiB, and the pull request the
    /// run shared in rides along from the lease. What the run used is kept
    /// as reported, with the model ids cleaned.
    pub async fn automation_run_record(
        &self,
        lp: Loop,
        domain: &str,
        token: &str,
        report: &RunReport,
        scope: &Scope,
    ) -> Result<Value> {
        let started_at = report.started_at.trim();
        if !started_at.is_empty() && time::parse_rfc3339(started_at).is_none() {
            return Err(EngineError::Invalid(format!(
                "started_at '{started_at}' is not an RFC 3339 time"
            )));
        }
        self.require_loop_right(lp, domain, scope).await?;
        let id = self.loop_domain_id(domain).await?;
        // A wrong token is refused before the work is counted; the release
        // below decides for good.
        self.held_lease(lp, domain, id, token).await?;
        // Counted before the lock, so a long evolve sweep holds no store
        // lock; it may be a moment old by the time the run is recorded.
        // What the newest run left: carried on.
        let earlier_left: Vec<DueKey> = self
            .reader()
            .automation_runs(id, lp.as_str(), 1)
            .await?
            .into_iter()
            .next()
            .map(|run| run.left_items)
            .unwrap_or_default();
        let failed = report.outcome == RunOutcome::Failed;
        let needs_work = report.outcome == RunOutcome::Done
            || lp == Loop::Evolve
            || (!earlier_left.is_empty() && !failed);
        let work = if needs_work {
            self.loop_work(lp, domain, scope).await?
        } else {
            Work::default()
        };
        let (now, _) = self.automation_window();
        let store = self.store.lock().await;
        let Some(lease) = store
            .release_automation_lease(id, lp.as_str(), token)
            .await?
        else {
            return Err(lease_lost(lp, domain));
        };
        let still_due = |item: &DueKey| work.items.iter().any(|(now, _)| same_item(item, now));
        let mut left_items: Vec<DueKey> = if report.outcome == RunOutcome::Done {
            lease
                .holder
                .due_at_start
                .iter()
                .filter(|start| still_due(start))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        // Not counted (a failed reflect run): copied as it is.
        for item in earlier_left {
            if (!needs_work || still_due(&item))
                && !left_items.iter().any(|seen| same_item(seen, &item))
            {
                left_items.push(item);
            }
        }
        // The run started when its lease was taken, on the server's clock.
        // The runner's own `started_at` is checked and not kept: a runner
        // whose clock is behind would hide a page the run missed, one whose
        // clock is ahead would flag a page that fell due after the take.
        let run = AutomationRun {
            started_at: lease.taken_at.clone(),
            ended_at: now,
            runner: lease.holder.runner.clone(),
            account: lease.holder.account.clone(),
            outcome: report.outcome.as_str().to_string(),
            done: report.done,
            left: left_items.len() as u64,
            judgment_waiting: work.judgment,
            summary: cap_summary(&report.summary, SUMMARY_MAX_BYTES).to_string(),
            pr_url: lease.pr_url.clone(),
            left_items,
            due_at_start: lease.holder.due_at_start.clone(),
            // Kept for a failed run only; a failed run without one is
            // transient.
            failure_kind: report
                .failure_kind
                .filter(|_| failed)
                .map(|kind| kind.as_str().to_string()),
            // A report read from JSON holds clean ids already; one built in
            // this process may not be either, nor be cut, and the store must
            // never hold another.
            usage: report
                .usage
                .iter()
                .take(USAGE_MAX_ENTRIES)
                .map(|used| ModelUsage {
                    model: clean_model(&used.model),
                    ..used.clone()
                })
                .collect(),
        };
        store
            .record_automation_run(id, lp.as_str(), &run, RUNS_KEPT)
            .await?;
        drop(store);
        measure_run(lp, domain, report.outcome, &run);
        Ok(json!({ "domain": domain, "loop": lp, "run": run_json(&run) }))
    }

    /// Note that `account` wrote `paths` in `domain`, for the run whose
    /// lease that account holds there (R4, ruling B). The MCP tool dispatch
    /// calls this after every write-shaped tool that succeeded; nothing else
    /// does, so a write over REST, Fluid, the files or a sync is never noted
    /// and never shared by a run.
    ///
    /// The token is the rule, as for renew, share and record: a lease that
    /// went stale and that nobody took over still notes, so a runner that
    /// lapsed loses none of its writes. A domain where the account holds no
    /// lease notes nothing.
    ///
    /// Here the loop is not known, so the note lands in every lease the
    /// account holds on the domain, the reflect and the evolve lease alike.
    /// A session that names its loop (the run-loop header, or an agent of
    /// one loop) notes through [`Engine::note_written_in`] instead, so a
    /// reflect run and an evolve run of one account on one domain each
    /// share only their own writes.
    ///
    /// The paths alone, with no checksum of what was written: a later take
    /// then counts such a file as a person's (see `unshared_at_take`).
    pub async fn note_written(&self, domain: &str, account: &str, paths: &[String]) -> Result<()> {
        let written: Vec<WrittenPath> = paths
            .iter()
            .map(|path| WrittenPath {
                path: path.clone(),
                checksum: None,
            })
            .collect();
        self.note_written_in(domain, account, None, &written).await
    }

    /// [`Engine::note_written`] into the lease of `lp` only, or of either
    /// loop when it is `None`, with the checksum of what each write put down
    /// where the caller knows it ([`crate::run_writes::checksum_of`]).
    pub async fn note_written_in(
        &self,
        domain: &str,
        account: &str,
        lp: Option<Loop>,
        paths: &[WrittenPath],
    ) -> Result<()> {
        if paths.is_empty() || account.is_empty() {
            return Ok(());
        }
        let store = self.store.lock().await;
        let Some(id) = store.domain_id(domain).await? else {
            return Ok(());
        };
        store
            .note_automation_written(id, account, lp.map(Loop::as_str), paths)
            .await?;
        Ok(())
    }

    /// Share what the run that holds `token` changed, as a pull request
    /// whatever the domain's `sharing` says (R4): `{outcome: "shared" |
    /// "nothing_to_share" | "no_origin", url?, files, held_back, attributed,
    /// recorded?}`. `recorded` (on `shared`) is `false` when the lease was
    /// taken over during the share, so the run record will not carry the url.
    ///
    /// Only the runner's own MCP writes are shared: the paths the lease's
    /// account wrote over MCP while it held the lease
    /// ([`Engine::note_written`]) that are unshared now. A lease with no
    /// account cannot attribute a write; it shares the files that are new
    /// or changed since the take instead, and says `attributed: false`.
    /// Either way a path a person had unshared work on when the lease was
    /// taken is held back, even when the run changed it too: it is listed
    /// in `held_back` and named in the pull request description, so a
    /// person shares it. The title names the loop, the domain and the date;
    /// the description is the summary, capped like the run record's.
    pub async fn automation_share(
        &self,
        lp: Loop,
        domain: &str,
        token: &str,
        summary: &str,
        scope: &Scope,
    ) -> Result<Value> {
        self.require_loop_right(lp, domain, scope).await?;
        let id = self.loop_domain_id(domain).await?;
        let lease = self.held_lease(lp, domain, id, token).await?;
        let attributed = lease.holder.account.is_some();
        if !self.config.read().unwrap().github_enabled() || !self.domain_has_origin(domain)? {
            return Ok(json!({
                "outcome": "no_origin",
                "files": [],
                "held_back": [],
                "attributed": attributed,
            }));
        }
        let start = &lease.holder.unshared_at_start;
        let candidates: Vec<String> = self
            .unshared_now(domain, scope)
            .await?
            .into_iter()
            .filter(|now| {
                if attributed {
                    lease.written.contains(&now.path)
                } else {
                    !start
                        .iter()
                        .any(|s| s.path == now.path && s.checksum == now.checksum)
                }
            })
            .map(|now| now.path)
            .collect();
        let (mut held_back, files): (Vec<String>, Vec<String>) = candidates
            .into_iter()
            .partition(|path| start.iter().any(|s| &s.path == path));
        held_back.sort();
        if files.is_empty() {
            return Ok(json!({
                "outcome": "nothing_to_share",
                "files": [],
                "held_back": held_back,
                "attributed": attributed,
            }));
        }
        let title = format!(
            "{} run on {domain}, {}",
            lp.title_word(),
            self.automation_clock().day().ymd()
        );
        let mut description = cap_summary(summary, SUMMARY_MAX_BYTES).to_string();
        // A run by an agent of the loops says whose it is, whatever
        // credential the share goes out on.
        if let Scope::Agent { name, .. } = scope {
            description.push_str(&format!(
                "\n\nRun by {}.",
                self.agent_author_name(name).await
            ));
        }
        if !held_back.is_empty() {
            let n = held_back.len();
            description.push_str(&format!(
                "\n\n{n} {} held back because a person had unshared work on {}.",
                if n == 1 { "file was" } else { "files were" },
                if n == 1 { "it" } else { "them" },
            ));
        }
        let receipt = self
            .origin_share_with(
                domain,
                Some(&title),
                Some(&description),
                None,
                Some(&files),
                Some(true),
                share_actor(scope),
            )
            .await?;
        let report = match receipt["outcome"].as_str() {
            Some("proposed") => &receipt,
            Some("updated") => &receipt["proposal"],
            Some("nothing_to_share") => {
                return Ok(json!({
                    "outcome": "nothing_to_share",
                    "files": [],
                    "held_back": held_back,
                    "attributed": attributed,
                }));
            }
            _ => &Value::Null,
        };
        let Some(url) = report["url"].as_str().map(str::to_string) else {
            // Anything else (conflicts waiting, a diverged proposal) is the
            // share's own answer, passed on as it came.
            let mut answer = receipt.clone();
            answer["files"] = json!(files);
            answer["held_back"] = json!(held_back);
            answer["attributed"] = json!(attributed);
            return Ok(answer);
        };
        // A takeover during the share leaves the pull request open with no
        // lease to keep its address: the answer still names it, and says it
        // was not recorded.
        let recorded = {
            let store = self.store.lock().await;
            store
                .set_automation_pr_url(id, lp.as_str(), token, &url)
                .await?
        };
        if !recorded {
            tracing::warn!(
                "the {lp} run on '{domain}' shared {url}, but its lease was taken over meanwhile"
            );
        }
        // What the pull request carries, as the share reports it.
        let carried: Vec<&Value> = ["added", "updated", "deleted"]
            .iter()
            .filter_map(|k| report[*k].as_array())
            .flatten()
            .collect();
        let mut answer = json!({
            "outcome": "shared",
            "url": url,
            "files": carried,
            "held_back": held_back,
            "attributed": attributed,
            "recorded": recorded,
        });
        // The team marker the share added, with its reason, so a run's
        // report says why the MANIFEST is among its files.
        if let Some(marker) = receipt.get("team_marker") {
            answer["team_marker"] = marker.clone();
        }
        Ok(answer)
    }

    /// The newest `limit` runs of `lp` on `domain`, newest first:
    /// `{domain, loop, runs}`. The items a run left are its own
    /// bookkeeping and stay out; `left` counts them.
    pub async fn automation_runs(
        &self,
        lp: Loop,
        domain: &str,
        limit: usize,
        scope: &Scope,
    ) -> Result<Value> {
        self.require_loop_right(lp, domain, scope).await?;
        let id = self.loop_domain_id(domain).await?;
        let runs = {
            let store = self.store.lock().await;
            store
                .automation_runs(id, lp.as_str(), limit.clamp(1, RUNS_KEPT))
                .await?
        };
        let runs: Vec<Value> = runs.iter().map(run_json).collect();
        Ok(json!({ "domain": domain, "loop": lp, "runs": runs }))
    }

    /// Read `at` as now in the automation verbs, or the real clock again
    /// with `None`.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_automation_now(&self, at: Option<OffsetStamp>) {
        *self.automation_now.lock().unwrap() = at;
    }

    /// Now, for the automation verbs: the test clock when one is set.
    pub(crate) fn automation_clock(&self) -> OffsetStamp {
        #[cfg(any(test, feature = "testing"))]
        if let Some(at) = *self.automation_now.lock().unwrap() {
            return at;
        }
        now_offset()
    }

    /// `(now, stale_before)` in the one RFC 3339 spelling every lease time
    /// is written in, so the store compares them as strings.
    fn automation_window(&self) -> (String, String) {
        let now = self.automation_clock();
        let stale_before = now - time::seconds(LEASE_STALE_SECS);
        (now.rfc3339(), stale_before.rfc3339())
    }

    /// Refuse a caller who may not run `lp` on `domain`: reflect needs the
    /// right to curate its Reflection, evolve to write its knowledge. The
    /// right alone: where the loop runs is the status's to say.
    async fn require_loop_right(&self, lp: Loop, domain: &str, scope: &Scope) -> Result<()> {
        match lp {
            Loop::Reflect => {
                let (right, _) = self
                    .caller_reflection_right(domain, &loop_caller(scope))
                    .await?;
                if right < ReflectionRight::Curate {
                    return Err(EngineError::Forbidden(format!(
                        "your access to the Reflection of '{domain}' is {}, and curate is needed to run its reflect loop",
                        crate::scope::reflection_right_word(right)
                    )));
                }
            }
            Loop::Evolve => {
                self.require_domain(domain, scope).await?;
                if let Some(e) = self.loop_write_refusal(domain).await {
                    return Err(e);
                }
                if !self
                    .writable_domains(scope)
                    .await?
                    .iter()
                    .any(|d| d == domain)
                {
                    return Err(EngineError::Forbidden(format!(
                        "you may not write to '{domain}', so you may not run its evolve loop"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Every domain `scope` may run `lp` on: reflect, the domains with
    /// Reflection switched on that it curates (wherever their home is), not
    /// read-only and not a local copy a connected server replaces; evolve,
    /// the domains it may write.
    async fn loop_domains(&self, lp: Loop, scope: &Scope) -> Result<Vec<String>> {
        match lp {
            Loop::Evolve => self.writable_domains(scope).await,
            Loop::Reflect => {
                let hidden = self.hidden_for(scope).await?;
                let caller = loop_caller(scope);
                // Like the unnamed reflect queue: no local copy a connected
                // server replaces, and no read-only domain.
                let shadowed = self.shadowed_domains();
                let mut names = self.known_domain_names();
                names.retain(|name| !hidden.contains(name) && !shadowed.contains(name));
                names.sort();
                names.dedup();
                let mut out = Vec::new();
                for name in names {
                    if self.reflection_switch(&name) == crystalline_core::ReflectionSwitch::Off
                        || self.writes_refused(&name).await
                    {
                        continue;
                    }
                    if matches!(
                        self.caller_reflection_right(&name, &caller).await,
                        Ok((right, _)) if right >= ReflectionRight::Curate
                    ) {
                        out.push(name);
                    }
                }
                Ok(out)
            }
        }
    }

    /// Where `lp` on `domain` runs. Reflect runs on the Reflection's home
    /// ([`Engine::reflection_home_here`]); evolve on the instance that holds
    /// the domain's host lock, which off a shared database is this one.
    /// Why a loop may not run on `domain` because nothing may be written
    /// there ([`Engine::writes_refused`]), or `None`. A locked domain is
    /// answered as before; an archived repository with its own sentence.
    async fn loop_write_refusal(&self, domain: &str) -> Option<EngineError> {
        if self.domain_is_read_only(domain).await {
            return Some(EngineError::DomainReadOnly(domain.to_string()));
        }
        self.github_archived_repo(domain)
            .map(|repo| EngineError::DomainReadOnly(super::archived_sentence(domain, &repo)))
    }

    async fn loop_runs(&self, lp: Loop, domain: &str, scope: &Scope) -> Runs {
        // An instance started read-only writes nothing, so a run there
        // could do nothing.
        if self.read_only {
            return Runs::Nowhere(EngineError::ReadOnly);
        }
        match lp {
            Loop::Reflect => {
                if self.reflection_home_here(domain).await {
                    return Runs::Here;
                }
                match self.reflection_state(domain).await {
                    Ok(crystalline_core::reflection::ReflectionState::Elsewhere { url }) => {
                        Runs::On(url)
                    }
                    Ok(crystalline_core::reflection::ReflectionState::HostedElsewhere {
                        label: Some(label),
                    }) => Runs::On(label),
                    _ => Runs::Nowhere(
                        match self
                            .require_reflection(
                                domain,
                                &loop_caller(scope),
                                ReflectionRight::Curate,
                            )
                            .await
                        {
                            Err(e) => e,
                            Ok(_) => match self.loop_write_refusal(domain).await {
                                Some(e) => e,
                                None => EngineError::Refused(format!(
                                    "the Reflection of '{domain}' cannot run here right now; try again later"
                                )),
                            },
                        },
                    ),
                }
            }
            Loop::Evolve => {
                if let Some(e) = self.loop_write_refusal(domain).await {
                    return Runs::Nowhere(e);
                }
                // The home first, then the host lock among the instances that
                // are the home: instances of one shared database usually
                // serve one address, so they all are, and the lock picks one.
                // Where the home names another address than the lock holder
                // has, nobody in that group runs, and each names the other.
                if let Some(home) = self.evolve_home_elsewhere(domain) {
                    return Runs::On(home);
                }
                if !self.store_is_shared().await {
                    return Runs::Here;
                }
                // A read: the status asks it on every poll, and the lease
                // take decides nothing under the writer with it.
                let reader = self.reader();
                let host = match reader.domain_id(domain).await {
                    Ok(Some(id)) => reader.domain_host(id).await,
                    Ok(None) => Ok(None),
                    Err(e) => Err(e),
                };
                match host {
                    Ok(Some(host))
                        if !host.instance_id.is_empty() && host.instance_id != self.instance_id =>
                    {
                        Runs::On(if host.label.is_empty() {
                            host.instance_id
                        } else {
                            host.label
                        })
                    }
                    Ok(_) => Runs::Here,
                    Err(e) => Runs::Nowhere(e.into()),
                }
            }
        }
    }

    /// The `evolve_home` the MANIFEST of `domain` names, when the domain is
    /// a team domain and the home is not this instance: the loop runs there,
    /// and this clone refuses a scheduled run. A team domain is one connected
    /// to GitHub here, or a plain clone that carries the team marker, which
    /// could carry a run's changes to the team with a git push. A local or a
    /// virtual domain ignores the key, and so does a MANIFEST whose value is
    /// not an address (verify's `M013`).
    pub(super) fn evolve_home_elsewhere(&self, domain: &str) -> Option<String> {
        let ContentSource::File { root } = self.read_source(domain) else {
            return None;
        };
        let home = crystalline_core::evolve_home_at(&root)?;
        let team = self
            .domain_entry(domain)
            .is_ok_and(|entry| entry.origin.is_some())
            || crystalline_core::team_at(&root).is_some();
        (team && self.own_public_url().as_deref() != Some(home.as_str())).then_some(home)
    }

    /// Claim the evolve home of `domain` for this instance, for the evolve
    /// run that just took its lease: `(home, note)`.
    ///
    /// Crystalline never starts a program, so it has no switch that says
    /// "evolve is scheduled here". The lease take is the one step every
    /// scheduled runner passes through (`evolve run`, `watch`, a container
    /// job, n8n, a run a webhook started), which makes it the moment an
    /// instance learns that it runs evolve. Only a domain connected to
    /// GitHub here with no `evolve_home` is claimed, and only by an instance
    /// with a `service.public_url`: without one it cannot be named, and the
    /// note says every clone may still run evolve.
    ///
    /// The line is written as the runner, through the edit path (a draft on
    /// a domain that reviews changes), and noted as the run's write, so the
    /// run's own pull request carries it and the merge makes it every
    /// clone's. A MANIFEST whose `evolve_home` is not an address is left to
    /// its owner (`M013`), as the team marker leaves an unknown `team`.
    /// A failed write never fails the take: the run goes on, and the note
    /// says why there is no home.
    async fn claim_evolve_home(
        &self,
        domain: &str,
        scope: &Scope,
    ) -> (Option<String>, Option<String>) {
        let connected = self.config.read().unwrap().github_enabled()
            && self
                .domain_entry(domain)
                .is_ok_and(|entry| entry.origin.is_some());
        if !connected {
            return (None, None);
        }
        let ContentSource::File { root } = self.read_source(domain) else {
            return (None, None);
        };
        let declared = std::fs::read_to_string(root.join("MANIFEST.md"))
            .ok()
            .and_then(|source| {
                let engram = parse_engram(&source).ok()?;
                Manifest::from_engram(&engram, &source)
                    .declared_evolve_home()
                    .map(str::to_string)
            });
        if let Some(declared) = declared {
            if crystalline_core::validate_evolve_home(&declared).is_ok() {
                // The loop runs here, so the home is this instance already.
                return (None, None);
            }
            return (
                None,
                Some(format!(
                    "'{domain}' names an evolve_home that is not a server address (`{declared}`, verify reports it as M013), so every clone of it may run evolve. Remove the line, and the next scheduled evolve run at an instance with a public address claims the home."
                )),
            );
        }
        if self.evolve_claim_declined(domain) {
            return (
                None,
                Some(format!(
                    "'{domain}' has no evolve_home yet, so every clone of it may run evolve. This instance does not claim it again on its own (see crystalline doctor)."
                )),
            );
        }
        let Some(own) = self
            .own_public_url()
            .filter(|own| crystalline_core::validate_evolve_home(own).is_ok())
        else {
            return (
                None,
                Some(format!(
                    "'{domain}' has no evolve_home yet, so every clone of it may run evolve. This instance has no public address, so it cannot become the home: the first scheduled evolve run at an instance with one claims it."
                )),
            );
        };
        let edit = vec![super::domain_settings::PolicyEdit::Set {
            key: crystalline_core::EVOLVE_HOME_KEY.to_string(),
            value: own.clone(),
        }];
        if let Err(e) = self.write_engine_policies(domain, edit, scope).await {
            tracing::warn!("claiming the evolve home of '{domain}': {e}");
            return (
                None,
                Some(format!(
                    "'{domain}' has no evolve_home yet, so every clone of it may run evolve. Writing this instance as its home failed: {e}"
                )),
            );
        }
        self.note_claim_written(domain, scope).await;
        (
            Some(own.clone()),
            Some(format!(
                "This instance is now the evolve home of '{domain}' (evolve_home: {own}). The run's pull request carries the MANIFEST change, or the next run's when this run shares nothing; once it is merged, other clones of the domain refuse a scheduled evolve run."
            )),
        )
    }

    /// Note the MANIFEST as the evolve run's own write, for a runner with an
    /// account, so its attributed share carries the evolve home's line. A
    /// reflect run of the same account at the same time does not carry it.
    async fn note_claim_written(&self, domain: &str, scope: &Scope) {
        if let Some(account) = scope_account(scope)
            && let Err(e) = self
                .note_written_in(
                    domain,
                    &account,
                    Some(Loop::Evolve),
                    &[WrittenPath {
                        path: MANIFEST_FILE.to_string(),
                        checksum: None,
                    }],
                )
                .await
        {
            tracing::warn!("noting the evolve home of '{domain}' for its run: {e}");
        }
    }

    /// The record that the team declined this instance's claim of the
    /// evolve home of `domain`, in its origin state folder.
    pub(crate) fn evolve_claim_declined_path(&self, domain: &str) -> Option<PathBuf> {
        self.origin_state_dir(domain)
            .ok()
            .map(|dir| dir.join(crystalline_remote::state::EVOLVE_HOME_DECLINED_FILE))
    }

    /// Whether the team declined this instance's claim of the evolve home of
    /// `domain` and nobody took the record away since.
    fn evolve_claim_declined(&self, domain: &str) -> bool {
        self.evolve_claim_declined_path(domain)
            .is_some_and(|path| path.is_file())
    }

    /// Withdraw this instance's unshared claim of the evolve home of
    /// `domain` when the team closed the pull request that carried it
    /// without merging: the MANIFEST goes back to the team's copy, and the
    /// decline is recorded, so the instance stops acting as the home and
    /// does not claim it again on its own. Answers the withdrawn address.
    ///
    /// The pull request carried the claim when it lists the MANIFEST with
    /// exactly the bytes the folder still holds; a MANIFEST changed since is
    /// a person's, and stays.
    async fn withdraw_declined_evolve_claim(&self, domain: &str) -> Option<String> {
        let own = self.pending_evolve_claim(domain)?;
        let dir = self.origin_state_dir(domain).ok()?;
        let state = crystalline_remote::state::OriginState::load(&dir).ok()??;
        let ContentSource::File { root } = self.read_source(domain) else {
            return None;
        };
        let current = std::fs::read(root.join(MANIFEST_FILE)).ok()?;
        let sha = sha256_hex(&current);
        let declined = state
            .proposals
            .iter()
            .chain(state.history.iter())
            .filter(|p| p.status == crystalline_remote::state::ProposalStatus::Declined)
            .flat_map(|p| p.files.iter())
            .any(|file| file.path == MANIFEST_FILE && file.sha256.as_deref() == Some(&sha));
        if !declined {
            return None;
        }
        let base = std::fs::read(dir.join("base").join(MANIFEST_FILE)).ok()?;
        if let Err(e) = std::fs::write(root.join(MANIFEST_FILE), &base).and_then(|()| {
            std::fs::write(
                dir.join(crystalline_remote::state::EVOLVE_HOME_DECLINED_FILE),
                &own,
            )
        }) {
            tracing::warn!("withdrawing the declined evolve home claim of '{domain}': {e}");
            return None;
        }
        if let Err(e) = self.sync(Some(domain)).await {
            tracing::warn!("syncing '{domain}' after withdrawing its evolve home claim: {e}");
        }
        Some(own)
    }

    /// This instance's address, when the MANIFEST of `domain` claims the
    /// evolve home for it and the claim is not in the team's copy yet: the
    /// folder's MANIFEST names this instance, the base snapshot's does not,
    /// and the two differ in nothing else but the `generated` stamp the
    /// edit path writes. A MANIFEST with a person's own unshared edit is not
    /// a pending claim, so the run holds it back as their work. A domain
    /// that reviews changes keeps the claim in the runner's draft, which the
    /// next take writes again (the folder has no home), so it needs no help.
    fn pending_evolve_claim(&self, domain: &str) -> Option<String> {
        let connected = self.config.read().unwrap().github_enabled()
            && self
                .domain_entry(domain)
                .is_ok_and(|entry| entry.origin.is_some());
        if !connected {
            return None;
        }
        let own = self.own_public_url()?;
        let ContentSource::File { root } = self.read_source(domain) else {
            return None;
        };
        let current = std::fs::read_to_string(root.join(MANIFEST_FILE)).ok()?;
        let current = crystalline_core::to_lf(&current).into_owned();
        if crystalline_core::evolve_home_of_source(&current).as_deref() != Some(own.as_str()) {
            return None;
        }
        let base_dir = self.origin_state_dir(domain).ok()?.join("base");
        let base = std::fs::read_to_string(base_dir.join(MANIFEST_FILE)).ok()?;
        let base = crystalline_core::to_lf(&base).into_owned();
        if crystalline_core::evolve_home_of_source(&base).as_deref() == Some(own.as_str()) {
            return None;
        }
        let bare = |text: &str| {
            let text = remove_frontmatter_field(text, crystalline_core::EVOLVE_HOME_KEY);
            remove_frontmatter_field(&text, "generated")
        };
        crystalline_core::frontmatter::same_content(&bare(&current), &bare(&base)).then_some(own)
    }

    /// The index row of `domain`, which the lease and the runs hang on.
    async fn loop_domain_id(&self, domain: &str) -> Result<DomainId> {
        let store = self.store.lock().await;
        store.domain_id(domain).await?.ok_or_else(|| {
            EngineError::Invalid(format!(
                "domain '{domain}' is not indexed yet; try again after its first sync"
            ))
        })
    }

    /// The lease of `lp` on `domain` when `token` holds it, a stale one
    /// included; refused otherwise.
    async fn held_lease(
        &self,
        lp: Loop,
        domain: &str,
        id: DomainId,
        token: &str,
    ) -> Result<AutomationLease> {
        let lease = {
            let store = self.store.lock().await;
            store.automation_lease(id, lp.as_str()).await?
        };
        lease
            .filter(|lease| !token.is_empty() && lease.token == token)
            .ok_or_else(|| lease_lost(lp, domain))
    }

    /// What `lp` would work on `domain` now, every item with its version.
    async fn loop_work(&self, lp: Loop, domain: &str, scope: &Scope) -> Result<Work> {
        #[cfg(any(test, feature = "testing"))]
        self.due_detections
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match lp {
            Loop::Reflect => {
                let (items, notes) = self
                    .reflect_due_items(domain, &loop_caller(scope), asks_mounts())
                    .await?;
                Ok(Work {
                    items: items.into_iter().map(|due| (due.key, due.page)).collect(),
                    judgment: 0,
                    notes,
                })
            }
            Loop::Evolve => {
                let today = self.automation_clock().day().ymd();
                let swept = self
                    .evolve_findings(
                        &EvolveParams {
                            domains: vec![domain.to_string()],
                            today: Some(today),
                            ..EvolveParams::default()
                        },
                        scope,
                    )
                    .await?;
                // One item per rule, engram and (for a pair rule) pair; the
                // version is the scope an acknowledgment records, which moves
                // only when the evidence does, never with the date. A rule
                // whose scope is empty keeps one constant version, so once a
                // run left it, it stays left until its key changes, as an
                // acknowledgment of it would.
                let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
                let mut judgment = 0u64;
                for f in &swept.findings {
                    if f.class != Class::Mechanical {
                        judgment += 1;
                        continue;
                    }
                    let mut key = format!("{}:{}:{}", f.rule, f.domain, f.permalink);
                    if crystalline_index::is_pair_scoped(f.rule) && !f.scope.is_empty() {
                        key.push(':');
                        key.push_str(&f.scope);
                    }
                    grouped.entry(key).or_default().push(f.scope.clone());
                }
                let items = grouped
                    .into_iter()
                    .map(|(key, mut scopes)| {
                        scopes.sort();
                        let version = version_of(scopes.iter().map(String::as_str));
                        (
                            DueKey {
                                kind: "finding".to_string(),
                                key,
                                version,
                            },
                            String::new(),
                        )
                    })
                    .collect();
                Ok(Work {
                    items,
                    judgment,
                    notes: Vec::new(),
                })
            }
        }
    }

    /// [`Engine::loop_work`] less what the newest run left for a person at
    /// the same version (every record carries what the run before it left,
    /// so the newest says it all), and whether the loop is held after two
    /// failed runs ([`held_after_failures`]).
    async fn loop_due(&self, lp: Loop, domain: &str, id: DomainId, scope: &Scope) -> Result<Due> {
        let work = self.loop_work(lp, domain, scope).await?;
        let runs = self.reader().automation_runs(id, lp.as_str(), 2).await?;
        let left: &[DueKey] = runs.first().map_or(&[], |run| run.left_items.as_slice());
        let (still_left, items): (Vec<_>, Vec<_>) = work
            .items
            .into_iter()
            .partition(|(item, _)| left.iter().any(|l| same_item(l, item)));
        metrics::loop_due(lp, domain, items.len());
        Ok(Due {
            left: still_left.len(),
            held: held_after_failures(&runs, &items),
            still_left: still_left.into_iter().map(|(key, _)| key).collect(),
            items,
            judgment: work.judgment,
            notes: work.notes,
        })
    }

    /// One domain's entry in [`Engine::automation_status`].
    ///
    /// `counted` is whether the caller may run the loop: only then are the
    /// due items worked out (they need the right to curate the Reflection or
    /// to write the knowledge). Without it the entry still shows the lease,
    /// the last run and the delivery, and counts nothing. `force` skips the
    /// backoff after failed runs, and nothing else.
    async fn loop_status(
        &self,
        lp: Loop,
        domain: &str,
        scope: &Scope,
        counted: bool,
        force: bool,
    ) -> Result<Value> {
        let runs_on = self.loop_runs(lp, domain, scope).await;
        // Every read of a status goes through the read connections: a poll
        // never queues for the writer. A lease take or a run record has
        // committed before it answered, so the next status sees it. The
        // lease and the runs are two reads, so a run recorded between them
        // can show for one poll as running and as the last run.
        let reader = self.reader();
        let id = reader.domain_id(domain).await?;
        let (lease, runs) = match id {
            Some(id) => (
                reader.automation_lease(id, lp.as_str()).await?,
                reader.automation_runs(id, lp.as_str(), RUNS_KEPT).await?,
            ),
            None => (None, Vec::new()),
        };
        let last_run = runs.first();
        // The wait after failed runs in a row, while it lasts.
        let backing_off = self.backing_off(&runs);
        let (_, stale_before) = self.automation_window();
        let running = lease.filter(|lease| lease.renewed_at.as_str() >= stale_before.as_str());
        let due = match (&runs_on, id) {
            (Runs::Here, Some(id)) if counted => Some(self.loop_due(lp, domain, id, scope).await?),
            _ => None,
        };
        let counts = match lp {
            Loop::Reflect => {
                let items = due.as_ref().map(|d| d.items.as_slice()).unwrap_or_default();
                // A page whose freshness ran out is counted on its own: the
                // trigger sends it without waiting for quiet sources.
                let stale = |k: &DueKey| k.kind == "update" && k.key.starts_with(STALE_KEY);
                let of = |kind: &str| {
                    items
                        .iter()
                        .filter(|(k, _)| k.kind == kind && !stale(k))
                        .count()
                };
                let pages = items
                    .iter()
                    .filter(|(k, page)| k.kind == "update" && !stale(k) && !page.is_empty())
                    .map(|(_, page)| page.as_str())
                    .collect::<BTreeSet<_>>()
                    .len();
                json!({
                    "waiting_for_the_agent": of("review"),
                    "feedback": of("feedback"),
                    "updates": of("update"),
                    "pages_to_update": pages,
                    "stale": items.iter().filter(|(k, _)| stale(k)).count(),
                })
            }
            Loop::Evolve => json!({
                "mechanical": due.as_ref().map_or(0, |d| d.items.len()),
                "judgment": due.as_ref().map_or(0, |d| d.judgment),
            }),
        };
        // When the next page falls due, with counts and without: the cheap
        // poll a runner makes to know when to come back, and the trigger's
        // timer. Only where the loop runs here.
        let next_stale = match (lp, &runs_on, id) {
            (Loop::Reflect, Runs::Here, Some(_)) => self.next_stale(domain).await?,
            _ => None,
        };
        // Held after two failed runs on the same items, once their backoff
        // is over: no run until something changes. The counts stay, so a
        // person still sees what waits.
        let held = running.is_none()
            && !force
            && backing_off.is_none()
            && due.as_ref().is_some_and(|d| d.held);
        let is_due = running.is_none()
            && (force || backing_off.is_none())
            && !held
            && due.as_ref().is_some_and(|d| !d.items.is_empty());
        // The trigger's delivery only where the MANIFEST turns it on.
        let delivery = if self.loop_trigger(domain, lp).await == crystalline_core::Trigger::Webhook
        {
            json!(self.automation_delivery(domain, lp))
        } else {
            Value::Null
        };
        let mut entry = json!({
            "domain": domain,
            "loop": lp,
            "due": is_due,
            "counts": counts,
            "left_for_person": due.as_ref().map_or(0, |d| d.left),
            "running": running.as_ref().map(running_json),
            "runs_on": match &runs_on {
                Runs::On(name) => Some(name.as_str()),
                _ => None,
            },
            "reason": match runs_on {
                Runs::Nowhere(_) => Some(NOT_HOSTED_HERE.to_string()),
                _ if held => Some(HELD_AFTER_FAILURES_REASON.to_string()),
                _ => backing_off.map(backoff_reason),
            },
            "last_run": last_run.map(run_json),
            "delivery": delivery,
            "next_stale_at": next_stale.as_ref().map(|(_, at)| at.as_str()),
            "next_stale_in_secs": next_stale.as_ref().map(|(secs, _)| *secs),
        });
        // A connected server the due check asked and that did not answer.
        if let Some(due) = due.as_ref().filter(|d| !d.notes.is_empty()) {
            entry["notes"] = json!(due.notes);
        }
        Ok(entry)
    }

    /// The unshared files of `domain` with their checksums now, the way a
    /// share sees them: a reviewing domain's drafts of the caller, else the
    /// working tree against the base. Empty for a domain with no origin.
    /// A deleted file has an empty checksum.
    async fn unshared_now(&self, domain: &str, scope: &Scope) -> Result<Vec<PathChecksum>> {
        if !self.config.read().unwrap().github_enabled() || !self.domain_has_origin(domain)? {
            return Ok(Vec::new());
        }
        if self.reviews_changes(domain) {
            let Some(actor) = crate::scope::overlay_actor(scope) else {
                return Ok(Vec::new());
            };
            let (_, root, _) = self.origin_spec_for_domain(domain)?;
            return Ok(self
                .overlay_local_changes(domain, &root, &actor)
                .await?
                .into_iter()
                .map(|(path, _, bytes)| PathChecksum {
                    path,
                    checksum: bytes.map(|b| sha256_hex(&b)).unwrap_or_default(),
                })
                .collect());
        }
        let (_, _, _, local) = self
            .team_local_changes(domain, None, crystalline_remote::digests::Digests::Exact)
            .await?;
        Ok(local
            .substantive()
            .map(|change| PathChecksum {
                path: change.path().to_string(),
                checksum: match change {
                    crystalline_remote::changes::LocalChange::Added { sha256, .. }
                    | crystalline_remote::changes::LocalChange::Modified { sha256, .. } => {
                        sha256.clone()
                    }
                    crystalline_remote::changes::LocalChange::Deleted { .. } => String::new(),
                },
            })
            .collect())
    }
}

/// What one loop's trigger webhook last did on one domain, for the status
/// answer and the policies card.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Delivery {
    /// When the last webhook was taken by its receiver, RFC 3339.
    pub last_sent: Option<String>,
    /// Why the last delivery failed; cleared by the next one that works.
    pub last_error: Option<String>,
    /// Whether this instance has a webhook URL and a secret to sign with.
    pub configured: bool,
}

/// What the engine keeps of a [`Delivery`]: everything but `configured`,
/// which is read from the config each time.
#[derive(Debug, Clone, Default)]
pub(super) struct DeliveryRecord {
    last_sent: Option<String>,
    last_error: Option<String>,
}

/// The instance's trigger webhook as the settings give it:
/// `automation.webhook.url` and `automation.webhook.secret`, the
/// environment overlay applied.
#[derive(Clone)]
pub struct WebhookTarget {
    /// The address, as set; the sender parses it before it posts.
    pub url: String,
    /// The signing secret, when one is set.
    pub secret: Option<String>,
}

/// Hand-written so the secret cannot reach a log line, nor the URL's
/// userinfo, path or query (a webhook path often works as a bearer): the
/// URL shows only its scheme and host.
impl std::fmt::Debug for WebhookTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let origin = match url::Url::parse(&self.url) {
            Ok(url) => format!("{}://{}", url.scheme(), url.host_str().unwrap_or("?")),
            Err(_) => "(not a URL)".to_string(),
        };
        f.debug_struct("WebhookTarget")
            .field("url", &origin)
            .field("secret", &self.secret.as_ref().map(|_| "(set)"))
            .finish()
    }
}

impl Engine {
    /// The instance's trigger webhook, or `None` when no URL is set.
    pub fn webhook_target(&self) -> Option<WebhookTarget> {
        let config = self.config.read().unwrap();
        let webhook = config.automation.as_ref()?.webhook.as_ref()?;
        let url = webhook
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())?;
        Some(WebhookTarget {
            url: url.to_string(),
            secret: webhook
                .secret
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        })
    }

    /// How many mechanical findings make the evolve trigger send
    /// (`automation.evolve_threshold`).
    pub fn evolve_threshold(&self) -> u64 {
        self.config.read().unwrap().automation_evolve_threshold()
    }

    /// The trigger the MANIFEST of `domain` sets for `lp`; off when it sets
    /// none or the MANIFEST cannot be read. A virtual domain's MANIFEST is
    /// read from the database.
    pub async fn loop_trigger(&self, domain: &str, lp: Loop) -> crystalline_core::Trigger {
        let Ok(source) = self.manifest_markdown(domain).await else {
            return crystalline_core::Trigger::Off;
        };
        let Ok(engram) = parse_engram(&source) else {
            return crystalline_core::Trigger::Off;
        };
        Manifest::from_engram(&engram, &source).trigger(lp)
    }

    /// Every registered domain whose MANIFEST sets `<lp>_trigger: webhook`,
    /// sorted.
    pub async fn webhook_domains(&self, lp: Loop) -> Vec<String> {
        let mut names = self.known_domain_names();
        names.sort();
        names.dedup();
        let mut out = Vec::new();
        for name in names {
            if self.loop_trigger(&name, lp).await == crystalline_core::Trigger::Webhook {
                out.push(name);
            }
        }
        out
    }

    /// Whether a fresh lease of `lp` is held on `domain`: one read of the
    /// lease row, without the work a status computes.
    pub async fn automation_lease_fresh(&self, domain: &str, lp: Loop) -> Result<bool> {
        let store = self.store.lock().await;
        let Some(id) = store.domain_id(domain).await? else {
            return Ok(false);
        };
        let lease = store.automation_lease(id, lp.as_str()).await?;
        drop(store);
        let (_, stale_before) = self.automation_window();
        Ok(lease.is_some_and(|lease| lease.renewed_at.as_str() >= stale_before.as_str()))
    }

    /// Whether `scope` may be a loop run at work right now: it holds a live
    /// lease of either loop on any domain. A run's account holds its lease;
    /// a run as the machine owner holds one with no account, and on a local
    /// session the owner and its run look alike, so while such a lease is
    /// live every owner session counts as the run. Asked before a person is
    /// asked to share text on purpose (`super::disclosure`): a run never
    /// confirms, and an account that runs loops confirms through Fluid while
    /// its run is going. The anonymous caller has nobody behind it and counts
    /// as a run.
    pub async fn acts_for_a_run(&self, scope: &Scope) -> Result<bool> {
        if matches!(scope, Scope::Anonymous) {
            return Ok(true);
        }
        Ok(!self.run_domains(scope).await?.is_empty())
    }

    /// Whether the Reflection caller `caller` is unattended, so nobody
    /// watches what it removes: an agent of the loops (never anybody's
    /// interactive session), or a request whose session said it is
    /// unattended (its registration's mark or a run header:
    /// [`crate::read_limit::Limit::unattended`]). A live lease alone makes
    /// nobody unattended: the machine owner whose run holds one, an attended
    /// MCP session limited by it and a person in Fluid still act in person.
    pub(crate) fn is_unattended(&self, caller: &ReflectionCaller) -> bool {
        matches!(caller.scope, Scope::Agent { .. })
            || crate::read_limit::current().is_some_and(|limit| limit.unattended)
    }

    /// The domains `scope` holds a live lease of either loop on: what a run
    /// as `scope` works on now. For the machine owner, the leases held with
    /// no account. Sorted.
    pub async fn run_domains(&self, scope: &Scope) -> Result<Vec<String>> {
        let mut out: Vec<String> = self
            .run_leases(scope)
            .await?
            .into_iter()
            .map(|(_, domain)| domain)
            .collect();
        out.dedup();
        Ok(out)
    }

    /// The live leases `scope` holds, as (loop, domain), sorted by domain:
    /// [`Engine::run_domains`] with the loop each one runs.
    ///
    /// Asked for every MCP tool call, resource read and prompt (the agent
    /// gate), so it reads through [`Engine::reader`], never the writer lock,
    /// as `loop_status` does: a lease take has committed before it answered,
    /// so the next call sees it.
    pub async fn run_leases(&self, scope: &Scope) -> Result<Vec<(Loop, String)>> {
        let (_, stale_before) = self.automation_window();
        let mut domains: Vec<String> = self.registered_domain_entries().keys().cloned().collect();
        domains.sort();
        let store = self.reader();
        let mut out = Vec::new();
        for domain in domains {
            let Some(id) = store.domain_id(&domain).await? else {
                continue;
            };
            for lp in [Loop::Reflect, Loop::Evolve] {
                let Some(lease) = store.automation_lease(id, lp.as_str()).await? else {
                    continue;
                };
                if lease.renewed_at.as_str() < stale_before.as_str() {
                    continue;
                }
                let held = match scope {
                    Scope::User { account, .. } => {
                        lease.holder.account.as_deref() == Some(account.as_str())
                    }
                    Scope::Agent { name, .. } => {
                        lease.holder.account.as_deref()
                            == Some(crate::scope::agent_key(name).as_str())
                    }
                    Scope::Unrestricted => lease.holder.account.is_none(),
                    Scope::Anonymous | Scope::OpenTierIdentity { .. } => false,
                };
                if held {
                    out.push((lp, domain.clone()));
                }
            }
        }
        Ok(out)
    }

    /// The domains a request by `scope` may not read because it is
    /// unattended (`crate::read_limit`), or `None` when it is attended.
    ///
    /// A request is unattended when its session says so (`marked`: started
    /// with `crystalline mcp --unattended`, which every headless loop run's
    /// MCP config carries, or named a run domain) or when `scope` holds a
    /// live loop lease ([`Engine::run_domains`]; for the machine owner any
    /// lease held with no account, since the owner and the owner's own run
    /// look alike on a local session). It may read a domain X only when
    /// every reader of the domain D it works on may read X
    /// (`readers_cover(D, X)`, with `reflection.cite_shared` and, under
    /// `reflection.backup_sources` `hold_back` or `refuse`, the GitHub half:
    /// under `hold_back` a run's thread answers and engram writes still reach
    /// the backup, so it reads as under `refuse`). D is:
    ///
    /// * `run_domain`, the domain the run started this session for, while
    ///   `scope` holds a live lease on it (a name without that lease counts
    ///   for nothing, so it can only ever narrow);
    /// * otherwise each domain `scope` holds a live lease on, and X must be
    ///   covered for all of them (the intersection);
    /// * otherwise every registered domain: a session marked unattended with
    ///   no lease may write anywhere, so it reads only what every domain's
    ///   readers may read (in practice the domains everyone signed in may
    ///   read, and under `reflection.backup_sources` `hold_back` or `refuse`
    ///   no local domain while any domain is backed up to GitHub).
    ///
    /// It writes only into the domains D it works on (the named one, or each
    /// leased one); with no lease it may write wherever its rights allow,
    /// since every reader of every domain may read what it reads. Fails
    /// safe: an error hides every domain and allows no write.
    pub async fn read_limit_for(
        &self,
        scope: &Scope,
        marked: bool,
        run_domain: Option<&str>,
    ) -> Option<crate::read_limit::Limit> {
        self.read_limit_for_loop(scope, marked, run_domain, None)
            .await
    }

    /// [`Engine::read_limit_for`] for a session bound to the loop `run_loop`
    /// (the run-loop header, or an agent of one loop): only the leases of
    /// that loop count as what it works on. `None` counts the leases of
    /// both loops.
    pub async fn read_limit_for_loop(
        &self,
        scope: &Scope,
        marked: bool,
        run_domain: Option<&str>,
        run_loop: Option<Loop>,
    ) -> Option<crate::read_limit::Limit> {
        let leases = self.run_leases(scope).await;
        if let Err(e) = &leases {
            tracing::warn!("the loop leases were not read; reading nothing: {e}");
        }
        self.read_limit_from_leases(leases.as_deref().ok(), marked, run_domain, run_loop)
            .await
    }

    /// [`Engine::read_limit_for_loop`] from leases already read
    /// ([`Engine::run_leases`]), so one call decides everything from one
    /// snapshot; `None` is leases that could not be read, which hides every
    /// domain and allows no write.
    ///
    /// The loop only ever narrows: a session bound to a loop it holds no
    /// lease of, while it holds a lease of the other loop, still reads like
    /// that lease's run and writes nowhere.
    pub async fn read_limit_from_leases(
        &self,
        leases: Option<&[(Loop, String)]>,
        marked: bool,
        run_domain: Option<&str>,
        run_loop: Option<Loop>,
    ) -> Option<crate::read_limit::Limit> {
        let all: Vec<String> = self.registered_domain_entries().keys().cloned().collect();
        let Some(leases) = leases else {
            return Some(crate::read_limit::Limit {
                hidden: all.into_iter().collect(),
                writes: Some(Vec::new()),
                unattended: marked,
                mounts: None,
            });
        };
        let domains_of = |only: Option<Loop>| {
            let mut domains: Vec<String> = leases
                .iter()
                .filter(|(lp, _)| only.is_none_or(|only| only == *lp))
                .map(|(_, domain)| domain.clone())
                .collect();
            domains.sort();
            domains.dedup();
            domains
        };
        let held = domains_of(None);
        let works_on = domains_of(run_loop);
        if held.is_empty() && !marked && run_domain.is_none() {
            return None;
        }
        // Bound to a loop it holds no lease of: it reads like the leases it
        // holds and writes nowhere.
        if works_on.is_empty() && !held.is_empty() {
            return Some(crate::read_limit::Limit {
                hidden: self.hidden_beside(&all, &held).await,
                writes: Some(Vec::new()),
                unattended: marked,
                mounts: None,
            });
        }
        // What the run works on, and so may write into. Without a lease it
        // may write wherever its rights allow: what it reads every reader of
        // every domain may read, so nothing it writes reaches anyone new.
        let (targets, writes) = match run_domain {
            Some(domain) if works_on.iter().any(|d| d == domain) => {
                (vec![domain.to_string()], Some(vec![domain.to_string()]))
            }
            _ if !works_on.is_empty() => (works_on.clone(), Some(works_on)),
            _ => (all.clone(), None),
        };
        let hidden = self.hidden_beside(&all, &targets).await;
        // Only a run that writes into owner-private domains alone reaches
        // connected ones: what it reads there it can carry only to pages
        // nobody but their owner reads.
        let mounts = match &writes {
            Some(works) if !works.is_empty() => self.admitted_mounts(&targets).await,
            _ => None,
        };
        Some(crate::read_limit::Limit {
            hidden,
            writes,
            unattended: marked,
            mounts,
        })
    }

    /// The limit a connected machine's run forwards with a call
    /// (`crystalline_remote::RUN_LIMIT_KEY`), as this server applies it:
    /// every domain here hidden except the ones `admitted` names (by any of
    /// their names here), and no write anywhere. It only ever narrows: it
    /// is added to what the connected account's own rights hide, and a name
    /// that is no domain here admits nothing.
    pub async fn forwarded_limit(&self, admitted: &[String]) -> crate::read_limit::Limit {
        let table = self.name_table_now().await;
        let kept: HashSet<&str> = admitted
            .iter()
            .filter_map(|name| table.resolve(name))
            .collect();
        crate::read_limit::Limit {
            hidden: self
                .registered_domain_entries()
                .keys()
                .filter(|name| !kept.contains(name.as_str()))
                .cloned()
                .collect(),
            writes: Some(Vec::new()),
            unattended: true,
            mounts: None,
        }
    }

    /// The domains of `all` a run working on `targets` may not read: those
    /// not every reader of each target may read ([`Reach::ReadLimit`]).
    /// Fails safe: a domain whose readers cannot be compared is hidden.
    ///
    /// Every pair is held against the rule on its own, but who reads a
    /// domain is read from the accounts store once for all pairs: the reads
    /// grow with the domains, not with the pairs. So a right withdrawn while
    /// this call runs may count only from the next call on.
    async fn hidden_beside(&self, all: &[String], targets: &[String]) -> HashSet<String> {
        let mut facts = crate::scope::ReaderFacts::default();
        let mut hidden = HashSet::new();
        for source in all {
            for target in targets {
                if target == source {
                    continue;
                }
                match self
                    .readers_cover_from(
                        &mut facts,
                        target,
                        source,
                        super::sources::Reach::ReadLimit,
                    )
                    .await
                {
                    Ok(true) => {}
                    Ok(false) | Err(_) => {
                        hidden.insert(source.clone());
                        break;
                    }
                }
            }
        }
        hidden
    }

    /// The name this instance shows people: the label its host locks carry,
    /// else the one it was given, else its id.
    pub fn instance_name(&self) -> String {
        if let Some(label) = self.resolved_label.lock().unwrap().clone()
            && !label.is_empty()
        {
            return label;
        }
        if !self.label.is_empty() {
            return self.label.clone();
        }
        self.instance_id.clone()
    }

    /// What the trigger webhook of `lp` last did on `domain`.
    pub fn automation_delivery(&self, domain: &str, lp: Loop) -> Delivery {
        let target = self.webhook_target();
        let configured = target.as_ref().is_some_and(|t| t.secret.is_some());
        // A URL without a secret never sends, and says so from the settings,
        // so the state shows after a restart and before the trigger looks.
        let no_secret = target.as_ref().is_some_and(|t| t.secret.is_none());
        let record = self
            .automation_deliveries
            .lock()
            .unwrap()
            .get(&(domain.to_string(), lp))
            .cloned()
            .unwrap_or_default();
        Delivery {
            last_sent: record.last_sent,
            last_error: record
                .last_error
                .or_else(|| no_secret.then(|| WEBHOOK_NO_SECRET.to_string())),
            configured,
        }
    }

    /// Record how a delivery of the trigger webhook of `lp` on `domain`
    /// ended: `Ok` with the time its receiver took it, which clears the last
    /// error, or `Err` with why it failed, which keeps the last time sent.
    pub fn record_delivery(
        &self,
        domain: &str,
        lp: Loop,
        outcome: std::result::Result<String, String>,
    ) {
        let mut deliveries = self.automation_deliveries.lock().unwrap();
        let record = deliveries.entry((domain.to_string(), lp)).or_default();
        match outcome {
            Ok(sent_at) => {
                record.last_sent = Some(sent_at);
                record.last_error = None;
            }
            Err(error) => record.last_error = Some(error),
        }
    }
}

/// The refusal of a renew, a record or a share whose token no longer holds
/// the lease.
fn lease_lost(lp: Loop, domain: &str) -> EngineError {
    EngineError::Refused(format!(
        "lease is not held: this run's {lp} lease of '{domain}' expired or another run took it"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GitHub as fixed tables: which of the domains it governs, and who
    /// reads each (`None` when that is not known).
    struct Tables(std::collections::HashMap<String, Option<HashSet<String>>>);

    #[async_trait::async_trait]
    impl crate::scope::KnowledgeGovernor for Tables {
        fn governed_domains(&self) -> HashSet<String> {
            self.0.keys().cloned().collect()
        }
        async fn knowledge(&self, _: &str, _: &str) -> crate::scope::GithubKnowledge {
            crate::scope::GithubKnowledge::Unlinked
        }
        async fn repository_public(&self, _: &str) -> bool {
            false
        }
        async fn readers(&self, domain: &str) -> Option<HashSet<String>> {
            self.0.get(domain).cloned().flatten()
        }
    }

    /// The domains hidden beside `targets` as they were worked out before
    /// the reads were shared (0.40.3): every pair asked alone.
    async fn hidden_pairwise(
        engine: &Engine,
        all: &[String],
        targets: &[String],
    ) -> HashSet<String> {
        let mut hidden = HashSet::new();
        for source in all {
            for target in targets {
                if target == source {
                    continue;
                }
                let reach = crate::engine::sources::Reach::ReadLimit;
                match engine.readers_cover_in(target, source, reach).await {
                    Ok(true) => {}
                    Ok(false) | Err(_) => {
                        hidden.insert(source.clone());
                        break;
                    }
                }
            }
        }
        hidden
    }

    /// **The read limit hides the same domains with shared reads**, over
    /// shared, private and governed domains, domains on GitHub and not, a
    /// domain with no record and one no read answers, for every setting of
    /// `reflection.cite_shared` and `reflection.backup_sources`, and for one
    /// target, two and all of them.
    #[tokio::test]
    async fn the_domains_hidden_beside_a_run_are_the_same_with_shared_reads() {
        use crate::auth_store::{AuthStore, MemberLevel, ReflectionLevel, Role};
        use crystalline_core::config::{
            BackupSources, CiteShared, DomainEntry, GlobalConfig, OriginConfig, ReflectionConfig,
        };

        let tmp = tempfile::tempdir().unwrap();
        let auth = std::sync::Arc::new(
            AuthStore::open(&tmp.path().join("web-auth.db"))
                .await
                .unwrap(),
        );
        for (name, role) in [
            ("boss", Role::Admin),
            ("keeper", Role::Editor),
            ("mem", Role::Viewer),
            ("guest", Role::None),
        ] {
            auth.add_user(name, name, None, role, "pw12345678")
                .await
                .unwrap();
        }
        for domain in ["lab", "vault", "gh-lab", "gh-dark"] {
            auth.set_domain_visibility(domain, true, "keeper")
                .await
                .unwrap();
        }
        auth.upsert_domain_member("lab", "mem", MemberLevel::Viewer, None, "keeper")
            .await
            .unwrap();
        auth.set_reflection_grant("team", "guest", ReflectionLevel::Reader, "keeper")
            .await
            .unwrap();
        let readers = |names: &[&str]| Some(names.iter().map(|n| n.to_string()).collect());
        let governor = std::sync::Arc::new(Tables(
            [
                ("gh-lab".to_string(), readers(&["mem"])),
                ("gh-dark".to_string(), None),
            ]
            .into(),
        ));
        let all: Vec<String> = [
            "open", "team", "lab", "vault", "gh-lab", "gh-dark", "gone", " ",
        ]
        .map(String::from)
        .into();
        let mut answers = HashSet::new();
        for cite in [CiteShared::On, CiteShared::Off] {
            for backup in [
                BackupSources::Full,
                BackupSources::HoldBack,
                BackupSources::Refuse,
            ] {
                let mut cfg = GlobalConfig::default();
                for name in &all {
                    let mut entry = DomainEntry::file(tmp.path().join(name.trim()));
                    if ["team", "gh-lab", "gh-dark"].contains(&name.as_str()) {
                        entry.origin = Some(OriginConfig {
                            repo: format!("acme/{name}"),
                            path: None,
                            branch: None,
                            poll_secs: None,
                        });
                    }
                    cfg.domains.insert(name.clone(), entry);
                }
                cfg.reflection = Some(ReflectionConfig {
                    cite_shared: Some(cite),
                    backup_sources: Some(backup),
                });
                let store = crystalline_index::TursoStore::open_in_memory()
                    .await
                    .unwrap();
                let engine = Engine::new(
                    std::sync::Arc::new(crystalline_index::StoreLock::new(store)),
                    cfg,
                    None,
                    None,
                )
                .with_token_store_dir(tmp.path().join("tokens"));
                engine.set_domain_access(std::sync::Arc::new(
                    crate::scope::DomainAccess::new(auth.clone()).with_governor(governor.clone()),
                ));
                let mut runs: Vec<Vec<String>> =
                    all.iter().map(|name| vec![name.clone()]).collect();
                runs.push(vec!["open".to_string(), "lab".to_string()]);
                runs.push(all.clone());
                for targets in runs {
                    let shared = engine.hidden_beside(&all, &targets).await;
                    assert_eq!(
                        shared,
                        hidden_pairwise(&engine, &all, &targets).await,
                        "{cite:?}, {backup:?}, a run on {targets:?}"
                    );
                    let mut shared: Vec<String> = shared.into_iter().collect();
                    shared.sort();
                    answers.insert(shared);
                }
            }
        }
        assert!(answers.len() > 5, "a mix of answers: {answers:?}");
    }

    fn key(key: &str, version: &str) -> DueKey {
        DueKey {
            kind: "thread".to_string(),
            key: key.to_string(),
            version: version.to_string(),
        }
    }

    fn due(keys: &[DueKey]) -> Vec<(DueKey, String)> {
        keys.iter().map(|k| (k.clone(), String::new())).collect()
    }

    fn run(outcome: RunOutcome, due_at_start: Vec<DueKey>) -> AutomationRun {
        AutomationRun {
            started_at: "2026-12-08T10:00:00+00:00".to_string(),
            ended_at: "2026-12-08T10:05:00+00:00".to_string(),
            runner: "cli".to_string(),
            account: None,
            outcome: outcome.as_str().to_string(),
            done: 0,
            left: 0,
            judgment_waiting: 0,
            summary: String::new(),
            pr_url: None,
            left_items: Vec::new(),
            due_at_start,
            // A failed run here failed the deterministic way.
            failure_kind: (outcome == RunOutcome::Failed)
                .then(|| FailureKind::Deterministic.as_str().to_string()),
            usage: Vec::new(),
        }
    }

    /// Two failed runs, newest first.
    fn failed_twice(first: Vec<DueKey>, second: Vec<DueKey>) -> [AutomationRun; 2] {
        [
            run(RunOutcome::Failed, second),
            run(RunOutcome::Failed, first),
        ]
    }

    #[test]
    fn two_failures_on_the_same_items_hold_what_is_still_due() {
        let a = key("thread:a", "v1");
        let b = key("thread:b", "v1");
        let runs = failed_twice(vec![a.clone(), b.clone()], vec![b.clone(), a.clone()]);
        assert!(held_after_failures(&runs, &due(&[a.clone(), b])));
        assert!(held_after_failures(&runs, &due(std::slice::from_ref(&a))));
        assert!(
            !held_after_failures(&runs, &[]),
            "nothing due holds nothing"
        );
    }

    #[test]
    fn a_change_or_another_due_set_is_no_hold() {
        let a = key("thread:a", "v1");
        let b = key("thread:b", "v1");
        let runs = failed_twice(vec![a.clone()], vec![a.clone()]);
        assert!(!held_after_failures(&runs, &due(&[key("thread:a", "v2")])));
        assert!(!held_after_failures(&runs, &due(&[a.clone(), b.clone()])));
        let runs = failed_twice(vec![a.clone()], vec![a.clone(), b]);
        assert!(!held_after_failures(&runs, &due(std::slice::from_ref(&a))));
    }

    #[test]
    fn only_two_failed_runs_in_a_row_hold() {
        let a = key("thread:a", "v1");
        for other in [
            RunOutcome::Done,
            RunOutcome::StoppedAtCap,
            RunOutcome::Expired,
            RunOutcome::NothingDue,
        ] {
            let runs = [
                run(RunOutcome::Failed, vec![a.clone()]),
                run(other, vec![a.clone()]),
            ];
            assert!(
                !held_after_failures(&runs, &due(std::slice::from_ref(&a))),
                "{other:?}"
            );
        }
        let one = [run(RunOutcome::Failed, vec![a.clone()])];
        assert!(!held_after_failures(&one, &due(std::slice::from_ref(&a))));
    }

    /// A failure of the transient kind (a broken session, an exit code, a
    /// signal, a lost lease) holds nothing, beside either kind, and neither
    /// does a failed run recorded without a kind. The summary text decides
    /// nothing: a transient run whose summary reads like the old marker does
    /// not hold.
    #[test]
    fn only_deterministic_failures_hold() {
        let a = key("thread:a", "v1");
        let transient = |why: &str| AutomationRun {
            summary: why.to_string(),
            failure_kind: Some(FailureKind::Transient.as_str().to_string()),
            ..run(RunOutcome::Failed, vec![a.clone()])
        };
        let unkinded = || AutomationRun {
            summary: crystalline_core::automation::NO_SUMMARY_AFTER_WRITES.to_string(),
            failure_kind: None,
            ..run(RunOutcome::Failed, vec![a.clone()])
        };
        let deterministic = || run(RunOutcome::Failed, vec![a.clone()]);
        let now = due(std::slice::from_ref(&a));
        assert!(!held_after_failures(&[unkinded(), unkinded()], &now));
        assert!(!held_after_failures(&[deterministic(), unkinded()], &now));
        for why in [
            "The agent exited with code 1.",
            "The run was stopped by a signal.",
            "Another run took the lease.",
            crystalline_core::automation::NO_SUMMARY_AFTER_WRITES,
            "",
        ] {
            assert!(
                !held_after_failures(&[transient(why), transient(why)], &now),
                "{why}"
            );
            assert!(
                !held_after_failures(&[deterministic(), transient(why)], &now),
                "{why}"
            );
            assert!(
                !held_after_failures(&[transient(why), deterministic()], &now),
                "{why}"
            );
        }
        assert!(held_after_failures(
            &[deterministic(), deterministic()],
            &now
        ));
    }

    #[test]
    fn runs_from_before_the_due_set_was_kept_hold_nothing() {
        let old = || -> AutomationRun {
            serde_json::from_value(json!({
                "started_at": "2026-12-01T10:00:00+00:00",
                "ended_at": "2026-12-01T10:05:00+00:00",
                "runner": "cli",
                "account": null,
                "outcome": "failed",
                "done": 0,
                "left": 0,
                "judgment_waiting": 0,
                "summary": "",
                "pr_url": null,
                "left_items": [],
                "failure_kind": "deterministic",
            }))
            .unwrap()
        };
        assert!(old().due_at_start.is_empty());
        assert!(!held_after_failures(
            &[old(), old()],
            &due(&[key("thread:a", "v1")])
        ));
    }
}
