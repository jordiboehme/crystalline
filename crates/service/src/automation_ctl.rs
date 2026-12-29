//! The eight automation verbs a headless runner sends: `automation_status`,
//! `automation_prompt`, `automation_lease_take`, `automation_lease_renew`,
//! `automation_lease_release`, `automation_run_record`, `automation_share`
//! and `automation_runs`.
//!
//! The control socket (the machine owner, [`Scope::Unrestricted`]) and the
//! remote ctl route (a token's account, [`Scope::User`], or an agent of the
//! loops, [`Scope::Agent`]) share this one
//! translation from a request to the engine call, so the two doors cannot
//! drift. Each door names its own scope and localizes `domain` its own way.

use std::sync::Arc;

use crystalline_core::automation::{DEFAULT_MAX_ITEMS, Loop, RunReport, read_usage};
use serde_json::Value;

use crate::control::{envelope_err, envelope_err_kind, envelope_ok};
use crate::engine::{Engine, EngineError};
use crate::scope::Scope;

/// The verbs of this module, in the order a run uses them.
pub const AUTOMATION_COMMANDS: [&str; 8] = [
    "automation_status",
    "automation_prompt",
    "automation_lease_take",
    "automation_lease_renew",
    "automation_lease_release",
    "automation_run_record",
    "automation_share",
    "automation_runs",
];

/// Runs of one `automation_runs` answer when the request names no limit.
const DEFAULT_RUNS: usize = 10;

/// The most domains one status request may name; each costs a lookup.
const MAX_STATUS_DOMAINS: usize = 100;

/// A failed verb: the message, and whether the request itself was wrong.
struct Failure {
    message: String,
    invalid: bool,
}

impl Failure {
    fn invalid(message: impl Into<String>) -> Failure {
        Failure {
            message: message.into(),
            invalid: true,
        }
    }
}

impl From<EngineError> for Failure {
    /// An argument error keeps its kind; a refusal ("already running", "runs
    /// on <name>", a lost lease) travels as its bare sentence.
    fn from(error: EngineError) -> Failure {
        Failure {
            invalid: matches!(
                error,
                EngineError::Invalid(_) | EngineError::ConfigUnreadable(_)
            ),
            message: error.to_string(),
        }
    }
}

fn text<'a>(request: &'a Value, key: &str) -> Result<&'a str, Failure> {
    match request.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s),
        _ => Err(Failure::invalid(format!("{key} is required"))),
    }
}

fn loop_of(request: &Value) -> Result<Loop, Failure> {
    text(request, "loop")?.parse().map_err(Failure::invalid)
}

/// Run automation verb `cmd` as `scope` and wrap the answer in an envelope.
/// `request` already names the local spelling of `domain`; `domains` of a
/// status request are localized here, since the two doors share this.
pub(crate) async fn answer(
    engine: &Arc<Engine>,
    cmd: &str,
    request: &Value,
    scope: &Scope,
) -> Value {
    match run(engine, cmd, request, scope).await {
        Ok(data) => envelope_ok(data),
        Err(f) if f.invalid => envelope_err_kind(f.message, crystalline_remote::INVALID_KIND),
        Err(f) => envelope_err(f.message),
    }
}

async fn run(
    engine: &Arc<Engine>,
    cmd: &str,
    request: &Value,
    scope: &Scope,
) -> Result<Value, Failure> {
    let lp = loop_of(request)?;
    if cmd == "automation_status" {
        let mut domains = Vec::new();
        match request.get("domains") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                if items.len() > MAX_STATUS_DOMAINS {
                    return Err(Failure::invalid(format!(
                        "domains names at most {MAX_STATUS_DOMAINS} domains"
                    )));
                }
                let hidden = engine.hidden_for(scope).await?;
                for item in items {
                    let Some(typed) = item.as_str() else {
                        return Err(Failure::invalid("domains must be an array of names"));
                    };
                    domains.push(engine.localize_visible(typed, &hidden).await);
                }
            }
            Some(_) => return Err(Failure::invalid("domains must be an array of names")),
        }
        // `force` skips the wait after failed runs, for a run a person
        // starts by hand.
        let force = match request.get("force") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(force)) => *force,
            Some(_) => return Err(Failure::invalid("force must be true or false")),
        };
        // `counts: false` skips the due work, for a frequent poll that needs
        // only whether a run is going, the last run and where the loop runs.
        let counts = match request.get("counts") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(counts)) => *counts,
            Some(_) => return Err(Failure::invalid("counts must be true or false")),
        };
        return Ok(engine
            .automation_status_with(lp, &domains, scope, force, counts)
            .await?);
    }
    let domain = text(request, "domain")?;
    let answer = match cmd {
        "automation_lease_take" => {
            let runner = text(request, "runner")?;
            // `force` lifts an agent's wait after failed runs, for a run a
            // person starts by hand; it changes nothing for anybody else.
            let force = match request.get("force") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(force)) => *force,
                Some(_) => return Err(Failure::invalid("force must be true or false")),
            };
            engine
                .automation_lease_take_forced(lp, domain, runner, scope, force)
                .await?
        }
        "automation_lease_renew" => {
            let token = text(request, "token")?;
            engine
                .automation_lease_renew(lp, domain, token, scope)
                .await?
        }
        "automation_lease_release" => {
            let token = text(request, "token")?;
            engine
                .automation_lease_release(lp, domain, token, scope)
                .await?
        }
        "automation_run_record" => {
            let token = text(request, "token")?;
            let sent = request.get("report").unwrap_or(&Value::Null);
            let report: RunReport = serde_json::from_value(sent.clone())
                .map_err(|e| Failure::invalid(format!("invalid report: {e}")))?;
            let answer = engine
                .automation_run_record(lp, domain, token, &report, scope)
                .await?;
            // The report read without these fields; only their names are
            // logged, for a value may be anything a runner sends.
            let (_, dropped) = read_usage(sent.get("usage").unwrap_or(&Value::Null));
            if !dropped.is_empty() {
                tracing::warn!(
                    "the {lp} run on {domain:?} is recorded without the usage fields that could not be read: {}",
                    dropped.join(", ")
                );
            }
            answer
        }
        "automation_share" => {
            let token = text(request, "token")?;
            let summary = match request.get("summary") {
                None | Some(Value::Null) => "",
                Some(Value::String(s)) => s.as_str(),
                Some(_) => return Err(Failure::invalid("summary must be a string")),
            };
            engine
                .automation_share(lp, domain, token, summary, scope)
                .await?
        }
        "automation_prompt" => {
            let max_items = match request.get("max_items") {
                None | Some(Value::Null) => DEFAULT_MAX_ITEMS,
                Some(v) => v
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| {
                        Failure::invalid(format!(
                            "max_items must be a whole number from 0 to {}",
                            u32::MAX
                        ))
                    })?,
            };
            let skills_loaded = match request.get("skills_loaded") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(loaded)) => Some(*loaded),
                Some(_) => return Err(Failure::invalid("skills_loaded must be true or false")),
            };
            engine
                .automation_prompt(lp, domain, max_items, skills_loaded, scope)
                .await?
        }
        "automation_runs" => {
            let limit = match request.get("limit") {
                None | Some(Value::Null) => DEFAULT_RUNS,
                Some(v) => v
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(|| Failure::invalid("limit must be a whole number"))?,
            };
            engine.automation_runs(lp, domain, limit, scope).await?
        }
        other => return Err(Failure::invalid(format!("unknown command '{other}'"))),
    };
    Ok(answer)
}

/// `reflect_mark_stale`: mark Reflection pages not fresh as `caller` (the
/// machine owner on the control socket, the token's account on the remote
/// ctl route). The request names `domain`, and `pages` (paths inside
/// reflections/) or `all: true`, and `only_page`; one page in `pages` is
/// the one-page case, and neither is refused with the engine's sentence.
/// Answers the engine's answer.
pub(crate) async fn mark_stale(
    engine: &Arc<Engine>,
    request: &Value,
    caller: &crate::scope::ReflectionCaller,
) -> Value {
    match run_mark_stale(engine, request, caller).await {
        Ok(data) => envelope_ok(data),
        Err(f) if f.invalid => envelope_err_kind(f.message, crystalline_remote::INVALID_KIND),
        Err(f) => envelope_err(f.message),
    }
}

/// The command [`mark_stale`] answers.
pub const MARK_STALE_COMMAND: &str = "reflect_mark_stale";

/// The command that ends a waiting Reflection restore without restoring
/// (`crystalline reflect restore --skip`). The control socket's owner only.
pub const SKIP_RESTORE_COMMAND: &str = "reflect_restore_skip";

/// [`SKIP_RESTORE_COMMAND`]: the request names `domain`. Answers the
/// engine's answer.
pub(crate) async fn skip_restore(engine: &Arc<Engine>, request: &Value) -> Value {
    let domain = match text(request, "domain") {
        Ok(domain) => domain,
        Err(f) => return envelope_err_kind(f.message, crystalline_remote::INVALID_KIND),
    };
    // The machine owner, who may do what an instance admin may.
    match engine.skip_reflection_restore(domain, true).await {
        Ok(data) => envelope_ok(data),
        Err(e) => envelope_err(e.to_string()),
    }
}

async fn run_mark_stale(
    engine: &Arc<Engine>,
    request: &Value,
    caller: &crate::scope::ReflectionCaller,
) -> Result<Value, Failure> {
    use crate::params::{MarkPages, MarkStale};
    let domain = text(request, "domain")?;
    let pages: Vec<String> = match request.get("pages") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| Failure::invalid("pages must be an array of paths"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(Failure::invalid("pages must be an array of paths")),
    };
    let flag = |key: &str| match request.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(on)) => Ok(*on),
        Some(_) => Err(Failure::invalid(format!("{key} must be true or false"))),
    };
    let all = flag("all")?;
    let only_page = flag("only_page")?;
    let pages = match (all, pages.len()) {
        (true, 0) => MarkPages::All,
        (true, _) => {
            return Err(Failure::invalid(
                "name the pages to mark with pages or all: true, not both",
            ));
        }
        (false, 1) => MarkPages::One(pages[0].clone()),
        (false, _) => MarkPages::Many(pages),
    };
    Ok(engine
        .mark_reflection_stale(domain, &MarkStale { pages, only_page }, caller)
        .await?)
}
