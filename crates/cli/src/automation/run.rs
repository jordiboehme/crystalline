//! `run` and `watch`: take the lease, run the agent, share, record.
//!
//! The lease is renewed by a future of its own, polled beside the agent's
//! exit, the stop signal and later the share and the record. A renew that
//! hangs therefore never holds up a stop, and the lease stays fresh until
//! the record answers.

#![deny(clippy::print_stdout)]

use super::*;
use crystalline_core::automation::{
    ACCOUNT_NUMBER_DIGITS, ModelUsage, SUMMARY_MAX_BYTES, cap_summary, digit_runs, has_aws_address,
};
use crystalline_core::time;

/// How long one renew may take. Well under the five minutes after which a
/// lease is stale; a renew that takes longer is retried on the next tick.
const RENEW_LIMIT: Duration = Duration::from_secs(15);

/// How long one record call may take before it is tried again.
const RECORD_LIMIT: Duration = Duration::from_secs(60);

/// Once a stop was seen, the record gets this long in all, so the whole stop
/// (up to 5 s for the agent, 5 s for the rest of its stream, then this) ends
/// inside a 30 s grace period such as Kubernetes gives a pod.
const STOPPED_RECORD_BUDGET: Duration = Duration::from_secs(15);

/// The first try of a record after a stop; a second try gets what is left of
/// [`STOPPED_RECORD_BUDGET`].
const STOPPED_RECORD_TRY: Duration = Duration::from_secs(10);

/// The waits before each new try of a failed record.
const RECORD_WAITS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// How many run logs are kept per loop and domain, like the run records.
const LOGS_KEPT: usize = crystalline_core::automation::RUNS_KEPT;

/// What `run` and `watch` start every run with.
pub(super) struct RunOptions {
    pub(super) args: RunArgs,
    pub(super) dry_run: bool,
    pub(super) json: bool,
    /// Skip the wait after failed runs (`run --force`).
    pub(super) force: bool,
}

/// Print what a script reads. Unlike a progress line it must not get lost
/// without a word.
fn print_answer(text: std::fmt::Arguments<'_>) -> anyhow::Result<()> {
    crystalline_core::say::data(text)
        .map_err(|e| anyhow::anyhow!("the answer could not be written to stdout: {e}"))
}

/// The exit code of a recorded run: 2 when it failed, else 0. The agent's
/// own code does not decide it, since `claude` exits 0 on an API error too.
pub(super) fn exit_code(outcome: RunOutcome) -> u8 {
    if outcome == RunOutcome::Failed {
        EXIT_ERROR
    } else {
        0
    }
}

/// Work `domain`, or every due domain in scope: 1 when nothing is due or
/// every due domain is already running, 2 when a run failed, else 0.
pub(super) async fn run_due(
    lp: Loop,
    client: &AutomationClient,
    domain: Option<&str>,
    opts: &RunOptions,
    stop: &watch::Receiver<bool>,
) -> anyhow::Result<u8> {
    let named: Vec<String> = domain.map(str::to_string).into_iter().collect();
    let answer = client.status(lp, &named, opts.force, true).await?;
    warn_token(&answer);
    let due: Vec<String> = domains_of(&answer)
        .iter()
        .filter(|d| d["due"] == true)
        .filter_map(|d| d["domain"].as_str().map(str::to_string))
        .collect();
    if due.is_empty() {
        for d in domains_of(&answer) {
            let name = d["domain"].as_str().unwrap_or("?");
            if d["running"].is_object() {
                crystalline_core::say_out!("{name}: already running");
            } else if let Some(home) = d["runs_on"].as_str() {
                crystalline_core::say_out!("{name}: runs on {home}");
            } else if let Some(reason) = d["reason"].as_str() {
                crystalline_core::say_out!("{name}: {reason}");
            }
            // A connected server that did not answer made nothing due.
            for note in d["notes"].as_array().into_iter().flatten() {
                if let Some(note) = note.as_str() {
                    crystalline_core::say_out!("{name}: {note}");
                }
            }
        }
        crystalline_core::say_out!("Nothing is due.");
        return Ok(EXIT_NOTHING);
    }
    let claude = find_claude()?;
    let mut code = None;
    for name in &due {
        if *stop.borrow() {
            break;
        }
        match run_one(lp, client, name, &claude, opts, stop).await? {
            Ran::Busy => {}
            Ran::Exited(c) => {
                if c != 0 || code.is_none() {
                    code = Some(c);
                }
            }
        }
    }
    Ok(code.unwrap_or(EXIT_NOTHING))
}

/// What one domain's run came to.
pub(super) enum Ran {
    /// The lease was held elsewhere; nothing ran.
    Busy,
    /// The run was recorded; this is its exit code.
    Exited(u8),
}

/// How the agent session ended.
pub(super) enum Ended {
    /// It exited by itself, with this code (`None` when a signal killed it).
    Exited(Option<i32>),
    /// This process got a stop signal and stopped it, or never started it.
    Stopped,
    /// A renew was refused: another run holds the lease now.
    LeaseLost(String),
    /// It could not be started or watched.
    Broken(String),
}

/// Take the lease on `domain`, run the agent, share, record. `Busy` when the
/// take was refused because a run is going or the loop runs elsewhere.
pub(super) async fn run_one(
    lp: Loop,
    client: &AutomationClient,
    domain: &str,
    claude: &Path,
    opts: &RunOptions,
    stop: &watch::Receiver<bool>,
) -> anyhow::Result<Ran> {
    let args = &opts.args;
    // A stop never waits on the server: no lease is taken yet. A dry run
    // asks too, so it shows the tools the server forbids.
    let Some(setup) = unless_stopped(run_prompt(lp, client, domain, args.max_items), stop).await
    else {
        return Ok(Ran::Busy);
    };
    let setup = setup?;
    if opts.dry_run {
        let shown = ClaudeRun {
            program: claude.to_path_buf(),
            mcp_config: PathBuf::from("<mcp config>"),
            prompt: "<prompt>".to_string(),
            skills_file: setup.skills_loaded().then(|| PathBuf::from("<skills>")),
            disallowed_tools: setup.disallowed_tools,
            max_turns: args.max_turns,
            model: args.model.clone(),
        };
        let mut words = vec![claude.to_string_lossy().into_owned()];
        words.extend(
            claude_args(&shown).into_iter().map(
                |a| {
                    if a.is_empty() { "\"\"".to_string() } else { a }
                },
            ),
        );
        print_answer(format_args!(
            "Would run the {lp} loop on {domain}:\n  {}\n",
            words.join(" ")
        ))?;
        return Ok(Ran::Exited(0));
    }
    let take = client.verb(
        "automation_lease_take",
        lp,
        take_request(domain, &args.runner, opts.force),
    );
    let Some(take) = unless_stopped(take, stop).await else {
        return Ok(Ran::Busy);
    };
    let take = match take {
        Ok(take) => take,
        Err(e) if is_refusal(&e) && is_busy(&e) => {
            crystalline_core::say_out!("{domain}: {e}");
            return Ok(Ran::Busy);
        }
        Err(e) => return Err(e),
    };
    // What the take says about the domain's evolve home: that this
    // instance claimed it, or that every clone may still run evolve.
    if !opts.json
        && let Some(note) = take["note"].as_str()
    {
        crystalline_core::say_out!("{domain}: {note}");
    }
    let token = take["token"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("the lease answer carried no token"))?
        .to_string();
    let period = Duration::from_secs(renew_secs(take["renew_secs"].as_u64()));
    let started = time::now();
    let lease = Lease {
        client,
        lp,
        domain,
        token: &token,
    };
    // A run that could not share its work does not start, unless it was not going
    // to share anyway.
    if !args.no_share
        && let Some(refused) = take["share_refused"].as_str()
    {
        return lease
            .fail_and_err(&started, anyhow::anyhow!("{refused}"), stop.clone())
            .await;
    }

    let (log_path, log) = match open_log(args.log_dir.as_deref(), lp, domain, &started) {
        Ok(opened) => opened,
        Err(e) => return lease.fail_and_err(&started, e, stop.clone()).await,
    };
    let config = match client
        .mcp_config(domain, lp)
        .await
        .and_then(|c| PrivateConfig::write(&c))
    {
        Ok(config) => config,
        Err(e) => return lease.fail_and_err(&started, e, stop.clone()).await,
    };
    // A prompt that says the skills are loaded (the server hides the
    // `skills` tool) is made true here: the agent gets the skills this
    // binary ships, appended to its system prompt.
    let skills_file = if setup.skills_loaded() {
        match config.write_skills(&loaded_skills_text(lp)) {
            Ok(path) => Some(path),
            Err(e) => return lease.fail_and_err(&started, e, stop.clone()).await,
        }
    } else {
        None
    };
    if !opts.json {
        crystalline_core::say_out!(
            "Running the {lp} loop on {domain}. The stream goes to {}.",
            log_path.display()
        );
    }
    let run = ClaudeRun {
        program: claude.to_path_buf(),
        mcp_config: config.path.clone(),
        prompt: setup.prompt,
        disallowed_tools: setup.disallowed_tools,
        skills_file,
        max_turns: args.max_turns,
        model: args.model.clone(),
    };
    let renewer = keep_renewed(&lease, period);
    tokio::pin!(renewer);
    let (ended, seen) = run_agent(lp, &run, log, renewer.as_mut(), stop.clone()).await;
    drop(config);
    let renewing = !matches!(ended, Ended::LeaseLost(_));

    let summary = seen.last.as_deref().and_then(parse_run_summary);
    let (outcome, text, failure_kind) =
        judge(&ended, summary.as_ref(), args.max_items, seen.session);
    let done = summary.as_ref().map_or(0, |s| s.done);
    if let Some(said) = claude_said(outcome, &ended, seen.error.as_deref()) {
        eprintln!("{said}");
    }
    let mut used = seen.usage;
    let paid = usage::billing(|name| {
        std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
    });
    for model in &mut used {
        model.billing = paid;
    }
    let share_it = !args.no_share && matches!(ended, Ended::Exited(_));

    // The share and the record, with the lease kept fresh beside them until
    // the record answers.
    let finish = async {
        let (share, share_error) = if share_it {
            share_changes(&lease, &text, stop.clone()).await
        } else {
            (None, None)
        };
        // A refused share is in the recorded run, first so the summary's cap
        // never cuts it: on a server nobody reads this run's stderr. Anybody
        // who may run the loop reads this, so it is one plain sentence; the
        // reason and its fix are in `share_error` and on stderr for whoever
        // runs this command, and `crystalline doctor` names the fix for an admin.
        let recorded_summary = match &share_error {
            Some(_) => format!("{RUN_NOT_SHARED}\n\n{text}"),
            None => text.clone(),
        };
        let recorded_summary =
            with_reason(recorded_summary, outcome, &ended, seen.error.as_deref());
        let mut report = json!({
            "started_at": started.rfc3339(),
            "outcome": outcome,
            "done": done,
            "summary": recorded_summary,
        });
        if let Some(kind) = failure_kind {
            report["failure_kind"] = json!(kind);
        }
        if !used.is_empty() {
            report["usage"] = json!(used);
        }
        (
            share,
            share_error,
            lease.record(&report, stop.clone()).await,
        )
    };
    tokio::pin!(finish);
    let mut lost_at_end = None;
    let (share, share_error, record) = if renewing {
        tokio::select! {
            finished = &mut finish => finished,
            why = renewer.as_mut() => {
                eprintln!("The lease on {domain} was lost while the run ended: {why}");
                lost_at_end = Some(why);
                (&mut finish).await
            }
        }
    } else {
        finish.await
    };
    let lost = match &ended {
        Ended::LeaseLost(why) => Some(why.clone()),
        _ => lost_at_end,
    };
    let record = match (lost, record) {
        (_, Ok(record)) => record,
        (Some(why), Err(_)) => anyhow::bail!(
            "another run holds the lease on {domain} now, so this run was not recorded: {why}"
        ),
        (None, Err(e)) => anyhow::bail!(
            "the run on {domain} could not be recorded: {e:#}. Its lease goes stale by itself within 5 minutes."
        ),
    };
    let exit = exit_code(outcome);
    if opts.json {
        let answer = json!({
            "domain": domain,
            "loop": lp,
            "exit_code": exit,
            "log": log_path,
            "share": share,
            "share_error": share_error,
            "run": record["run"],
        });
        print_answer(format_args!("{answer}\n"))?;
    } else {
        if let Some(url) = share.as_ref().and_then(|s| s["url"].as_str()) {
            crystalline_core::say_out!("Shared the changes for review: {url}");
        }
        crystalline_core::say_out!(
            "Recorded the run on {domain}: {}, {done} done.",
            outcome.as_str()
        );
    }
    Ok(Ran::Exited(exit))
}

/// Share the run's changes as a pull request: the share's answer, or `None`
/// when it failed or a stop signal came first, and for a failure what to record
/// about it.
async fn share_changes(
    lease: &Lease<'_>,
    summary: &str,
    mut stop: watch::Receiver<bool>,
) -> (Option<Value>, Option<String>) {
    let share = lease.client.verb(
        "automation_share",
        lease.lp,
        json!({ "domain": lease.domain, "token": lease.token, "summary": summary }),
    );
    tokio::select! {
        answer = share => match answer {
            Ok(answer) => (Some(answer), None),
            Err(e) => {
                eprintln!("Sharing the run's changes failed: {e:#}");
                let remote = matches!(lease.client, AutomationClient::Remote(_));
                (None, Some(share_failure(lease.domain, &format!("{e:#}"), remote)))
            }
        },
        _ = stop.wait_for(|stopped| *stopped) => {
            eprintln!("Stopped before the run's changes were shared.");
            (None, None)
        }
    }
}

/// What a recorded run says about a share that failed, for everybody who may read
/// it. No command line and no setting: those are for an admin.
const RUN_NOT_SHARED: &str =
    "The changes of this run could not be shared and stay on this instance. An admin can see why.";

/// What the operator of a run reads about a share that failed: that the changes
/// stayed here, why, and the fix. Later runs do not pick these files up,
/// so the last sentence is the way they still reach the team.
///
/// A remote runner's token need not be an admin's, so it reads only the reason,
/// which the server already put in plain words.
fn share_failure(domain: &str, error: &str, remote: bool) -> String {
    if remote {
        return format!(
            "The run's changes were not shared and stay on the server: {error} An admin can share them once that is fixed."
        );
    }
    let mut text = format!("The run's changes were not shared and stay on this machine: {error}");
    if error.contains("personal GitHub identities") {
        text.push_str(
            " An admin can also set github.share_identity to instance, so the instance credential opens the proposals.",
        );
    }
    text.push_str(&format!(
        " Once that is fixed, share them with: crystalline origin share {domain}"
    ));
    text
}

/// What a run starts its agent with: the prompt and the tools it may never
/// call.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct RunPrompt {
    pub(super) prompt: String,
    /// Bare MCP tool names.
    pub(super) disallowed_tools: Vec<String>,
}

impl RunPrompt {
    /// Whether the prompt says the agent's skills are already loaded, so the
    /// run hands them over itself.
    pub(super) fn skills_loaded(&self) -> bool {
        self.prompt.contains(SKILLS_LOADED_LINE)
    }

    /// This binary's shipped prompt and its own list of forbidden tools.
    fn shipped(lp: Loop, domain: &str, max_items: u32) -> RunPrompt {
        RunPrompt {
            prompt: headless_prompt(lp, domain, max_items, false),
            disallowed_tools: HEADLESS_DISALLOWED_TOOLS
                .iter()
                .map(|t| t.to_string())
                .collect(),
        }
    }

    /// The prompt and the tools of an `automation_prompt` answer.
    pub(super) fn of_answer(answer: &Value) -> anyhow::Result<RunPrompt> {
        let prompt = answer["prompt"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("the prompt answer carried no prompt"))?
            .to_string();
        let disallowed_tools = answer["disallowed_tools"]
            .as_array()
            .and_then(|tools| {
                tools
                    .iter()
                    .map(|t| t.as_str().map(str::to_string))
                    .collect::<Option<Vec<String>>>()
            })
            .ok_or_else(|| anyhow::anyhow!("the prompt answer carried no list of tools"))?;
        Ok(RunPrompt {
            prompt,
            disallowed_tools,
        })
    }
}

/// `fut`'s output, or `None` when a stop comes first.
pub(super) async fn unless_stopped<F: std::future::Future>(
    fut: F,
    stop: &watch::Receiver<bool>,
) -> Option<F::Output> {
    let mut stopping = stop.clone();
    tokio::select! {
        out = fut => Some(out),
        _ = stopping.wait_for(|stopped| *stopped) => None,
    }
}

/// The prompt a run on `domain` starts its agent with and the tools it may
/// never call, as the server it talks to answers them (`automation_prompt`):
/// the server knows whether its MCP surface serves the `skills` tool the
/// prompt starts with, and which tools it forbids, also when it is newer
/// than this binary. Asked before the lease is taken, so a failure here
/// leaves no lease behind. See [`prompt_of`] for the answer.
pub(super) async fn run_prompt(
    lp: Loop,
    client: &AutomationClient,
    domain: &str,
    max_items: u32,
) -> anyhow::Result<RunPrompt> {
    let answer = client
        .verb(
            "automation_prompt",
            lp,
            json!({ "domain": domain, "max_items": max_items }),
        )
        .await;
    prompt_of(answer, lp, domain, max_items)
}

/// What a run starts with after `answer` to its `automation_prompt`: the
/// server's prompt and tools; this binary's shipped prompt and its own list
/// when the server does not know the verb (a server older than it, see
/// [`verb_unknown`]); and every other failure (a refusal of the caller's
/// rights, an unknown domain, a server or network error) as it is, so the
/// run ends before it takes a lease.
pub(super) fn prompt_of(
    answer: anyhow::Result<Value>,
    lp: Loop,
    domain: &str,
    max_items: u32,
) -> anyhow::Result<RunPrompt> {
    match answer {
        Ok(setup) => RunPrompt::of_answer(&setup),
        Err(e) if verb_unknown(&e) => {
            eprintln!(
                "{domain}: the server does not know automation_prompt yet ({e}); this run uses the shipped prompt."
            );
            Ok(RunPrompt::shipped(lp, domain, max_items))
        }
        Err(e) => Err(e),
    }
}

/// Whether `e` is a server's answer that it does not know
/// `automation_prompt`: an older local daemon's "unknown ctl command" or an
/// older remote server's refusal of a command it does not serve.
pub(super) fn verb_unknown(e: &anyhow::Error) -> bool {
    let text = e.to_string();
    text.starts_with("unknown ctl command 'automation_prompt'")
        || text
            == format!(
                "'automation_prompt' {}",
                crystalline_service::remote_ctl::NOT_REMOTE
            )
}

/// A take refusal that means "not now": a run is going, or the loop runs on
/// another instance.
pub(super) fn is_busy(e: &anyhow::Error) -> bool {
    let text = e.to_string();
    text == "already running" || text.starts_with("runs on ")
}

pub(super) fn renew_secs(server: Option<u64>) -> u64 {
    std::env::var(RENEW_SECS_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or(server)
        .unwrap_or(LEASE_RENEW_SECS)
        .max(1)
}

/// `call`, tried again after each of `waits` while it fails without a
/// refusal (a daemon that restarts, a network gap). A refusal is the other
/// side's answer and is returned at once.
pub(super) async fn with_retries<T, F, Fut>(waits: &[Duration], mut call: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    let mut waits = waits.iter();
    loop {
        match call().await {
            Ok(answer) => return Ok(answer),
            Err(e) if is_refusal(&e) => return Err(e),
            Err(e) => match waits.next() {
                Some(wait) => {
                    eprintln!("Recording the run failed, trying again: {e:#}");
                    tokio::time::sleep(*wait).await;
                }
                None => return Err(e),
            },
        }
    }
}

/// The outcome a run is recorded with, and its summary text.
///
/// `stopped_at_cap` when the summary's `done` reached the cap, `done` when
/// the agent exited 0 with a summary below it, `failed` otherwise: no
/// summary, an exit code that is not 0, a stop signal or a lost lease.
/// One exception: an agent that exited 0 without a summary, whose session
/// ended in success, that read its queue and wrote nothing ([`Session`])
/// looked and found nothing to do, so its run is `done` and what was due
/// is left for a person. A failed run whose session ended in success and
/// whose agent wrote without a summary is the deterministic kind: its text
/// starts with [`NO_SUMMARY_AFTER_WRITES`]. So is a run whose agent wrote
/// and then reached its turn limit and exited with any code: its text
/// starts with [`MAX_TURNS_AFTER_WRITES`]. A kill by a signal stays
/// transient. Two deterministic runs on the same items
/// hold the loop. Every other failure is transient. The third value is the
/// failure kind the run is recorded with, `None` for a run that did not
/// fail.
pub(super) fn judge(
    ended: &Ended,
    summary: Option<&RunSummary>,
    max_items: u32,
    session: Session,
) -> (RunOutcome, String, Option<FailureKind>) {
    let counts = summary.map(|s| {
        let mut text = format!(
            "Done: {}. Left for a person: {}. Errors: {}.",
            s.done, s.left, s.errors
        );
        if !s.text.is_empty() {
            text.push_str("\n\n");
            text.push_str(&s.text);
        }
        text
    });
    let why = match ended {
        Ended::Exited(Some(0)) => None,
        Ended::Exited(Some(c)) => Some(format!("The agent exited with code {c}.")),
        Ended::Exited(None) => Some("The agent was killed by a signal.".to_string()),
        Ended::Stopped => Some("The run was stopped by a signal.".to_string()),
        Ended::LeaseLost(_) => Some("Another run took the lease.".to_string()),
        Ended::Broken(e) => Some(format!("The agent could not run: {e}")),
    };
    let transient = |text: String| (RunOutcome::Failed, text, Some(FailureKind::Transient));
    match (why, summary, counts) {
        (None, Some(s), Some(text)) => {
            let outcome = if s.done >= u64::from(max_items) {
                RunOutcome::StoppedAtCap
            } else {
                RunOutcome::Done
            };
            (outcome, text, None)
        }
        // The turn limit cuts the same work at the same place on every try.
        (why, _, counts)
            if session.max_turns && session.wrote && matches!(ended, Ended::Exited(Some(_))) =>
        {
            let mut text = MAX_TURNS_AFTER_WRITES.to_string();
            for part in [why, counts].into_iter().flatten() {
                text.push_str("\n\n");
                text.push_str(&part);
            }
            (RunOutcome::Failed, text, Some(FailureKind::Deterministic))
        }
        (None, _, _) if !session.succeeded => transient(
            "The agent ended without a summary block, and its session did not end in success."
                .to_string(),
        ),
        (None, _, _) if session.wrote => (
            RunOutcome::Failed,
            NO_SUMMARY_AFTER_WRITES.to_string(),
            Some(FailureKind::Deterministic),
        ),
        (None, _, _) if !session.read_queue => transient(
            "The agent ended without a summary block and never read its queue.".to_string(),
        ),
        (None, _, _) => (
            RunOutcome::Done,
            "The agent read its queue, wrote nothing and ended without a summary block, so it found nothing to do."
                .to_string(),
            None,
        ),
        (Some(why), _, Some(text)) => transient(format!("{why}\n\n{text}")),
        (Some(why), _, None) => transient(why),
    }
}

/// The most of Claude Code's reason that goes into a run record.
const REASON_MAX_BYTES: usize = 300;

/// Whether `word` may name an account or be a key: an AWS address, a number
/// of [`ACCOUNT_NUMBER_DIGITS`] digits or more, or `sk-` at its start or
/// after a quote, a bracket, `=` or `:`.
fn is_private_word(word: &str) -> bool {
    has_aws_address(word)
        || digit_runs(word).any(|digits| digits >= ACCOUNT_NUMBER_DIGITS)
        || word.match_indices("sk-").any(|(at, _)| {
            at == 0 || word[..at].ends_with(['"', '\'', '`', '(', '[', '{', '<', '=', ':'])
        })
}

/// `line` with every private word ([`is_private_word`]) as `[hidden]`.
fn masked(line: &str) -> String {
    line.split_inclusive(char::is_whitespace)
        .map(|piece| {
            let word = piece.trim_end();
            if is_private_word(word) {
                format!("[hidden]{}", &piece[word.len()..])
            } else {
                piece.to_string()
            }
        })
        .collect()
}

/// The sentence that says why Claude Code failed, when the run failed and no
/// stop or lost lease of ours ended it: on one line, private words hidden,
/// cut to [`REASON_MAX_BYTES`].
fn claude_said(outcome: RunOutcome, ended: &Ended, error: Option<&str>) -> Option<String> {
    if outcome != RunOutcome::Failed || matches!(ended, Ended::Stopped | Ended::LeaseLost(_)) {
        return None;
    }
    let line = error?.replace("\r\n", " ").replace(['\r', '\n'], " ");
    // Masked before the cut, which could leave half of a word readable.
    let line = masked(line.trim());
    let reason = cap_summary(&line, REASON_MAX_BYTES);
    (!reason.is_empty()).then(|| format!("Claude Code said: {reason}"))
}

/// `text` with [`claude_said`] after it. `text` is cut where the server's cap
/// on the summary would otherwise cut the reason off.
fn with_reason(text: String, outcome: RunOutcome, ended: &Ended, error: Option<&str>) -> String {
    let Some(said) = claude_said(outcome, ended, error) else {
        return text;
    };
    let said = format!("\n\n{said}");
    format!(
        "{}{said}",
        cap_summary(&text, SUMMARY_MAX_BYTES - said.len())
    )
}

/// The lease a run holds.
pub(super) struct Lease<'a> {
    client: &'a AutomationClient,
    lp: Loop,
    domain: &'a str,
    token: &'a str,
}

impl Lease<'_> {
    async fn renew(&self) -> anyhow::Result<Value> {
        self.client
            .verb(
                "automation_lease_renew",
                self.lp,
                json!({ "domain": self.domain, "token": self.token }),
            )
            .await
    }

    /// One record call, bounded by `limit`.
    async fn record_once(&self, report: &Value, limit: Duration) -> anyhow::Result<Value> {
        let call = self.client.verb(
            "automation_run_record",
            self.lp,
            json!({ "domain": self.domain, "token": self.token, "report": report }),
        );
        match tokio::time::timeout(limit, call).await {
            Ok(answer) => answer,
            Err(_) => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the record took too long",
            )
            .into()),
        }
    }

    /// Record the run (which releases the lease), each try bounded by
    /// [`RECORD_LIMIT`] and tried again after each of [`RECORD_WAITS`].
    /// Once a stop is seen, before or during that, the record gets
    /// [`STOPPED_RECORD_BUDGET`] in all instead.
    async fn record(
        &self,
        report: &Value,
        mut stop: watch::Receiver<bool>,
    ) -> anyhow::Result<Value> {
        if !*stop.borrow() {
            let tries = with_retries(&RECORD_WAITS, || self.record_once(report, RECORD_LIMIT));
            tokio::select! {
                answer = tries => return answer,
                _ = stop.wait_for(|stopped| *stopped) => {}
            }
        }
        self.record_stopped(report).await
    }

    /// The record after a stop: one try of [`STOPPED_RECORD_TRY`], and one
    /// more with what is left of [`STOPPED_RECORD_BUDGET`] when the first
    /// did not reach the other side.
    async fn record_stopped(&self, report: &Value) -> anyhow::Result<Value> {
        let deadline = tokio::time::Instant::now() + STOPPED_RECORD_BUDGET;
        match self.record_once(report, STOPPED_RECORD_TRY).await {
            Ok(answer) => Ok(answer),
            Err(e) if is_refusal(&e) => Err(e),
            Err(e) => {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    return Err(e);
                }
                eprintln!("Recording the run failed, trying once more before stopping: {e:#}");
                self.record_once(report, left).await
            }
        }
    }

    /// Record a failed run (which releases the lease), then return `e`.
    async fn fail_and_err<T>(
        &self,
        started: &time::Stamp,
        e: anyhow::Error,
        stop: watch::Receiver<bool>,
    ) -> anyhow::Result<T> {
        let report = json!({
            "started_at": started.rfc3339(),
            "outcome": RunOutcome::Failed,
            "done": 0,
            "summary": format!("The run could not start: {e:#}"),
            "failure_kind": FailureKind::Transient,
        });
        if let Err(record) = self.record(&report, stop).await {
            eprintln!("Recording the failed run failed too: {record:#}");
        }
        Err(e)
    }
}

/// Renew the lease every `period`, until a renew is refused: then it ends
/// with the refusal. A renew that fails to reach the other side, or takes
/// longer than [`RENEW_LIMIT`], is tried again on the next tick.
async fn keep_renewed(lease: &Lease<'_>, period: Duration) -> String {
    loop {
        tokio::time::sleep(period).await;
        match tokio::time::timeout(RENEW_LIMIT, lease.renew()).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) if is_refusal(&e) => return e.to_string(),
            Ok(Err(e)) => eprintln!("Renewing the lease failed, trying again: {e:#}"),
            Err(_) => eprintln!("Renewing the lease took too long, trying again."),
        }
    }
}

/// The domain name as it may stand in a file name: letters and digits of
/// any script, `-` and `_`; anything else, a `.` and every path separator
/// among them, becomes `-`.
fn file_safe(domain: &str) -> String {
    domain
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Create `<log_dir>/<loop>-<domain>-<started>.jsonl`, readable by this
/// user only, the folder made if needed. Only the newest [`LOGS_KEPT`] logs
/// of this loop and domain are kept.
pub(super) fn open_log(
    log_dir: Option<&Path>,
    lp: Loop,
    domain: &str,
    started: &time::Stamp,
) -> anyhow::Result<(PathBuf, std::fs::File)> {
    let dir = match log_dir {
        Some(dir) => dir.to_path_buf(),
        None => crystalline_core::config::state_dir()?.join("runs"),
    };
    // Inside an app package a new log under AppData would land in the
    // package's private copy: refused like every other write there.
    crystalline_core::config::check_write(&dir)?;
    std::fs::create_dir_all(&dir)?;
    let prefix = format!("{lp}-{}-", file_safe(domain));
    let path = dir.join(format!("{prefix}{}.jsonl", started.compact_millis_z()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    prune_logs(&dir, &prefix);
    Ok((path, file))
}

/// Remove all but the newest [`LOGS_KEPT`] logs named `<prefix><time>.jsonl`.
/// The time has no `-`, so another domain whose name starts the same way is
/// never counted.
fn prune_logs(dir: &Path, prefix: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut ours: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| {
            name.strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(".jsonl"))
                .is_some_and(|time| {
                    time.starts_with(|c: char| c.is_ascii_digit()) && !time.contains('-')
                })
        })
        .collect();
    ours.sort();
    let extra = ours.len().saturating_sub(LOGS_KEPT);
    for name in &ours[..extra] {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// The text of the session's final answer: the `result` event's `result`,
/// else the last assistant message's text; whether the agent called a tool
/// that writes, which Crystalline tools it called, and what the run used.
#[derive(Default)]
pub(super) struct Scan {
    result: Option<String>,
    assistant: Option<String>,
    wrote: bool,
    /// The session's `result` event said success.
    succeeded: bool,
    /// The session's `result` event said the agent reached its turn limit.
    max_turns: bool,
    /// The Crystalline tools the agent called, without their prefix.
    called: std::collections::BTreeSet<String>,
    /// What the last `result` event that names any usage says the run used.
    usage: Vec<ModelUsage>,
    /// Why the last `result` event says the session failed
    /// ([`error_of_result`]).
    error: Option<String>,
}

/// What a run's stream shows about the agent's session, for [`judge`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Session {
    /// The session's `result` event said success.
    succeeded: bool,
    /// The agent called a tool that may write.
    wrote: bool,
    /// The agent called its loop's queue tool ([`queue_tool`]).
    read_queue: bool,
    /// The session ended at its turn limit (`error_max_turns`).
    max_turns: bool,
}

/// What [`run_agent`] read from the agent's stream.
#[derive(Default)]
struct Seen {
    /// The text of the final answer.
    last: Option<String>,
    session: Session,
    /// What the run used, per model, still without `billing`. Empty when the
    /// stream named none.
    usage: Vec<ModelUsage>,
    /// The reason Claude Code gave for a session that failed.
    error: Option<String>,
}

/// The Crystalline tool that hands the `lp` loop its queue.
fn queue_tool(lp: Loop) -> &'static str {
    match lp {
        Loop::Reflect => "reflect",
        Loop::Evolve => "evolve_engrams",
    }
}

/// The name of a Crystalline tool without its prefix, or `None` for a
/// harness tool.
fn crystalline_tool(name: &str) -> Option<&str> {
    name.strip_prefix(MCP_TOOL_PREFIX)?.strip_prefix("__")
}

/// The harness tools that can change a file or run a command.
const WRITING_HARNESS_TOOLS: &[&str] = &["Bash", "Edit", "MultiEdit", "Write", "NotebookEdit"];

/// Whether a call of the tool `name` may write: a Crystalline tool that is
/// not in [`HEADLESS_READ_TOOLS`](crystalline_core::automation::HEADLESS_READ_TOOLS),
/// or a harness tool that edits files or runs a command.
fn writes(name: &str) -> bool {
    match crystalline_tool(name) {
        Some(tool) => !crystalline_core::automation::HEADLESS_READ_TOOLS.contains(&tool),
        None => WRITING_HARNESS_TOOLS.contains(&name),
    }
}

/// Why a `result` event says the session failed, in Claude Code's words. An
/// API error, a plan limit among them, has `subtype: "success"`, `is_error`
/// and its message in `result`; every other error has a list in `errors`.
/// `None` for a success and for the turn limit, which [`judge`] names itself.
fn error_of_result(event: &Value) -> Option<String> {
    let message = match event["subtype"].as_str() {
        Some("success") if event["is_error"] == true => &event["result"],
        Some("success" | "error_max_turns") => return None,
        _ => &event["errors"][0],
    };
    message.as_str().map(str::to_string)
}

impl Scan {
    pub(super) fn read(&mut self, line: &str) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match event["type"].as_str() {
            Some("result") => {
                self.succeeded = event["subtype"] == "success" && event["is_error"] == false;
                self.max_turns = event["subtype"] == "error_max_turns";
                self.error = error_of_result(&event);
                // Each result holds the running total of the session, and the
                // last one after a crash may hold zeros.
                let used = usage::of_result(&event);
                if !used.is_empty() {
                    self.usage = used;
                }
                if let Some(text) = event["result"].as_str() {
                    self.result = Some(text.to_string());
                }
            }
            Some("assistant") => {
                let blocks = event["message"]["content"].as_array();
                for name in blocks
                    .into_iter()
                    .flatten()
                    .filter(|b| b["type"] == "tool_use")
                    .filter_map(|b| b["name"].as_str())
                {
                    self.wrote |= writes(name);
                    if let Some(tool) = crystalline_tool(name) {
                        self.called.insert(tool.to_string());
                    }
                }
                let text: Vec<&str> = event["message"]["content"]
                    .as_array()
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter(|b| b["type"] == "text")
                            .filter_map(|b| b["text"].as_str())
                            .collect()
                    })
                    .unwrap_or_default();
                if !text.is_empty() {
                    self.assistant = Some(text.join("\n"));
                }
            }
            _ => {}
        }
    }

    /// What the stream showed about the session of an agent of the `lp`
    /// loop. A session that did not end in success (an API error also exits
    /// 0) may have done anything.
    pub(super) fn session(&self, lp: Loop) -> Session {
        Session {
            succeeded: self.succeeded,
            wrote: self.wrote,
            read_queue: self.called.contains(queue_tool(lp)),
            max_turns: self.max_turns,
        }
    }

    pub(super) fn last(self) -> Option<String> {
        self.result.or(self.assistant)
    }
}

/// A Crystalline credential the agent never needs: the bearer travels in
/// the private MCP config, and the agent's own `crystalline mcp` reaches the
/// daemon over its socket.
pub(super) fn is_credential_var(name: &str) -> bool {
    name.starts_with("CRYSTALLINE_")
        && ["TOKEN", "SECRET", "PASSWORD"]
            .iter()
            .any(|word| name.contains(word))
}

/// Run the agent of the `lp` loop to its end, writing its stream to `log`,
/// while `renewer` keeps the lease. Returns how it ended and what its stream
/// showed.
async fn run_agent<R>(
    lp: Loop,
    run: &ClaudeRun,
    log: std::fs::File,
    mut renewer: std::pin::Pin<&mut R>,
    mut stop: watch::Receiver<bool>,
) -> (Ended, Seen)
where
    R: std::future::Future<Output = String>,
{
    if *stop.borrow() {
        return (Ended::Stopped, Seen::default());
    }
    let mut command = tokio::process::Command::from(claude_command(run));
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_credential_var) {
            command.env_remove(name);
        }
    }
    #[cfg(unix)]
    command.process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return (Ended::Broken(e.to_string()), Seen::default()),
    };
    let scan = Arc::new(Mutex::new(Scan::default()));
    let reader = child.stdout.take().map(|stdout| {
        let scan = scan.clone();
        tokio::spawn(async move {
            let mut log = std::io::BufWriter::new(log);
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = writeln!(log, "{line}");
                scan.lock().unwrap().read(&line);
            }
            let _ = log.flush();
        })
    });

    let ended = tokio::select! {
        status = child.wait() => match status {
            Ok(status) => Ended::Exited(status.code()),
            Err(e) => Ended::Broken(e.to_string()),
        },
        _ = stop.wait_for(|stopped| *stopped) => {
            stop_child(&mut child).await;
            Ended::Stopped
        }
        why = renewer.as_mut() => {
            eprintln!("The lease was lost: {why}. Stopping the agent.");
            stop_child(&mut child).await;
            Ended::LeaseLost(why)
        }
    };
    // What is left of the stream after the agent ended. A process it left
    // behind may hold the pipe open, so the wait is bounded.
    if let Some(reader) = reader {
        let abort = reader.abort_handle();
        if tokio::time::timeout(STOP_GRACE, reader).await.is_err() {
            abort.abort();
        }
    }
    let mut scan = std::mem::take(&mut *scan.lock().unwrap());
    let seen = Seen {
        session: scan.session(lp),
        usage: std::mem::take(&mut scan.usage),
        error: scan.error.take(),
        last: scan.last(),
    };
    (ended, seen)
}

/// Stop the agent and everything it started: SIGTERM to its process group,
/// then SIGKILL after [`STOP_GRACE`].
async fn stop_child(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
        // SAFETY: kill(2) with a negative pid signals that process group;
        // the group is the child's own (`process_group(0)`).
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
        if tokio::time::timeout(STOP_GRACE, child.wait()).await.is_ok() {
            // SAFETY: as above; whatever the agent left in its group goes too.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
            return;
        }
        // SAFETY: as above.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

/// [`token_warning`] for a process that asks every minute: at most one line
/// a day.
#[derive(Default)]
pub(super) struct DailyTokenWarning {
    said: Option<Instant>,
}

impl DailyTokenWarning {
    /// The line to print for `answer` at `now`, when one is due.
    pub(super) fn line(&mut self, answer: &Value, now: Instant) -> Option<String> {
        const DAY: Duration = Duration::from_secs(24 * 60 * 60);
        if self
            .said
            .is_some_and(|said| now.saturating_duration_since(said) < DAY)
        {
            return None;
        }
        let line = token_warning(answer)?;
        self.said = Some(now);
        Some(line)
    }
}

/// Poll every `interval` seconds and run each due domain, until a stop
/// signal. An error is printed and the next poll tries again, so a daemon
/// restart or a network gap does not end a sidecar.
pub(super) async fn watch_loop(
    lp: Loop,
    client: &AutomationClient,
    domains: &[String],
    interval: u64,
    claude: &Path,
    opts: &RunOptions,
    mut stop: watch::Receiver<bool>,
) {
    let mut token = DailyTokenWarning::default();
    loop {
        if *stop.borrow() {
            return;
        }
        let status = tokio::select! {
            status = client.status(lp, domains, false, true) => status,
            _ = stop.wait_for(|stopped| *stopped) => return,
        };
        match status {
            Ok(answer) => {
                if let Some(line) = token.line(&answer, Instant::now()) {
                    eprintln!("{line}");
                }
                let due: Vec<String> = domains_of(&answer)
                    .iter()
                    .filter(|d| d["due"] == true)
                    .filter_map(|d| d["domain"].as_str().map(str::to_string))
                    .collect();
                for domain in due {
                    if *stop.borrow() {
                        return;
                    }
                    if let Err(e) = run_one(lp, client, &domain, claude, opts, &stop).await {
                        eprintln!("Error: {e:#}");
                    }
                }
            }
            Err(e) => eprintln!("Error: {e:#}"),
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
            _ = stop.wait_for(|stopped| *stopped) => return,
        }
    }
}

/// A flag that turns true on SIGTERM or Ctrl-C. Only `run` and `watch` set
/// it up: once installed, the signals no longer end the process by
/// themselves.
pub(super) fn stop_signal() -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let Ok(mut term) = signal(SignalKind::terminate()) else {
                return;
            };
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = tx.send(true);
    });
    rx
}

#[cfg(test)]
mod reverie_drift;

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool the server forbids and this binary does not know yet still
    /// reaches the agent's `--disallowedTools`.
    #[test]
    fn the_servers_forbidden_tools_reach_the_argv() {
        let mut tools: Vec<String> = HEADLESS_DISALLOWED_TOOLS
            .iter()
            .map(|t| t.to_string())
            .collect();
        tools.push("newly_forbidden".to_string());
        let answer = json!({
            "prompt": "the server's prompt",
            "disallowed_tools": tools,
            "version": "9.9.9",
            "checksum": "sha256:00",
        });
        let setup = RunPrompt::of_answer(&answer).unwrap();
        assert_eq!(setup.disallowed_tools, tools);
        let run = ClaudeRun {
            program: PathBuf::from("claude"),
            mcp_config: PathBuf::from("mcp.json"),
            prompt: setup.prompt,
            disallowed_tools: setup.disallowed_tools,
            skills_file: None,
            max_turns: 60,
            model: None,
        };
        let args = claude_args(&run);
        let at = args.iter().position(|a| a == "--disallowedTools").unwrap();
        assert!(
            args[at + 1].ends_with(",mcp__crystalline__newly_forbidden"),
            "{args:?}"
        );
        assert_eq!(args.last().unwrap(), "the server's prompt");
    }

    #[test]
    fn a_prompt_answer_without_its_parts_is_an_error() {
        for answer in [
            json!({ "disallowed_tools": [] }),
            json!({ "prompt": "p" }),
            json!({ "prompt": "p", "disallowed_tools": [1] }),
        ] {
            assert!(RunPrompt::of_answer(&answer).is_err(), "{answer}");
        }
    }

    /// An older server that does not know the verb, locally or remotely:
    /// the run falls back to this binary's shipped prompt and its own list.
    #[test]
    fn an_unknown_verb_falls_back_to_the_shipped_prompt_and_this_binarys_tools() {
        for refusal in [
            anyhow::Error::msg(
                "unknown ctl command 'automation_prompt'; expected status, sessions, holder",
            ),
            anyhow::Error::new(RemoteFailure::Refused(
                "'automation_prompt' is not available over a remote connection".to_string(),
            )),
        ] {
            let text = refusal.to_string();
            let shipped = prompt_of(Err(refusal), Loop::Evolve, "kb", 7).unwrap();
            assert_eq!(
                shipped.prompt,
                headless_prompt(Loop::Evolve, "kb", 7, false),
                "{text}"
            );
            assert_eq!(
                shipped.disallowed_tools, HEADLESS_DISALLOWED_TOOLS,
                "{text}"
            );
        }
    }

    /// Every other failure ends the run with its own error, before a take.
    #[test]
    fn a_refused_prompt_is_an_error_and_no_fallback() {
        for refusal in [
            anyhow::Error::new(RemoteFailure::Refused(
                "you may not write to 'kb', so you may not run its evolve loop".to_string(),
            )),
            anyhow::Error::new(RemoteFailure::Invalid(
                "max_items must be a whole number from 0 to 4294967295".to_string(),
            )),
            anyhow::Error::msg("unknown domain 'kb'"),
            anyhow::Error::msg("unknown ctl command 'automation_status'; expected status"),
            anyhow::Error::new(std::io::Error::other("connection reset")),
        ] {
            let text = refusal.to_string();
            let err = prompt_of(Err(refusal), Loop::Evolve, "kb", 7).unwrap_err();
            assert_eq!(err.to_string(), text);
        }
    }

    /// A stop that comes first ends the wait for the server; without one
    /// the answer comes through.
    #[tokio::test]
    async fn a_stop_ends_the_wait_for_the_server() {
        let (tx, rx) = watch::channel(false);
        assert_eq!(unless_stopped(async { 1 }, &rx).await, Some(1));
        tx.send(true).unwrap();
        let never = std::future::pending::<u8>();
        assert_eq!(unless_stopped(never, &rx).await, None);
    }

    #[test]
    fn a_refused_share_names_why_and_the_way_out() {
        let text = share_failure(
            "kb",
            "This instance shares with personal GitHub identities through its GitHub App.",
            false,
        );
        assert!(text.contains("not shared"), "{text}");
        assert!(text.contains("through its GitHub App"), "{text}");
        assert!(text.contains("github.share_identity to instance"), "{text}");
        assert!(text.ends_with("crystalline origin share kb"), "{text}");
        let other = share_failure("kb", "GitHub could not be reached", false);
        assert!(!other.contains("github.share_identity"), "{other}");
        let remote = share_failure(
            "kb",
            "This instance shares with personal GitHub identities through its GitHub App.",
            true,
        );
        assert!(!remote.contains("github.share_identity"), "{remote}");
        assert!(!remote.contains("crystalline "), "{remote}");
    }

    fn summary(done: u64) -> RunSummary {
        RunSummary {
            done,
            left: 1,
            errors: 0,
            text: "One thread waits.".to_string(),
        }
    }

    /// A session that ended in success.
    fn session(wrote: bool, read_queue: bool) -> Session {
        Session {
            succeeded: true,
            wrote,
            read_queue,
            max_turns: false,
        }
    }

    #[test]
    fn the_outcome_follows_the_exit_the_summary_and_the_cap() {
        let ok = Ended::Exited(Some(0));
        let wrote = session(true, true);
        let (o, text, _) = judge(&ok, Some(&summary(3)), 20, wrote);
        assert_eq!(o, RunOutcome::Done);
        assert_eq!(
            text,
            "Done: 3. Left for a person: 1. Errors: 0.\n\nOne thread waits."
        );
        assert_eq!(
            judge(&ok, Some(&summary(20)), 20, wrote).0,
            RunOutcome::StoppedAtCap
        );
        let (o, text, _) = judge(&Ended::Exited(Some(3)), Some(&summary(1)), 20, wrote);
        assert_eq!(o, RunOutcome::Failed);
        assert!(text.starts_with("The agent exited with code 3."), "{text}");
        assert_eq!(
            judge(&Ended::Stopped, Some(&summary(1)), 20, Session::default()).0,
            RunOutcome::Failed
        );
        assert_eq!(
            judge(&Ended::Exited(None), None, 20, Session::default()).0,
            RunOutcome::Failed
        );
    }

    /// An agent that exits 0 without a summary, read its queue and wrote
    /// nothing looked and found nothing to do: `done`, so what was due is
    /// left for a person. One that never read its queue (its MCP server did
    /// not connect, or it only answered in prose) did not look, and stays
    /// `failed`; so does one that wrote, the deterministic kind.
    #[test]
    fn no_summary_is_done_only_when_the_agent_read_its_queue_and_wrote_nothing() {
        let ok = Ended::Exited(Some(0));
        let (o, text, _) = judge(&ok, None, 20, session(false, true));
        assert_eq!(o, RunOutcome::Done);
        assert!(text.contains("without a summary block"), "{text}");
        assert!(text.contains("wrote nothing"), "{text}");

        let (o, text, _) = judge(&ok, None, 20, session(false, false));
        assert_eq!(o, RunOutcome::Failed, "never read its queue");
        assert!(text.contains("never read its queue"), "{text}");
        assert!(
            !text.starts_with(NO_SUMMARY_AFTER_WRITES),
            "transient: {text}"
        );

        for read_queue in [false, true] {
            let (o, text, _) = judge(&ok, None, 20, session(true, read_queue));
            assert_eq!(o, RunOutcome::Failed);
            assert!(
                text.starts_with(NO_SUMMARY_AFTER_WRITES),
                "deterministic: {text}"
            );
        }
        // Not for an agent that did not exit 0, or whose session broke.
        assert_eq!(
            judge(&Ended::Exited(Some(1)), None, 20, session(false, true)).0,
            RunOutcome::Failed
        );
        let broke = Session {
            succeeded: false,
            wrote: false,
            read_queue: true,
            max_turns: false,
        };
        let (o, text, _) = judge(&ok, None, 20, broke);
        assert_eq!(o, RunOutcome::Failed);
        assert!(
            !text.starts_with(NO_SUMMARY_AFTER_WRITES),
            "transient: {text}"
        );
    }

    /// Only a failure whose session ended in success and whose agent wrote
    /// without a summary is the deterministic kind that counts toward a
    /// hold. An error session, an exit code, a kill, a stop and a lost lease
    /// are transient, whatever the agent wrote.
    #[test]
    fn only_a_write_without_a_summary_in_a_sound_session_is_deterministic() {
        let wrote = session(true, true);
        let broke = Session {
            succeeded: false,
            wrote: true,
            read_queue: true,
            max_turns: false,
        };
        let deterministic = |ended: &Ended, s: Session| {
            let (o, text, kind) = judge(ended, None, 20, s);
            assert_eq!(o, RunOutcome::Failed);
            assert_eq!(
                text.starts_with(NO_SUMMARY_AFTER_WRITES),
                kind == Some(FailureKind::Deterministic),
                "{text}"
            );
            assert!(kind.is_some(), "a failed run names its kind");
            kind == Some(FailureKind::Deterministic)
        };
        assert!(deterministic(&Ended::Exited(Some(0)), wrote));
        assert!(!deterministic(&Ended::Exited(Some(0)), broke));
        for (i, ended) in [
            Ended::Exited(Some(1)),
            Ended::Exited(None),
            Ended::Stopped,
            Ended::LeaseLost("taken".to_string()),
            Ended::Broken("no claude".to_string()),
        ]
        .iter()
        .enumerate()
        {
            assert!(!deterministic(ended, wrote), "case {i}");
        }
    }

    /// An agent that wrote and then reached its turn limit fails the same
    /// way on every try: deterministic, whatever code it exited with. A kill
    /// by a signal stays transient. One that
    /// reached the limit without writing is transient, and a run that did
    /// not fail has no kind.
    #[test]
    fn the_turn_limit_after_writes_is_deterministic() {
        let at_limit = |wrote: bool| Session {
            succeeded: false,
            wrote,
            read_queue: true,
            max_turns: true,
        };
        for ended in [Ended::Exited(Some(0)), Ended::Exited(Some(1))] {
            let (o, text, kind) = judge(&ended, None, 20, at_limit(true));
            assert_eq!(o, RunOutcome::Failed);
            assert_eq!(kind, Some(FailureKind::Deterministic), "{text}");
            assert!(text.starts_with(MAX_TURNS_AFTER_WRITES), "{text}");
            let (_, _, kind) = judge(&ended, None, 20, at_limit(false));
            assert_eq!(kind, Some(FailureKind::Transient));
        }
        let (_, _, kind) = judge(&Ended::Stopped, None, 20, at_limit(true));
        assert_eq!(kind, Some(FailureKind::Transient), "a stop is no limit");
        let (_, text, kind) = judge(&Ended::Exited(None), None, 20, at_limit(true));
        assert_eq!(kind, Some(FailureKind::Transient), "a kill is no limit");
        assert!(!text.starts_with(MAX_TURNS_AFTER_WRITES), "{text}");
        let (o, _, kind) = judge(
            &Ended::Exited(Some(0)),
            Some(&summary(1)),
            20,
            session(true, true),
        );
        assert_eq!((o, kind), (RunOutcome::Done, None));

        let mut scan = Scan::default();
        scan.read(r#"{"type":"result","subtype":"error_max_turns","is_error":true}"#);
        let s = scan.session(Loop::Evolve);
        assert!(s.max_turns && !s.succeeded);
    }

    #[test]
    fn a_write_shaped_tool_call_is_a_write_and_a_read_is_not() {
        let call = |name: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"{name}","input":{{}}}}]}}}}"#
            )
        };
        let success = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok"}"#;
        let wrote = |scan: &Scan| scan.session(Loop::Evolve).wrote;
        let mut scan = Scan::default();
        scan.read(success);
        for read in [
            "mcp__crystalline__skills",
            "mcp__crystalline__reflect",
            "mcp__crystalline__read_reflection",
            "mcp__crystalline__search_engrams",
            "mcp__crystalline__evolve_engrams",
            "Read",
            "Grep",
            "TodoWrite",
        ] {
            scan.read(&call(read));
        }
        assert!(!wrote(&scan), "reads are no writes");
        for write in [
            "mcp__crystalline__discuss",
            "mcp__crystalline__write_engram",
            "mcp__crystalline__a_tool_added_later",
            "Bash",
            "Edit",
        ] {
            let mut scan = Scan::default();
            scan.read(&call(write));
            scan.read(success);
            assert!(wrote(&scan), "{write} is a write");
        }
        // A session that did not end in success.
        let mut scan = Scan::default();
        assert!(!scan.session(Loop::Evolve).succeeded, "no result event");
        scan.read(r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error"}"#);
        assert!(!scan.session(Loop::Evolve).succeeded, "an error result");
        scan.read(success);
        assert!(scan.session(Loop::Evolve).succeeded);
    }

    /// The queue tool of each loop, under the prefix of the MCP server;
    /// the other loop's tool, a harness tool or prose is no read of it.
    #[test]
    fn a_queue_read_is_a_call_of_the_loops_queue_tool() {
        let call = |name: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"{name}","input":{{}}}}]}}}}"#
            )
        };
        let mut scan = Scan::default();
        scan.read(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"All fine."}]}}"#,
        );
        scan.read(&call("Read"));
        scan.read(&call("reflect"));
        assert!(!scan.session(Loop::Reflect).read_queue);
        assert!(!scan.session(Loop::Evolve).read_queue);
        scan.read(&call(&format!("{MCP_TOOL_PREFIX}__reflect")));
        assert!(scan.session(Loop::Reflect).read_queue);
        assert!(!scan.session(Loop::Evolve).read_queue);
        scan.read(&call(&format!("{MCP_TOOL_PREFIX}__evolve_engrams")));
        assert!(scan.session(Loop::Evolve).read_queue);
    }

    /// A `result` event of a session that used `input` tokens so far.
    fn result_with_input(subtype: &str, input: u64) -> String {
        json!({
            "type": "result", "subtype": subtype, "is_error": subtype != "success",
            "modelUsage": { "claude-haiku-5-5": { "inputTokens": input } },
        })
        .to_string()
    }

    /// The input tokens of each entry a scan read.
    fn inputs(scan: &Scan) -> Vec<Option<u64>> {
        scan.usage.iter().map(|u| u.input).collect()
    }

    /// Each result holds the running total; the last one after a crash may
    /// hold zeros.
    #[test]
    fn the_last_usage_that_says_something_counts() {
        let mut scan = Scan::default();
        scan.read(&result_with_input("success", 100));
        assert_eq!(inputs(&scan), [Some(100)]);
        scan.read(&result_with_input("success", 250));
        assert_eq!(inputs(&scan), [Some(250)]);
        scan.read(&result_with_input("success", 0));
        scan.read(r#"{"type":"result","subtype":"success","is_error":false}"#);
        assert_eq!(inputs(&scan), [Some(250)]);
    }

    #[test]
    fn an_error_result_has_usage_too() {
        let mut scan = Scan::default();
        scan.read(&result_with_input("error_max_turns", 100));
        assert_eq!(inputs(&scan), [Some(100)]);
    }

    #[test]
    fn a_stream_without_a_result_has_no_usage() {
        let mut scan = Scan::default();
        scan.read(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"a"}],"usage":{"input_tokens":5}}}"#,
        );
        assert_eq!(scan.usage, []);
    }

    #[test]
    fn the_final_answer_is_the_result_else_the_last_assistant_text() {
        let mut scan = Scan::default();
        scan.read(r#"{"type":"system","subtype":"init"}"#);
        scan.read(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"first"}]}}"#);
        scan.read(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"x"}]}}"#);
        scan.read("not json");
        assert_eq!(std::mem::take(&mut scan).last().as_deref(), Some("first"));
        scan.read(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"a"}]}}"#);
        scan.read(r#"{"type":"result","result":"the end","is_error":false}"#);
        assert_eq!(scan.last().as_deref(), Some("the end"));
    }

    #[test]
    fn an_error_result_gives_its_reason() {
        let limit = r#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your session limit · resets 3:45pm"}"#;
        let success = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok"}"#;
        let reason = |line: &str| {
            let mut scan = Scan::default();
            scan.read(line);
            scan.error
        };
        assert_eq!(
            reason(limit).as_deref(),
            Some("You've hit your session limit · resets 3:45pm")
        );
        assert_eq!(
            reason(
                r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["a","b"]}"#
            )
            .as_deref(),
            Some("a")
        );
        assert_eq!(
            reason(
                r#"{"type":"result","subtype":"error_max_turns","is_error":true,"errors":["a"]}"#
            ),
            None,
            "the turn limit has its own text"
        );
        assert_eq!(reason(success), None);
        let mut scan = Scan::default();
        scan.read(limit);
        scan.read(success);
        assert_eq!(scan.error, None, "a later success clears it");
    }

    #[test]
    fn the_reason_stands_after_the_failure() {
        let exited = Ended::Exited(Some(1));
        let said = |outcome, ended: &Ended, error| {
            with_reason(
                "The agent exited with code 1.".into(),
                outcome,
                ended,
                error,
            )
        };
        let plain = "The agent exited with code 1.";
        let limit = Some("You've hit your session limit");
        assert_eq!(
            said(RunOutcome::Failed, &exited, limit),
            "The agent exited with code 1.\n\nClaude Code said: You've hit your session limit"
        );
        assert_eq!(said(RunOutcome::Done, &exited, limit), plain);
        assert_eq!(said(RunOutcome::Failed, &Ended::Stopped, limit), plain);
        let lost = Ended::LeaseLost("gone".into());
        assert_eq!(said(RunOutcome::Failed, &lost, limit), plain);
        assert_eq!(said(RunOutcome::Failed, &exited, None), plain);
        assert_eq!(said(RunOutcome::Failed, &exited, Some(" \n")), plain);

        // One line, at most 300 bytes, cut between two characters.
        assert_eq!(
            said(RunOutcome::Failed, &exited, Some("a\r\nb\nc\rd")),
            format!("{plain}\n\nClaude Code said: a b c d")
        );
        let long = format!("a{}", "·".repeat(500));
        assert_eq!(long.len(), 1001);
        assert_eq!(
            said(RunOutcome::Failed, &exited, Some(&long)),
            format!("{plain}\n\nClaude Code said: a{}", "·".repeat(149))
        );
    }

    #[test]
    fn a_long_text_does_not_push_the_reason_past_the_cap() {
        let text = with_reason(
            "x".repeat(SUMMARY_MAX_BYTES),
            RunOutcome::Failed,
            &Ended::Exited(Some(1)),
            Some("You've hit your session limit"),
        );
        assert_eq!(text.len(), SUMMARY_MAX_BYTES);
        assert!(text.ends_with("x\n\nClaude Code said: You've hit your session limit"));
    }

    #[test]
    fn the_reason_hides_account_numbers_and_keys() {
        let said = |error: &str| {
            let text = with_reason(
                "x".to_string(),
                RunOutcome::Failed,
                &Ended::Exited(Some(1)),
                Some(error),
            );
            text.strip_prefix("x\n\nClaude Code said: ")
                .unwrap()
                .to_string()
        };
        assert_eq!(
            said("User: arn:aws:sts::123456789012:assumed-role/runner/x is not authorized (403)"),
            "User: [hidden] is not authorized (403)"
        );
        // The rule of a model id: in any case, and not inside a word.
        assert_eq!(said("no role ARN:aws:iam::x here"), "no role [hidden] here");
        assert_eq!(said("no role (arn:aws:iam::x)"), "no role [hidden]");
        assert_eq!(said("Lessons to learn: none"), "Lessons to learn: none");
        assert_eq!(
            said("Account 123456789012 is over its quota"),
            "Account [hidden] is over its quota"
        );
        assert_eq!(said("id=1234567890123, ok"), "[hidden] ok");
        assert_eq!(
            said("Request 12345678901 failed"),
            "Request 12345678901 failed"
        );
        for key in [
            "sk-ant-api03-abc",
            "'sk-ant-api03-abc'",
            "\"sk-ant-api03-abc\"",
            "(sk-ant-api03-abc)",
            "key=sk-ant-api03-abc",
            "key:sk-ant-api03-abc",
        ] {
            assert_eq!(
                said(&format!("Bad key {key} given")),
                "Bad key [hidden] given"
            );
        }
        for plain in [
            "You've hit your session limit · resets 3:45pm",
            "The task-runner is at risk-level 3",
        ] {
            assert_eq!(said(plain), plain);
        }
        // Masked before the cut: a cut first would leave half of the number.
        let start = "a ".repeat(146);
        assert_eq!(
            said(&format!("{start}123456789012 end")),
            format!("{start}[hidden]")
        );
    }

    #[test]
    fn a_busy_refusal_is_already_running_or_runs_on() {
        assert!(is_busy(&anyhow::anyhow!("already running")));
        assert!(is_busy(&anyhow::anyhow!("runs on team-server")));
        assert!(!is_busy(&anyhow::anyhow!("the lease is gone")));
        assert!(!is_busy(&anyhow::anyhow!("already running, said nobody")));
    }

    fn io_error() -> anyhow::Error {
        std::io::Error::other("the daemon went away").into()
    }

    #[tokio::test]
    async fn a_failed_record_is_tried_again_after_each_wait() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let waits = [Duration::ZERO; 3];
        let answer = with_retries(&waits, || async {
            let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < 3 { Err(io_error()) } else { Ok(n) }
        })
        .await;
        assert_eq!(answer.unwrap(), 3);
        assert_eq!(calls.into_inner(), 4);
    }

    #[tokio::test]
    async fn a_record_gives_up_after_the_last_wait() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let waits = [Duration::ZERO; 3];
        let answer: anyhow::Result<()> = with_retries(&waits, || async {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(io_error())
        })
        .await;
        assert!(answer.is_err());
        assert_eq!(calls.into_inner(), 4);
    }

    #[tokio::test]
    async fn a_refused_record_is_not_tried_again() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let waits = [Duration::ZERO; 3];
        let answer: anyhow::Result<()> = with_retries(&waits, || async {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(anyhow::anyhow!("the lease is gone"))
        })
        .await;
        assert!(answer.is_err());
        assert_eq!(calls.into_inner(), 1);
    }

    #[test]
    fn the_outcome_failed_always_exits_2() {
        for (ended, summary) in [
            (Ended::Exited(Some(0)), None),
            (Ended::Exited(Some(3)), Some(summary(1))),
            (Ended::Stopped, Some(summary(1))),
        ] {
            let (outcome, _, _) = judge(&ended, summary.as_ref(), 20, session(true, true));
            assert_eq!(exit_code(outcome), 2);
        }
        assert_eq!(exit_code(RunOutcome::Done), 0);
        assert_eq!(exit_code(RunOutcome::StoppedAtCap), 0);
    }

    #[test]
    fn only_crystalline_credentials_are_kept_from_the_agent() {
        for name in [
            "CRYSTALLINE_REMOTE_TOKEN",
            "CRYSTALLINE_REMOTE_TOKEN_FILE",
            "CRYSTALLINE_GITHUB_TOKEN",
            "CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET",
            "CRYSTALLINE_ADMIN_PASSWORD",
            "CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET_FILE",
        ] {
            assert!(is_credential_var(name), "{name}");
        }
        for name in [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CRYSTALLINE_REMOTE_URL",
            "CRYSTALLINE_TEST_NO_KEYCHAIN",
            "PATH",
        ] {
            assert!(!is_credential_var(name), "{name}");
        }
    }

    #[test]
    fn a_log_name_keeps_letters_of_any_script_and_no_path_parts() {
        assert_eq!(file_safe("café"), "café");
        assert_ne!(file_safe("café"), file_safe("cafè"));
        assert_eq!(file_safe("team_2-docs"), "team_2-docs");
        for name in ["../up", "a/b", "a\\b", "a..b", ".hidden"] {
            let safe = file_safe(name);
            assert!(
                !safe.contains('/') && !safe.contains('\\') && !safe.contains(".."),
                "{name} became {safe}"
            );
        }
    }
}
