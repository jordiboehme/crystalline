//! `crystalline reflect` and `crystalline evolve` run their loop headless:
//! `status` says whether work is due, `run` works one due domain with a
//! Claude Code agent, `watch` polls and runs, and `prompt` prints the shipped
//! prompt for a runner outside the CLI.
//!
//! Every call goes through the automation verbs: to the local daemon over
//! its control socket, or to a server over the ctl route when
//! `CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN` are set (ruling
//! R2). The agent reaches Crystalline the same way: the stdio `crystalline
//! mcp` entry locally, the server's HTTP MCP endpoint with the bearer
//! remotely.
//!
//! A run holds its lease from the take to the record. Every path after the
//! take ends in a record (which releases), so a failure never leaves a lease
//! behind that only the five-minute expiry could clear.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use crystalline_core::automation::{
    DEFAULT_MAX_ITEMS, FailureKind, HEADLESS_DISALLOWED_TOOLS, LEASE_RENEW_SECS, Loop,
    MAX_TURNS_AFTER_WRITES, NO_SUMMARY_AFTER_WRITES, RunOutcome, RunSummary, SKILLS_LOADED_LINE,
    headless_prompt, loaded_skills_text, parse_run_summary, runner_setup,
};
use crystalline_remote::{Connection, RemoteFailure};
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt as _;
use tokio::sync::watch;

use crate::ExitWith;

mod claude;
mod client;
mod run;
mod usage;

use claude::*;
use client::*;
use run::*;

/// Where a person installs Claude Code, named when `claude` is missing.
pub const CLAUDE_INSTALL_DOCS: &str = "https://code.claude.com/docs/en/setup";

/// Overrides the lease renew interval in seconds. A test seam: the server's
/// `renew_secs` (60) is the rule.
const RENEW_SECS_ENV: &str = "CRYSTALLINE_LEASE_RENEW_SECS";

/// The prefix Claude Code gives the tools of the MCP server registered as
/// `crystalline`.
const MCP_TOOL_PREFIX: &str = "mcp__crystalline";

/// How long a server may take for one automation verb. A share opens a pull
/// request and an evolve status sweeps the domain, so the ctl default is too
/// short.
const REMOTE_VERB_LIMIT: Duration = Duration::from_secs(300);

/// How long a stopped agent gets to end before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Exit code of `status`, `run` and `watch` when something went wrong, so a
/// shell `if` never reads an error as "nothing due".
const EXIT_ERROR: u8 = 2;

/// Exit code of `status` and `run` when nothing is due or a run already
/// holds the lease.
const EXIT_NOTHING: u8 = 1;

/// The settings every run starts with, for `run` and for each run `watch`
/// starts.
#[derive(Args, Debug, Clone)]
pub struct RunArgs {
    /// The most items the agent works in one run.
    #[arg(long, default_value_t = DEFAULT_MAX_ITEMS)]
    pub max_items: u32,
    /// The most agent turns in one run.
    #[arg(long, default_value_t = 60)]
    pub max_turns: u32,
    /// The model the agent uses. Defaults to Claude Code's own default.
    #[arg(long)]
    pub model: Option<String>,
    /// Where the agent's stream is written, one file per run, readable by
    /// you only. The newest 50 per loop and domain are kept. Defaults to the
    /// runs folder in the state directory.
    #[arg(long)]
    pub log_dir: Option<PathBuf>,
    /// The runner label the lease and the run record show, for example
    /// k8s.
    #[arg(long, default_value = "cli")]
    pub runner: String,
    /// Keep the run's changes local instead of sharing them as a pull
    /// request.
    #[arg(long)]
    pub no_share: bool,
}

/// What `crystalline reflect` does: the loop commands, and marking pages
/// not fresh.
#[derive(Subcommand, Debug)]
pub enum ReflectCommand {
    #[command(flatten)]
    Loop(LoopCommand),
    /// Mark Reflection pages not fresh, so the next reflect run reconciles
    /// them in full. Without pages every page of the domain is marked. A
    /// page's owned pages are marked too unless --only-page is given. Mark
    /// after the engrams the pages should show are written.
    MarkStale {
        /// The domain whose Reflection pages to mark.
        domain: String,
        /// The pages, by their paths inside reflections/ (for example
        /// arch/overview.md). Omit to mark every page that is not retired.
        pages: Vec<String>,
        /// Mark only the named pages, not the pages they own.
        #[arg(long)]
        only_page: bool,
    },
    /// End a restore of a Reflection from its backup branch that waits,
    /// without restoring anything. Use it when the backup can never be read
    /// (a repository this server may not read, a token that was taken
    /// back). The Reflection then opens with its folder as it is, and the
    /// next backup removes from the branch every file the folder does not
    /// hold (the branch history keeps them). For the machine owner, through
    /// the running daemon.
    Restore {
        /// The domain whose waiting restore to end.
        #[arg(long, value_name = "DOMAIN")]
        skip: String,
    },
}

/// The four things a loop command does.
#[derive(Subcommand, Debug)]
pub enum LoopCommand {
    /// Show what is due, per domain. Exit 0 when something is due, 1 when
    /// nothing is due, 2 on an error.
    Status {
        /// Only these domains (repeatable). Omit for every domain you may run
        /// the loop on.
        #[arg(long)]
        domain: Vec<String>,
        /// Work out nothing that is due: show only a run that is going, the
        /// last run and where the loop runs. Cheap enough for a frequent
        /// poll. Exits 0 unless there is an error.
        #[arg(long)]
        no_counts: bool,
    },
    /// Work what is due with a headless Claude Code agent: take the lease,
    /// run the agent with the prompt the server answers, share its changes
    /// as a pull request, record the run and release the lease. Exit 0 when
    /// the run is done or stopped at its item cap, 1 when nothing is due or a
    /// run is already going, 2 when the run failed or on an error.
    Run {
        /// The domain to work. Omit to work every due domain in turn.
        #[arg(long)]
        domain: Option<String>,
        #[command(flatten)]
        args: RunArgs,
        /// Show what would run and stop. Takes no lease and starts no agent.
        #[arg(long)]
        dry_run: bool,
        /// Run even while the loop backs off after failed runs, or while it
        /// is held because in the last two runs the agent wrote without
        /// finishing on the same items.
        /// Nothing else is skipped: a domain with nothing due or a run going
        /// stays as it is.
        #[arg(long)]
        force: bool,
    },
    /// Poll the status and run when something is due, with the same settings
    /// as run. Runs until it gets SIGTERM or Ctrl-C; a run in progress is
    /// stopped and recorded first.
    Watch {
        /// Only these domains (repeatable). Omit for every domain you may run
        /// the loop on.
        #[arg(long)]
        domain: Vec<String>,
        /// Seconds between two status checks.
        #[arg(long, default_value_t = 60)]
        interval: u64,
        #[command(flatten)]
        args: RunArgs,
    },
    /// Print the shipped prompt a headless run starts its agent with, for a
    /// runner outside the CLI. With --json: the prompt, the tools the agent
    /// may not call, this version and their checksum, the answer the
    /// automation_prompt ctl verb gives.
    Prompt {
        /// The domain the prompt names.
        #[arg(long)]
        domain: String,
        /// The item cap the prompt names.
        #[arg(long, default_value_t = DEFAULT_MAX_ITEMS)]
        max_items: u32,
        /// Say the agent's skills are already loaded instead of calling the
        /// skills tool, for a runner that hands them to its agent itself.
        /// `--skills-loaded false` asks for the call to the skills tool.
        /// Without it the answer follows this machine's skills.serve, as
        /// the automation_prompt verb of a daemon started here does.
        #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
        skills_loaded: Option<bool>,
        /// The config file to read skills.serve and the domain names from,
        /// for a daemon started with --config. Defaults to
        /// CRYSTALLINE_CONFIG, then the default config path.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

/// The domain and the skills line `<loop> prompt` fills in, read from this
/// machine's configuration as a daemon started here reads them: the local
/// name `domain` resolves to (an alias, a canonical name), and whether the
/// skills are loaded (`skills_loaded` when given, else `skills.serve`
/// through the environment overlay). A spelling the configuration does not
/// know stays as typed.
fn local_prompt_inputs(
    domain: &str,
    skills_loaded: Option<bool>,
    config: Option<&Path>,
) -> anyhow::Result<(String, bool)> {
    let loaded = match crate::cmd::load(config) {
        Ok(loaded) => loaded,
        // Nothing to read is needed when the flag says it: the domain then
        // stays as typed.
        Err(_) if skills_loaded.is_some() => {
            return Ok((domain.to_string(), skills_loaded.unwrap_or_default()));
        }
        Err(e) => {
            return Err(e.context(
                "could not read the configuration for skills.serve; pass --skills-loaded true or false",
            ));
        }
    };
    let local = loaded
        .name_table()
        .resolve(domain)
        .unwrap_or(domain)
        .to_string();
    let serve = loaded.effective.skills_serve();
    Ok((
        local,
        crystalline_core::automation::skills_loaded(serve, skills_loaded),
    ))
}

/// `crystalline reflect mark-stale`: mark the pages through the local
/// daemon or the server the environment names. Exit 0 when marked, 2 on an
/// error or a refusal (its sentence on stderr).
pub async fn mark_stale(
    domain: String,
    pages: Vec<String>,
    only_page: bool,
    json: bool,
) -> anyhow::Result<()> {
    let marked = async {
        let client = AutomationClient::from_env().await?;
        let all = pages.is_empty();
        client
            .call(json!({
                "v": 1,
                "cmd": "reflect_mark_stale",
                "domain": domain,
                "pages": pages,
                "all": all,
                "only_page": only_page,
            }))
            .await
    }
    .await;
    match marked {
        Ok(answer) => {
            if json {
                println!("{answer}");
            } else {
                print!("{}", mark_stale_text(&answer));
            }
            Ok(())
        }
        Err(e) => {
            eprintln!("Error: {e:#}");
            Err(ExitWith(EXIT_ERROR).into())
        }
    }
}

/// `reflect restore --skip <domain>`: end a waiting restore through the
/// running daemon.
pub async fn skip_restore(domain: String, json: bool) -> anyhow::Result<()> {
    let skipped = crystalline_service::ctl_routed(json!({
        "v": 1,
        "cmd": crystalline_service::SKIP_RESTORE_COMMAND,
        "domain": domain,
    }))
    .await
    .and_then(|answer| {
        answer.ok_or_else(|| {
            anyhow::anyhow!(
                "Crystalline is not running on this machine. Start it (for example with \
                 crystalline serve), then run this again."
            )
        })
    });
    match skipped {
        Ok(answer) => {
            if json {
                println!("{answer}");
            } else {
                let name = answer["domain"].as_str().unwrap_or(&domain);
                println!(
                    "The restore of the Reflection of '{name}' is ended. Nothing was restored. \
                     The Reflection is open again."
                );
            }
            Ok(())
        }
        Err(e) => {
            eprintln!("Error: {e:#}");
            Err(ExitWith(EXIT_ERROR).into())
        }
    }
}

/// What `reflect mark-stale` prints for a mark's answer.
fn mark_stale_text(answer: &Value) -> String {
    let domain = answer["domain"].as_str().unwrap_or_default();
    let pages: Vec<&str> = answer["pages"]
        .as_array()
        .map(|pages| pages.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let skipped: Vec<&str> = answer["skipped"]
        .as_array()
        .map(|pages| pages.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut out = marked_text(domain, &pages, skipped.is_empty());
    if !skipped.is_empty() {
        let noun = if skipped.len() == 1 { "page" } else { "pages" };
        out.push_str(&format!(
            "Skipped {} {noun} that went missing or {} retired meanwhile:\n",
            skipped.len(),
            if skipped.len() == 1 { "was" } else { "were" }
        ));
        for page in skipped {
            out.push_str(&format!("  {page}\n"));
        }
    }
    out
}

/// The first lines of [`mark_stale_text`]: the pages a mark marked in
/// `domain`. `nothing_skipped` tells an empty Reflection from one whose
/// every page was skipped.
fn marked_text(domain: &str, pages: &[&str], nothing_skipped: bool) -> String {
    match pages {
        [] if nothing_skipped => {
            format!("Nothing to mark: {domain} has no page that is not retired.\n")
        }
        [] => format!("Nothing marked in {domain}.\n"),
        [page] => {
            format!("Marked {page} of {domain} as not fresh. The next reflect run reconciles it.\n")
        }
        pages => {
            let mut out = format!(
                "Marked {} pages of {domain} as not fresh. The next reflect run reconciles them.\n",
                pages.len()
            );
            for page in pages {
                out.push_str(&format!("  {page}\n"));
            }
            out
        }
    }
}

/// Run `command` for loop `lp`.
pub async fn run(lp: Loop, command: LoopCommand, json: bool) -> anyhow::Result<()> {
    if let LoopCommand::Prompt {
        domain,
        max_items,
        skills_loaded,
        config,
    } = &command
    {
        let (domain, loaded) = local_prompt_inputs(domain, *skills_loaded, config.as_deref())?;
        if json {
            let setup = runner_setup(lp, &domain, *max_items, loaded);
            println!("{}", serde_json::to_string(&setup)?);
        } else {
            print!("{}", headless_prompt(lp, &domain, *max_items, loaded));
        }
        return Ok(());
    }
    let code = match dispatch(lp, command, json).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {e:#}");
            EXIT_ERROR
        }
    };
    if code == 0 {
        Ok(())
    } else {
        Err(ExitWith(code).into())
    }
}

async fn dispatch(lp: Loop, command: LoopCommand, json: bool) -> anyhow::Result<u8> {
    let client = AutomationClient::from_env().await?;
    match command {
        LoopCommand::Status { domain, no_counts } => {
            let answer = client.status(lp, &domain, false, !no_counts).await?;
            if json {
                println!("{answer}");
            } else {
                print_status(&answer);
            }
            warn_token(&answer);
            // Without counts nothing says whether work is due.
            Ok(if no_counts || any_due(&answer) {
                0
            } else {
                EXIT_NOTHING
            })
        }
        LoopCommand::Run {
            domain,
            args,
            dry_run,
            force,
        } => {
            let stop = stop_signal();
            let opts = RunOptions {
                args,
                dry_run,
                json,
                force,
            };
            run_due(lp, &client, domain.as_deref(), &opts, &stop).await
        }
        LoopCommand::Watch {
            domain,
            interval,
            args,
        } => {
            let claude = find_claude()?;
            let stop = stop_signal();
            let opts = RunOptions {
                args,
                dry_run: false,
                json,
                force: false,
            };
            watch_loop(lp, &client, &domain, interval.max(1), &claude, &opts, stop).await;
            Ok(0)
        }
        LoopCommand::Prompt { .. } => unreachable!("prompt is answered before any client"),
    }
}

// --- status ----------------------------------------------------------------

fn domains_of(answer: &Value) -> &[Value] {
    answer["domains"].as_array().map_or(&[], Vec::as_slice)
}

/// The warning a status answer gives when the agent token this runner
/// calls with ends within [`AGENT_TOKEN_WARN_SECS`], counted on the
/// server's clock (`token_expires_in_secs`), or has ended. `None` for an
/// account's answer, which carries no token, and for a later end.
///
/// [`AGENT_TOKEN_WARN_SECS`]: crystalline_service::rest::AGENT_TOKEN_WARN_SECS
fn token_warning(answer: &Value) -> Option<String> {
    let left = answer["token_expires_in_secs"].as_i64()?;
    if left > crystalline_service::rest::AGENT_TOKEN_WARN_SECS {
        return None;
    }
    let at = answer["token_expires_at"].as_str().unwrap_or("?");
    let day = at.get(..10).unwrap_or(at);
    let fix = "ask an admin for a new token for this agent (crystalline agents token <agent> on the server, or Administration > Agents) and give it to this runner";
    Some(if left <= 0 {
        format!(
            "Warning: the agent token this runner uses ended on {day}, so its runs are refused: {fix}."
        )
    } else {
        let when = match left / 86_400 {
            0 => "in less than a day".to_string(),
            1 => "in 1 day".to_string(),
            n => format!("in {n} days"),
        };
        format!(
            "Warning: the agent token this runner uses ends on {day} ({when}): {fix} before then."
        )
    })
}

/// Print [`token_warning`] to stderr, so `--json` output stays one answer.
fn warn_token(answer: &Value) {
    if let Some(line) = token_warning(answer) {
        eprintln!("{line}");
    }
}

fn any_due(answer: &Value) -> bool {
    domains_of(answer).iter().any(|d| d["due"] == true)
}

/// The trigger webhook's state, when the MANIFEST turns it on.
fn delivery_line(delivery: &Value) -> Option<String> {
    let delivery = delivery.as_object()?;
    let configured = delivery.get("configured") == Some(&Value::Bool(true));
    // The recorded error first: with a URL but no secret it says so.
    if let Some(error) = delivery.get("last_error").and_then(Value::as_str) {
        return Some(if configured {
            format!("trigger: last delivery failed: {error}")
        } else {
            format!("trigger: {error}")
        });
    }
    if !configured {
        return Some("trigger: needs a webhook URL and a secret on this instance".to_string());
    }
    Some(match delivery.get("last_sent").and_then(Value::as_str) {
        Some(at) => format!("trigger: last sent {at}"),
        None => "trigger: nothing sent yet".to_string(),
    })
}

/// When the next page of a reflect entry falls due, on the server's
/// clock; `None` when no page keeps itself current (and for evolve).
fn next_stale_line(entry: &Value) -> Option<String> {
    let at = entry["next_stale_at"].as_str()?;
    let secs = entry["next_stale_in_secs"].as_u64().unwrap_or(0);
    Some(format!(
        "next page due: {at} (in {})",
        crate::cmd::humanize_duration(secs)
    ))
}

fn count_line(counts: &Value) -> String {
    let Some(map) = counts.as_object() else {
        return String::new();
    };
    map.iter()
        .map(|(key, n)| format!("{} {n}", key.replace('_', " ")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One line per domain, plus the last run when there was one.
fn print_status(answer: &Value) {
    let domains = domains_of(answer);
    if domains.is_empty() {
        println!("No domain to run this loop on.");
        return;
    }
    for d in domains {
        let name = d["domain"].as_str().unwrap_or("?");
        let state = if let Some(home) = d["runs_on"].as_str() {
            format!("runs on {home}")
        } else if let Some(reason) = d["reason"].as_str() {
            reason.to_string()
        } else if d["running"].is_object() {
            format!(
                "running ({} since {})",
                d["running"]["runner"].as_str().unwrap_or("?"),
                d["running"]["taken_at"].as_str().unwrap_or("?")
            )
        } else if d["due"] == true {
            "due".to_string()
        } else if d["due"].is_null() {
            "not counted".to_string()
        } else {
            "nothing due".to_string()
        };
        let counts = count_line(&d["counts"]);
        if counts.is_empty() {
            println!("{name}: {state}");
        } else {
            println!("{name}: {state} ({counts})");
        }
        let left = d["left_for_person"].as_u64().unwrap_or(0);
        if left > 0 {
            println!("  left for a person: {left}");
        }
        if let Some(line) = next_stale_line(d) {
            println!("  {line}");
        }
        for note in d["notes"].as_array().into_iter().flatten() {
            if let Some(note) = note.as_str() {
                println!("  {note}");
            }
        }
        if let Some(line) = delivery_line(&d["delivery"]) {
            println!("  {line}");
        }
        if let Some(run) = d["last_run"].as_object() {
            println!(
                "  last run: {} at {}, {} done",
                run.get("outcome").and_then(Value::as_str).unwrap_or("?"),
                run.get("ended_at").and_then(Value::as_str).unwrap_or("?"),
                run.get("done").and_then(Value::as_u64).unwrap_or(0),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::delivery_line;
    use serde_json::json;

    /// A mark that skipped pages names them after the pages it marked, and
    /// one that marked nothing because every page was skipped says so.
    #[test]
    fn a_mark_names_the_pages_it_skipped() {
        let text = super::mark_stale_text(&json!({
            "domain": "docs",
            "pages": ["arch.md"],
            "skipped": ["arch/db.md"],
        }));
        assert_eq!(
            text,
            "Marked arch.md of docs as not fresh. The next reflect run reconciles it.\nSkipped 1 page that went missing or was retired meanwhile:\n  arch/db.md\n"
        );
        let text = super::mark_stale_text(&json!({
            "domain": "docs",
            "pages": [],
            "skipped": ["a.md", "b.md"],
        }));
        assert_eq!(
            text,
            "Nothing marked in docs.\nSkipped 2 pages that went missing or were retired meanwhile:\n  a.md\n  b.md\n"
        );
        let text = super::mark_stale_text(&json!({ "domain": "docs", "pages": [], "skipped": [] }));
        assert_eq!(
            text,
            "Nothing to mark: docs has no page that is not retired.\n"
        );
    }

    /// A status answer for an agent whose token ends within 14 days, by the
    /// server's count, gives one warning line that names the date and the
    /// fix; a later end, an account's answer and an ended token give none
    /// or the right one.
    #[test]
    fn a_token_that_ends_soon_is_warned_about() {
        let answer = |secs: i64| {
            json!({
                "token_id": 3,
                "token_expires_at": "2026-11-03T10:00:00Z",
                "token_expires_in_secs": secs,
            })
        };
        let line = super::token_warning(&answer(9 * 86_400 + 3600)).unwrap();
        assert!(line.contains("2026-11-03"), "{line}");
        assert!(line.contains("in 9 days"), "{line}");
        assert!(line.contains("crystalline agents token"), "{line}");
        let line = super::token_warning(&answer(3600)).unwrap();
        assert!(line.contains("in less than a day"), "{line}");
        assert_eq!(super::token_warning(&answer(15 * 86_400)), None);
        assert_eq!(super::token_warning(&json!({"domains": []})), None);
        let line = super::token_warning(&answer(-60)).unwrap();
        assert!(line.contains("ended"), "{line}");
    }

    /// `watch` asks every minute and warns at once, then once a day. An
    /// answer without a warning does not use the day up.
    #[test]
    fn watch_warns_about_a_token_once_a_day() {
        use std::time::{Duration, Instant};
        let ends_in = |days: i64| {
            json!({
                "token_expires_at": "2026-11-03T10:00:00Z",
                "token_expires_in_secs": days * 86_400,
            })
        };
        let start = Instant::now();
        let hour = Duration::from_secs(3600);
        let mut warning = super::run::DailyTokenWarning::default();
        assert_eq!(warning.line(&ends_in(15), start), None);
        let said = warning.line(&ends_in(14), start + hour);
        assert_eq!(said, super::token_warning(&ends_in(14)));
        assert!(said.is_some());
        for later in [hour, 2 * hour, 25 * hour - Duration::from_secs(1)] {
            assert_eq!(warning.line(&ends_in(13), start + later), None);
        }
        let again = warning.line(&ends_in(13), start + 25 * hour);
        assert!(again.unwrap().contains("in 13 days"));
        assert_eq!(warning.line(&ends_in(13), start + 26 * hour), None);
    }

    /// The status names when the next page falls due, also without
    /// counts; nothing when no page keeps itself current.
    #[test]
    fn the_next_stale_line_says_when_the_next_page_falls_due() {
        assert_eq!(
            super::next_stale_line(&json!({"next_stale_at": null})),
            None
        );
        assert_eq!(
            super::next_stale_line(&json!({
                "next_stale_at": "2026-10-22T10:00:00Z",
                "next_stale_in_secs": 22 * 3600,
            }))
            .as_deref(),
            Some("next page due: 2026-10-22T10:00:00Z (in 22h)")
        );
    }

    #[test]
    fn the_delivery_line_says_what_the_trigger_did() {
        assert_eq!(delivery_line(&json!(null)), None);
        assert_eq!(
            delivery_line(&json!({"configured": false, "last_sent": null, "last_error": null}))
                .as_deref(),
            Some("trigger: needs a webhook URL and a secret on this instance")
        );
        assert_eq!(
            delivery_line(&json!({"configured": false, "last_sent": null, "last_error": "no webhook secret is set on this instance, so nothing is sent"}))
                .as_deref(),
            Some("trigger: no webhook secret is set on this instance, so nothing is sent")
        );
        assert_eq!(
            delivery_line(&json!({"configured": true, "last_sent": "2026-10-22T08:00:00Z", "last_error": "the receiver answered 500"}))
                .as_deref(),
            Some("trigger: last delivery failed: the receiver answered 500")
        );
        assert_eq!(
            delivery_line(&json!({"configured": true, "last_sent": "2026-10-22T08:00:00Z", "last_error": null}))
                .as_deref(),
            Some("trigger: last sent 2026-10-22T08:00:00Z")
        );
    }
}
