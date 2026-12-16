//! The router in front of every owner entry point: which source a call goes
//! to, the forwarding with the agent it is for, the fan-out with a deadline
//! per source, and the translation back to this machine's names.
//!
//! **Owner only.** Routing happens where the caller is this machine's owner:
//! the control socket, the in-process CLI, and (from the MCP handlers) a
//! stdio session. Two rules hold for everything else, and tests pin both:
//!
//! - An HTTP session or a REST call on this daemon is never routed. Neither
//!   reaches this module: the REST crate cannot name it, and the MCP
//!   handlers ask it only for a stdio session.
//! - A remote `tool` call a server answers is never routed again. It comes
//!   in through `remote_ctl`, and `McpServer::remote_tool` runs the verb
//!   cores on the server's own engine directly, so a server never forwards a
//!   forwarded call, whatever sources it has itself.
//!
//! The pure decisions live in `crystalline_remote::mounts`; this module
//! reads the names out of the engine's own params (`DomainArgs`), which only
//! this crate can name.
//!
//! **Limits** ([`crystalline_remote::Limits`], one set per source set). A
//! call for one domain waits at most [`crystalline_remote::ONE_DOMAIN_LIMIT`]
//! for its source, and a verb that runs long on the server ([`LONG_TOOLS`],
//! a file transfer) [`crystalline_remote::CTL_TIMEOUT`]. A call over all
//! domains waits at most `remote.deadline_ms` for each source, except a sweep
//! (`evolve_engrams`, `reflect`), whose server part waits the long limit as
//! the sweep of one source does. A caller's own deadline (the recall hook's)
//! shortens any of them. Whatever the limit, the connect has
//! `remote.deadline_ms` of its own, so a server that cannot be reached fails
//! within it and opens its down window; a server that took the call and
//! answered too slowly fails that call only. A source inside its down window
//! is skipped at once and named; nothing is ever queued for later.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crystalline_remote::{
    CTL_TIMEOUT, ForwardedAgent, MountTable, NameMap, Part, RemoteFailure, Route, SourceSet,
    ToolShape, attach_row_urls, merge_evolve, merge_list_domains, merge_recent, merge_reflect,
    merge_search, missing_from, missing_from_evolve, part_request_limit, seconds, translate_answer,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::engine::{
    EVOLVE_DEFAULT_LIMIT, EVOLVE_MAX_LIMIT, Engine, EngineError, MAX_PAGE_LIMIT,
    SEARCH_DEFAULT_LIMIT,
};

/// The tools that change content: refused on a read-only instance for a
/// mounted domain too, as they are for a local one (the two Reflection
/// writers are hidden there).
pub(crate) const WRITE_TOOLS: &[&str] = &[
    "write_engram",
    "edit_engram",
    "split_engram",
    "delete_engram",
    "move_engram",
    "write_reflection",
    "discuss",
    "share_changes",
    "resolve_conflict",
    "withdraw_proposal",
    "discard_changes",
];
use crate::params::*;

/// The forwarded verbs that run long on the server and so wait the long limit
/// ([`crystalline_remote::Limits::long`]): a move that rewrites links, a
/// split, a validation or schema inference over a domain, a vocabulary
/// count, the Reflection writers, the two sweeps, the three collaboration
/// verbs that talk to GitHub on the server (a share, a pull, a withdrawal
/// that closes and re-bases proposals), and `add_domain`, whose team mode
/// clones a repository there.
pub const LONG_TOOLS: &[&str] = &[
    "share_changes",
    "update_domain",
    "withdraw_proposal",
    "move_engram",
    "split_engram",
    "validate_engrams",
    "infer_schema",
    "vocabulary",
    "write_reflection",
    "discuss",
    crate::EVOLVE_TOOL_NAME,
    "reflect",
    "add_domain",
];

/// The tools that take `server`, a connected source by its name or
/// [`crystalline_remote::LOCAL_PLACE`] for this machine: they create
/// something or are about an instance, so no domain they name says where
/// they go, or they pick one of two domains of one name (Task 15).
pub const PLACED_TOOLS: &[&str] = &["add_domain", "configure", "remove_domain"];

/// The tools that manage a domain by its name and so ask which one is meant
/// when the name stands for a mount and for this machine's own domain the
/// mount hides ([`place_choice`]); `server` picks one without the question.
pub const PICKED_TOOLS: &[&str] = &["remove_domain", "configure"];

/// The connected server a call names in `server`, for a tool that takes one.
pub fn server_of<'a>(tool: &str, args: &'a Value) -> Option<&'a str> {
    if !PLACED_TOOLS.contains(&tool) {
        return None;
    }
    args.get("server").and_then(Value::as_str)
}

/// The tools a run (a request under a read limit) may send to a mounted
/// domain its limit admits: the reads of engrams and pages. Everything else
/// a run does on a connected domain is refused. The two sweeps,
/// `reflect` and `evolve_engrams`, are a run's own work list and stay on
/// this machine: a run works only on its own domains.
pub const RUN_READ_TOOLS: &[&str] = &[
    "read_engram",
    "search_engrams",
    "build_context",
    "browse_domain",
    "recent_activity",
    "list_domains",
    "vocabulary",
    "validate_engrams",
    "infer_schema",
    "read_reflection",
];

/// What a run is told when it writes into a connected domain.
pub const RUN_WRITES_ONLY: &str = "a run writes only into the domains it works on";

/// What a run is told when it would act on a connected server in any other
/// way than reading: share, update, settle or discard there, configure,
/// provision, add or remove a domain, or name a server.
pub const RUN_SERVER_REFUSAL: &str =
    "a run only reads the connected domains it may reach; it cannot act on a connected server";

/// What a run is told of a mounted domain its read limit does not admit.
pub fn out_of_reach_sentence(local: &str, source: &str) -> String {
    format!("'{local}' comes from {source}; this run may not reach it")
}

/// What a run is told when a sweep (`reflect`, `evolve_engrams`) names a
/// mounted domain its limit admits: it reads that domain, but a run works
/// only on its own domains.
pub fn run_sweep_sentence(local: &str, source: &str) -> String {
    format!("'{local}' comes from {source}; a run reads it but does not reflect or evolve it")
}

/// What a run is told when it names a skill that a connected domain ships.
pub fn run_skill_sentence(name: &str, local: &str, source: &str) -> String {
    format!(
        "the skill '{name}' comes from '{local}' on {source}; a run does not read the skills of connected domains"
    )
}

/// What a run's call may do on the connected servers
/// ([`run_routing`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunRouting {
    /// It may be routed: a read whose every mounted domain the limit
    /// admits. [`routed`] narrows it to those domains.
    Route,
    /// It stays on this machine: it names no mounted domain.
    Local,
    /// It is refused, in this sentence.
    Refused(String),
}

/// What the call `tool` with `args`, made under the read limit `limit`,
/// may do on the connected servers `sources`: a read routes when every
/// mounted domain it names is admitted (`limit.mounts`; a call over all
/// domains reaches only the admitted ones), a write into a mounted domain
/// is refused with [`RUN_WRITES_ONLY`], any other act on a server with
/// [`RUN_SERVER_REFUSAL`], and a mounted domain the limit does not admit
/// with [`out_of_reach_sentence`].
pub fn run_routing(
    sources: &SourceSet,
    limit: &crate::read_limit::Limit,
    tool: &str,
    args: &Value,
) -> RunRouting {
    if server_of(tool, args).is_some_and(|server| server != crystalline_remote::LOCAL_PLACE) {
        return RunRouting::Refused(RUN_SERVER_REFUSAL.to_string());
    }
    let Ok(named) = named_domains(tool, args) else {
        // The local handler gives the argument error.
        return RunRouting::Local;
    };
    let mounted: Vec<(String, String)> = named
        .iter()
        .filter_map(|domain| sources.holder_of(domain).map(|s| (domain.clone(), s)))
        .collect();
    let Some((first, source)) = mounted.first() else {
        // Nothing mounted named: an all-domains read may still reach the
        // admitted ones.
        let admits = limit.mounts.as_ref().is_some_and(|m| !m.is_empty());
        return if admits && RUN_READ_TOOLS.contains(&tool) && named.is_empty() {
            RunRouting::Route
        } else {
            RunRouting::Local
        };
    };
    // The collaboration tools are writes too, of the server's own shared
    // state: they get the sentence for an act on a server.
    if matches!(
        shape_of(tool),
        Some(ToolShape::Collab | ToolShape::LocalOnly)
    ) {
        return RunRouting::Refused(RUN_SERVER_REFUSAL.to_string());
    }
    if WRITE_TOOLS.contains(&tool) {
        return RunRouting::Refused(RUN_WRITES_ONLY.to_string());
    }
    let admitted = limit.mounts.clone().unwrap_or_default();
    if let Some((local, source)) = mounted.iter().find(|(d, _)| !admitted.contains(d)) {
        return RunRouting::Refused(out_of_reach_sentence(local, source));
    }
    // Every mounted domain named is admitted: a read routes, a sweep is
    // told the run reads it but does not work on it, and anything else is
    // an act on the server.
    if RUN_READ_TOOLS.contains(&tool) {
        RunRouting::Route
    } else if tool == "reflect" || tool == crate::EVOLVE_TOOL_NAME {
        RunRouting::Refused(run_sweep_sentence(first, source))
    } else {
        RunRouting::Refused(RUN_SERVER_REFUSAL.to_string())
    }
}

/// [`MountTable`] narrowed to the mounted domains a run's limit admits
/// (`admitted`, this machine's names): a call over all domains asks only
/// the sources that hold one of them, and names only those.
fn narrowed(table: &MountTable, admitted: &HashSet<String>) -> MountTable {
    let mut table = table.clone();
    table.mounts.retain(|m| admitted.contains(&m.local));
    table
}

/// What a run's call reads in place of the answer of `source`, a server
/// that did not confirm it applied the run's limit: the server's version
/// is older than 0.39.0.
fn older_run_failure(failure: &RemoteFailure) -> bool {
    matches!(failure, RemoteFailure::Refused(text) if text == crystalline_remote::RUN_LIMIT_NOT_APPLIED)
}

/// The tools the server's ctl route accepts: its `REMOTE_TOOLS`, the fifteen
/// engine verbs, the four Reflection tools and `engram_facts`. A call is
/// forwarded only when [`shape_of`] gives its tool a shape, which
/// `engram_facts` never has.
pub const FORWARDED_TOOLS: &[&str] = crate::remote_ctl::REMOTE_TOOLS;

/// How a tool reaches domains, `None` for one the router leaves alone.
pub fn shape_of(tool: &str) -> Option<ToolShape> {
    Some(match tool {
        "write_engram" | "read_engram" | "edit_engram" | "split_engram" | "delete_engram"
        | "browse_domain" | "validate_engrams" | "infer_schema" | "vocabulary" => {
            ToolShape::OneDomain
        }
        "search_engrams" | "recent_activity" | "list_domains" => ToolShape::AllDomains,
        t if t == crate::EVOLVE_TOOL_NAME => ToolShape::AllDomains,
        "read_reflection" | "write_reflection" | "discuss" => ToolShape::OneDomain,
        "reflect" => ToolShape::AllDomains,
        "build_context" => ToolShape::Anchored,
        "move_engram" => ToolShape::Move,
        "share_changes" | "update_domain" | "origin_status" | "resolve_conflict"
        | "withdraw_proposal" | "discard_changes" => ToolShape::Collab,
        "configure" | "provision" | "skills" | "add_domain" | "remove_domain" => {
            ToolShape::LocalOnly
        }
        _ => return None,
    })
}

fn names_of<P: DomainArgs + DeserializeOwned>(args: &Value) -> anyhow::Result<Vec<String>> {
    let mut params: P = serde_json::from_value(args.clone())
        .map_err(|e| anyhow::anyhow!("invalid arguments: {e}"))?;
    let seen = RefCell::new(Vec::new());
    params.localize_domains(&|name: &str| {
        seen.borrow_mut().push(name.to_string());
        name.to_string()
    });
    let mut names = seen.into_inner();
    names.dedup();
    Ok(names)
}

/// Every domain a call names, in the order its params carry them, read
/// through the params' own `DomainArgs` so a new field is never missed.
pub fn named_domains(tool: &str, args: &Value) -> anyhow::Result<Vec<String>> {
    match tool {
        "write_engram" => names_of::<WriteParams>(args),
        "read_engram" => names_of::<ReadParams>(args),
        "edit_engram" => names_of::<EditParams>(args),
        "split_engram" => names_of::<SplitParams>(args),
        "delete_engram" => names_of::<DeleteParams>(args),
        "move_engram" => names_of::<MoveParams>(args),
        "browse_domain" => names_of::<BrowseParams>(args),
        "validate_engrams" => names_of::<ValidateParams>(args),
        "infer_schema" => names_of::<InferParams>(args),
        "vocabulary" => names_of::<VocabularyParams>(args),
        "search_engrams" => names_of::<SearchParams>(args),
        "recent_activity" => names_of::<RecentParams>(args),
        "build_context" => names_of::<ContextParams>(args),
        t if t == crate::EVOLVE_TOOL_NAME => names_of::<EvolveParams>(args),
        "share_changes" => names_of::<ShareChangesParams>(args),
        "update_domain" => names_of::<UpdateDomainParams>(args),
        "origin_status" => names_of::<OriginStatusParams>(args),
        "resolve_conflict" => names_of::<ResolveConflictParams>(args),
        "withdraw_proposal" => names_of::<WithdrawProposalParams>(args),
        "discard_changes" => names_of::<DiscardChangesParams>(args),
        "remove_domain" => names_of::<RemoveDomainParams>(args),
        "provision" => names_of::<ProvisionParams>(args),
        "configure" => names_of::<ConfigureParams>(args),
        "reflect" => names_of::<ReflectParams>(args),
        "read_reflection" => names_of::<ReadReflectionParams>(args),
        "write_reflection" => names_of::<WriteReflectionParams>(args),
        "discuss" => names_of::<DiscussParams>(args),
        _ => Ok(Vec::new()),
    }
}

/// Where a call goes.
pub fn plan(tool: &str, args: &Value, table: &MountTable) -> anyhow::Result<Route> {
    let Some(shape) = shape_of(tool) else {
        return Ok(Route::Local);
    };
    let named = named_domains(tool, args)?;
    Ok(table.route_at(tool, shape, &named, server_of(tool, args)))
}

/// The args of a call to one source, in that source's names (outbound
/// translation). The keys are exactly the `domain_args!` fields of
/// `crates/engine/src/params.rs`: `domain`, `destination_domain`, `domains`,
/// `identifier`, `anchor`, `successor`.
///
/// A `domains` filter keeps only this source's domains. When it keeps none
/// of them, or with `whole_source` and no filter, it names every domain this
/// source mounts here: a domain the source offers that is skipped here, or
/// one of this machine's own names, never reaches the server.
pub fn forwarded_args(args: &Value, names: &NameMap, whole_source: bool) -> Value {
    let mut args = args.clone();
    let Some(obj) = args.as_object_mut() else {
        return args;
    };
    // Where the call goes was decided here: a server never reads `server`.
    obj.remove("server");
    for key in ["domain", "destination_domain"] {
        if let Some(Value::String(s)) = obj.get_mut(key)
            && let Some(remote) = names.to_remote.get(s.as_str())
        {
            *s = remote.clone();
        }
    }
    for key in ["identifier", "anchor", "successor"] {
        if let Some(Value::String(s)) = obj.get_mut(key) {
            *s = crystalline_remote::translate_address_to(s, &names.to_remote);
        }
    }
    let asked: Vec<String> = obj
        .get("domains")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !asked.is_empty() || whole_source {
        let kept: Vec<Value> = asked
            .iter()
            .filter_map(|d| names.to_remote.get(d))
            .map(|r| json!(r))
            .collect();
        let domains = if kept.is_empty() {
            names.to_remote.values().map(|r| json!(r)).collect()
        } else {
            kept
        };
        obj.insert("domains".into(), Value::Array(domains));
    }
    args
}

/// Why a routed call did not answer.
#[derive(Debug)]
pub enum RouteError {
    /// Refused here, before any source was asked (a move between sources, a
    /// collaboration call across two places, a machine-local tool on a
    /// mounted domain).
    Refused(String),
    /// The source that holds the domain did not answer with a result: it
    /// refused in its own words, could not be reached, or the sign-in to it
    /// is gone.
    Source {
        /// The source.
        source: String,
        /// The domain the call named.
        domain: String,
        /// What happened.
        failure: RemoteFailure,
    },
    /// The local part failed, or this machine refused the call itself in
    /// the words and shape a local call gets (a write on a read-only
    /// instance).
    Local(anyhow::Error),
    /// The connected server a call named in `server` did not answer with a
    /// result (Task 15): no domain is involved, so the sentence names the
    /// server and the tool.
    Place {
        /// The source.
        source: String,
        /// The tool.
        tool: String,
        /// What happened.
        failure: RemoteFailure,
    },
    /// A call that manages a domain by a name that stands for two: `source`'s
    /// domain mounted under it and this machine's own domain it hides. Said
    /// where nobody can be asked; an MCP session asks which one is meant.
    Ambiguous {
        /// The name.
        domain: String,
        /// The source whose mount has it.
        source: String,
    },
}

impl std::fmt::Display for RouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RouteError::Refused(text) => f.write_str(text),
            // The server's refusal or argument error, word for word.
            RouteError::Source {
                failure: RemoteFailure::Refused(text) | RemoteFailure::Invalid(text),
                ..
            } => f.write_str(text),
            RouteError::Source {
                source,
                domain,
                failure: RemoteFailure::Unreachable { url, detail, .. },
            } => write!(f, "{}", unreachable(source, domain, url, detail)),
            // Up and slow: that call failed, the domain stays available.
            RouteError::Source {
                source,
                domain,
                failure: RemoteFailure::Slow { url, after, .. },
            } => write!(
                f,
                "{source} ({url}) took the call for '{domain}' but did not answer within {}; \
                 it is up and its domains stay available, so ask again",
                seconds(*after)
            ),
            RouteError::Source {
                source,
                domain,
                failure: RemoteFailure::TimedOut { url, after, .. },
            } => write!(
                f,
                "{}",
                unreachable(
                    source,
                    domain,
                    url,
                    &format!("it did not answer within {}", seconds(*after))
                )
            ),
            // A write that went out and was never answered: what may have
            // happened and how to check, in the source's own sentence.
            RouteError::Source {
                failure: failure @ RemoteFailure::Unanswered(_),
                ..
            } => write!(f, "{failure}"),
            // The source was never asked: this process was still starting,
            // so nothing about the source failed.
            RouteError::Source {
                source,
                domain,
                failure: RemoteFailure::Starting { .. },
            } => write!(
                f,
                "{source} was not asked yet: this process was still setting up its network \
                 connection. '{domain}' comes from {source}; ask again and the next call reaches it"
            ),
            RouteError::Source {
                source,
                domain,
                failure,
            } => write!(
                f,
                "{failure}. '{domain}' comes from {source}, and it is not available until {source} answers again"
            ),
            RouteError::Local(e) => write!(f, "{e:#}"),
            RouteError::Place {
                source,
                tool,
                failure,
            } => f.write_str(&place_failure(source, tool, failure)),
            RouteError::Ambiguous { domain, source } => write!(
                f,
                "'{domain}' names two domains: this machine's own '{domain}', hidden while {source} is connected, and the one on {source}. Say which one you mean with server: \"local\" for this machine's copy or server: \"{source}\" for the one on {source}"
            ),
        }
    }
}

/// What a call that named a connected server reads when that server did not
/// answer with a result: its refusal word for word, and otherwise one
/// sentence that names the server and says what changed (nothing, unless
/// the server took a change and never answered, which its own sentence
/// says).
fn place_failure(source: &str, tool: &str, failure: &RemoteFailure) -> String {
    let unreachable = |url: &str, cause: &str| {
        format!(
            "{source} cannot be reached right now (check the VPN or the network), so {tool} did not reach {source} at {url} ({cause}) and nothing changed; it recovers by itself once the server answers again"
        )
    };
    match failure {
        RemoteFailure::Refused(text) | RemoteFailure::Invalid(text) => text.clone(),
        RemoteFailure::Unreachable { url, detail, .. } => unreachable(url, detail),
        RemoteFailure::TimedOut { url, after, .. } => unreachable(
            url,
            &format!("it did not answer within {}", seconds(*after)),
        ),
        RemoteFailure::Slow { url, after, .. } => format!(
            "{source} ({url}) took {tool} but did not answer within {}; it is up, so ask again",
            seconds(*after)
        ),
        RemoteFailure::Starting { .. } => format!(
            "{source} was not asked yet: this process was still setting up its network connection; ask again and the next call reaches it"
        ),
        other => other.to_string(),
    }
}

impl std::error::Error for RouteError {}

/// What a call for one domain answers when its source cannot be reached:
/// the source, its address and the likely cause, and that it recovers by
/// itself. Every part is this machine's own words.
fn unreachable(source: &str, domain: &str, url: &str, cause: &str) -> String {
    format!(
        "{source} cannot be reached right now (check the VPN or the network); its domains are \
         unavailable. '{domain}' comes from {source} at {url} ({cause}); it recovers by itself \
         once the server answers again"
    )
}

/// Install this machine's sources on `engine`, from `<state_dir>/remote` and
/// the environment, even when there are none yet: a later `connect` then
/// reaches a running daemon through `sources_reload` or its poller. Nothing
/// happens when the state directory cannot be resolved. A daemon calls this
/// only after it finished a rename an earlier run left half done, because
/// that recovery reads names the mount table would otherwise hide.
pub fn install_sources(engine: &Engine) {
    let Ok(dir) = crystalline_remote::remote_dir() else {
        return;
    };
    let set = SourceSet::load(
        dir,
        engine.local_domains(),
        crystalline_core::secret_env::process_var,
    )
    .with_connect_limit(Duration::from_millis(engine.config().remote_deadline_ms()));
    engine.set_sources(Arc::new(set));
}

/// What `status` says about every source: its record, its last failure, its
/// names, and the local domains it hides.
pub fn sources_status(engine: &Arc<Engine>) -> Value {
    let Some(sources) = engine.sources() else {
        return json!([]);
    };
    let table = sources.table();
    let failures = sources.failures();
    let details = sources.failure_details();
    Value::Array(
        sources
            .records()
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "url": s.url,
                    "account": s.account,
                    "kind": s.kind.as_str(),
                    "from_env": s.from_env,
                    "failure": failures.get(&s.name),
                    // What the server itself wrote, for a person reading
                    // `status` or `doctor`; never part of an agent's answer.
                    "failure_detail": details.get(&s.name),
                    "mounts": table
                        .of_source(&s.name)
                        .map(|m| json!({
                            "local": m.local,
                            "remote": m.remote,
                            "replaces_local": m.replaces_local,
                        }))
                        .collect::<Vec<_>>(),
                    "skipped": table
                        .skipped
                        .iter()
                        .filter(|k| {
                            k.source == s.name
                                && k.reason != crystalline_remote::SkipReason::NotChosen
                        })
                        .map(|k| json!({
                            "remote": k.remote,
                            "kept_by": k.kept_by,
                            "reason": match k.reason {
                                crystalline_remote::SkipReason::SameDomain => "same_domain",
                                crystalline_remote::SkipReason::InvalidName => "invalid_name",
                                crystalline_remote::SkipReason::NotChosen => "not_chosen",
                            },
                        }))
                        .collect::<Vec<_>>(),
                    "shadowed": table
                        .shadowed
                        .iter()
                        .filter(|h| h.source == s.name)
                        .map(|h| json!({
                            "local": h.local,
                            "reason": match h.reason {
                                crystalline_remote::HiddenReason::Copy => "copy",
                                crystalline_remote::HiddenReason::Collision => "collision",
                            },
                            "by": h.by,
                        }))
                        .collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// Route one call. `None` when it is a local call (or this machine has no
/// sources), and the caller runs its own local path exactly as before.
pub async fn routed(
    engine: &Arc<Engine>,
    tool: &str,
    args: &Value,
    agent: &ForwardedAgent,
    deadline: Option<Duration>,
) -> Option<Result<Value, RouteError>> {
    let server = server_of(tool, args);
    // `local` is this machine: the call stays here.
    if server == Some(crystalline_remote::LOCAL_PLACE) {
        return None;
    }
    // A call that names a server is never answered here, not even on a
    // machine with no source: that name is no place this machine knows.
    let sources = match engine.sources() {
        Some(sources) if !sources.is_empty() => sources,
        _ => {
            return server.map(|server| {
                Err(RouteError::Refused(crystalline_remote::no_server_sentence(
                    server,
                )))
            });
        }
    };
    // A hand edit of config.yaml (a domain added, renamed or removed) shows
    // in the table before this call is planned.
    sync_local(engine, &sources).await;
    let mut table = sources.routing_table();
    // A run reaches only the mounted domains its read limit admits, and
    // sends that limit with each call, so the server narrows its answer to
    // them as well (the same decision the session's gate makes).
    let run = crate::read_limit::current();
    if let Some(limit) = &run {
        match run_routing(&sources, limit, tool, args) {
            RunRouting::Route => {}
            RunRouting::Local => return None,
            RunRouting::Refused(text) => return Some(Err(RouteError::Refused(text))),
        }
        table = Arc::new(narrowed(&table, &limit.mounts.clone().unwrap_or_default()));
    }
    let run_agent = |names: &NameMap| ForwardedAgent {
        run_limit: run
            .as_ref()
            .map(|_| names.to_remote.values().cloned().collect()),
        ..agent.clone()
    };
    // One name, two domains: a call that manages one says which.
    if server.is_none()
        && PICKED_TOOLS.contains(&tool)
        && let Ok(named) = named_domains(tool, args)
        && let [name] = named.as_slice()
        && let Some((mount, _)) = table.ambiguous(name)
    {
        return Some(Err(RouteError::Ambiguous {
            domain: name.clone(),
            source: mount.source.clone(),
        }));
    }
    let route = plan(tool, args, &table).ok()?;
    match route {
        Route::Local => None,
        Route::Refused(text) => Some(Err(RouteError::Refused(text))),
        // A call that creates something on a server or is about its
        // instance: no domain says where it goes, the server named does.
        Route::Remote { source }
            if server.is_some()
                && named_domains(tool, args).is_ok_and(|named| named.is_empty()) =>
        {
            Some(placed(engine, &sources, tool, args, agent, deadline, source).await)
        }
        Route::Remote { source } => {
            let names = table.names(&source);
            let named = named_domains(tool, args).unwrap_or_default();
            let domain = named
                .iter()
                .find(|d| names.to_remote.contains_key(*d))
                .cloned()
                .unwrap_or_default();
            // Every name the call carries must be this source's: a second
            // domain is never sent to a server under this machine's name.
            if let Some(other) = named.iter().find(|d| !names.to_remote.contains_key(*d)) {
                return Some(Err(RouteError::Refused(format!(
                    "this call names '{domain}', a domain from {source}, and also '{other}', \
                     which is not; a call for a domain from {source} names only that \
                     server's domains, so ask about each domain in a call of its own"
                ))));
            }
            // This machine's own refusal, in the shape a local write gets.
            if engine.read_only() && (WRITE_TOOLS.contains(&tool) || tool == "remove_domain") {
                return Some(Err(RouteError::Local(EngineError::ReadOnly.into())));
            }
            let forwarded = forwarded_args(args, &names, false);
            let transfer = file_transfer(tool, args);
            // A verb that runs long on the server and a file transfer get the
            // long limit: a sweep or a move with many links runs long there,
            // and a full-size file over a slow uplink outlasts ten seconds
            // (the proxy allows two minutes).
            let limits = sources.limits();
            let own = if LONG_TOOLS.contains(&tool) || transfer.is_some() {
                limits.long
            } else {
                limits.one_domain
            };
            let limit = deadline.map_or(own, |d| d.min(own));
            // Running out of time on one file says nothing about the source,
            // so a file transfer never opens the down window (as
            // `Connection::file_within`); a refused connection still counts.
            let budget = if transfer.is_some() {
                crystalline_remote::Budget::Cut
            } else {
                crystalline_remote::Budget::of(limit, own)
            };
            let started = std::time::Instant::now();
            if let Some(transfer) = transfer {
                // An older server ignores the fields that make this a file;
                // with a title beside them it would write an engram instead.
                // The status question has a short cut of its own, taken from
                // the transfer's limit, and its timeout refuses the transfer
                // without marking the source down.
                let asked = limit.min(limits.one_domain);
                match sources
                    .takes_agent_files(&source, asked, crystalline_remote::Budget::Cut)
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        let url = sources
                            .source_url(&source)
                            .filter(|url| !url.is_empty())
                            .unwrap_or_else(|| source.clone());
                        return Some(Err(RouteError::Refused(older_server_sentence(
                            &url, transfer,
                        ))));
                    }
                    Err(failure) => {
                        return Some(Err(RouteError::Source {
                            source,
                            domain,
                            failure: within(failure, asked, limits.connect),
                        }));
                    }
                }
            }
            // A guard the caller asked for is never dropped without a word:
            // a server older than the release that takes it would ignore
            // `expected_checksum` and write last-write-wins. One that names
            // no version is refused the same way rather than trusted.
            //
            // The status question's time is not taken from the write: once it
            // is answered the write gets its own full limit, as if it had been
            // sent at once. A caller's own deadline still bounds both.
            let mut gate_spent = std::time::Duration::ZERO;
            if guards_a_write(tool, args) {
                let asked_at = std::time::Instant::now();
                let asked = limit
                    .saturating_sub(started.elapsed())
                    .min(limits.one_domain);
                match sources
                    .server_version(&source, asked, crystalline_remote::Budget::Cut)
                    .await
                {
                    Ok(version)
                        if version.as_deref().is_some_and(|v| {
                            crystalline_remote::version_at_least(
                                v,
                                crystalline_remote::WRITE_CHECKSUM_RELEASE,
                            )
                        }) =>
                    {
                        if deadline.is_none() {
                            gate_spent = asked_at.elapsed();
                        }
                    }
                    Ok(version) => {
                        let url = sources
                            .source_url(&source)
                            .filter(|url| !url.is_empty())
                            .unwrap_or_else(|| source.clone());
                        return Some(Err(RouteError::Refused(unguarded_server_sentence(
                            &url,
                            version.as_deref(),
                        ))));
                    }
                    Err(failure) => {
                        return Some(Err(RouteError::Source {
                            source,
                            domain,
                            failure: within(failure, asked, limits.connect),
                        }));
                    }
                }
            }
            let left = limit.saturating_sub(started.elapsed().saturating_sub(gate_spent));
            // A caller's shorter budget running out says nothing about the
            // source, so it never opens the down window (Budget::Cut), and
            // neither does a file transfer's.
            let answer = sources
                .forward_as(&source, tool, forwarded, &run_agent(&names), left, budget)
                .await;
            Some(match answer {
                Ok(mut value) => {
                    attach_row_urls(&mut value);
                    translate_answer(&mut value, &names);
                    // Only once the server answered that it removed the
                    // domain does this machine look again, so the mount goes
                    // at once; a failed call changes nothing here.
                    if tool == "remove_domain" {
                        unmounted_here(&sources, &source, &domain, &mut value).await;
                    }
                    Ok(value)
                }
                // A server older than 0.39.0 does not take this tool from a
                // connected machine: say what that means and where to do it
                // meanwhile, instead of its allow-list sentence.
                Err(RemoteFailure::Refused(text))
                    if COLLAB_TOOLS_039.contains(&tool)
                        && text
                            == format!("the tool '{tool}' {}", crate::remote_ctl::NOT_REMOTE) =>
                {
                    let page = sources.source_url(&source).and_then(|url| {
                        let remote = names.remote_of(&domain).unwrap_or(&domain);
                        crate::web_url::public_source_address(&url, remote).1
                    });
                    Err(RouteError::Refused(older_collab_sentence(
                        &domain,
                        &source,
                        tool,
                        page.as_deref(),
                    )))
                }
                Err(failure) if older_run_failure(&failure) => Err(RouteError::Refused(
                    crate::engine::older_server_run_sentence(&domain, &source),
                )),
                Err(failure) => Err(RouteError::Source {
                    source,
                    domain,
                    failure: within(failure, limit, limits.connect),
                }),
            })
        }
        Route::FanOut {
            local,
            sources: asked,
        } => {
            // A sweep's server part waits the long limit, as the sweep of
            // one source does; every other part `remote.deadline_ms`.
            let own = if tool == crate::EVOLVE_TOOL_NAME || tool == "reflect" {
                sources.limits().long
            } else {
                Duration::from_millis(engine.config().remote_deadline_ms())
            };
            let deadline = deadline.map_or(own, |d| d.min(own));
            // The recall's 700 ms is a cut inside the configured deadline: a
            // source still answering when it ends is not counted as down.
            let budget = crystalline_remote::Budget::of(deadline, own);
            Some(
                fan_out(
                    engine,
                    &sources,
                    &table,
                    tool,
                    args,
                    agent,
                    run.is_some(),
                    local,
                    asked,
                    deadline,
                    budget,
                )
                .await,
            )
        }
    }
}

/// Which way a file moves in a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Transfer {
    /// An agent sends a file: `write_engram` with `path`, `write_reflection`
    /// `write_asset`.
    Upload,
    /// An agent reads a file by its `assets/` path.
    Download,
}

/// Whether this call moves a file, and which way. Only the cases an older
/// server would misread: the write verbs with the fields that make them
/// uploads, and the read verbs on an `assets/` path.
fn file_transfer(tool: &str, args: &Value) -> Option<Transfer> {
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    match tool {
        "write_engram" if args.get("path").is_some_and(|p| !p.is_null()) => Some(Transfer::Upload),
        "write_reflection" if text("action") == Some("write_asset") => Some(Transfer::Upload),
        "read_engram" => text("identifier")
            .and_then(crate::engine::attachment_identifier)
            .map(|_| Transfer::Download),
        "read_reflection" if args.get("query").is_none_or(Value::is_null) => text("path")
            .and_then(crate::engine::attachment_identifier)
            .map(|_| Transfer::Download),
        _ => None,
    }
}

/// What an agent reads when the server behind its call predates agent files.
fn older_server_sentence(url: &str, transfer: Transfer) -> String {
    let what = match transfer {
        Transfer::Upload => "take files from agents",
        Transfer::Download => "hand files to agents",
    };
    format!(
        "The server at {url} runs an older Crystalline that cannot {what} yet; update it to {} or later.",
        crystalline_remote::AGENT_FILES_RELEASE
    )
}

/// The tools a server takes from a connected machine since 0.39.0: the six
/// collaboration tools, `configure`, `skills`, `provision`, `add_domain`
/// and `remove_domain`.
const COLLAB_TOOLS_039: &[&str] = &[
    "share_changes",
    "update_domain",
    "origin_status",
    "resolve_conflict",
    "withdraw_proposal",
    "discard_changes",
    "configure",
    "skills",
    "provision",
    "add_domain",
    "remove_domain",
];

/// A call that named a connected server in `server` and no domain
/// (`add_domain`, a bare `configure`), sent to that server as the
/// connected account, which decides every right. `add_domain` waits the
/// long limit, since a team domain is cloned there. After the server
/// answered that it created a domain, this machine reads that server's
/// routing again so the new domain is mounted at once, and the answer names
/// it by its name here; a call that failed changes nothing here.
async fn placed(
    engine: &Arc<Engine>,
    sources: &Arc<SourceSet>,
    tool: &str,
    args: &Value,
    agent: &ForwardedAgent,
    deadline: Option<Duration>,
    source: String,
) -> Result<Value, RouteError> {
    if tool == "add_domain" && is_folder_add(args) {
        return Err(RouteError::Refused(format!(
            "a folder domain lives on this machine's disk; leave out server, or create a virtual or team domain on {source}"
        )));
    }
    if tool == "add_domain" && engine.read_only() {
        return Err(RouteError::Local(EngineError::ReadOnly.into()));
    }
    let limits = sources.limits();
    let own = if LONG_TOOLS.contains(&tool) {
        limits.long
    } else {
        limits.one_domain
    };
    let limit = deadline.map_or(own, |d| d.min(own));
    let budget = crystalline_remote::Budget::of(limit, own);
    // Nothing to translate: the call names no domain of this machine.
    let forwarded = forwarded_args(args, &crystalline_remote::NameMap::default(), false);
    match sources
        .forward_as(&source, tool, forwarded, agent, limit, budget)
        .await
    {
        Ok(mut value) => {
            if tool == "add_domain" {
                mounted_here(sources, &source, &mut value).await;
            }
            Ok(value)
        }
        Err(RemoteFailure::Refused(text))
            if text == format!("the tool '{tool}' {}", crate::remote_ctl::NOT_REMOTE) =>
        {
            Err(RouteError::Refused(format!(
                "{source} runs an older Crystalline: {tool} on a connected server needs 0.39.0 there."
            )))
        }
        Err(failure) => Err(RouteError::Place {
            source,
            tool: tool.to_string(),
            failure: within(failure, limit, limits.connect),
        }),
    }
}

/// Whether an `add_domain` call asks for a folder domain: neither `repo` nor
/// `virtual`.
fn is_folder_add(args: &Value) -> bool {
    let repo = args.get("repo").is_some_and(|r| !r.is_null());
    let is_virtual = args.get("virtual").and_then(Value::as_bool) == Some(true);
    !repo && !is_virtual
}

/// After `source` created a domain: take it from that source too when this
/// machine takes only chosen domains from it, read that source's routing
/// again, and name the domain in `answer` as this machine mounts it, with
/// the source. A domain the refresh did not mount (the server did not
/// answer it) is named as the server names it, with a note; a name it is
/// not mounted under is never claimed.
async fn mounted_here(sources: &Arc<SourceSet>, source: &str, answer: &mut Value) {
    let Some(remote) = answer
        .get("domain")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return;
    };
    let taking = (sources.clone(), source.to_string(), remote.clone());
    let taken = tokio::task::spawn_blocking(move || {
        let (sources, source, remote) = taking;
        sources.take_domain(&source, &remote)
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    if let Err(e) = taken {
        tracing::warn!("{source}: '{remote}' could not be added to the chosen domains: {e}");
    }
    sources
        .refresh_source(source, sources.limits().one_domain)
        .await;
    let local = sources
        .routing_table()
        .names(source)
        .to_local
        .get(&remote)
        .cloned();
    let Some(obj) = answer.as_object_mut() else {
        return;
    };
    obj.insert("source".into(), json!(source));
    match local {
        Some(local) => {
            if local != remote {
                obj.insert("remote_domain".into(), json!(remote));
            }
            obj.insert("domain".into(), json!(local));
        }
        None => {
            obj.insert(
                "note".into(),
                json!(format!(
                    "'{remote}' was created on {source}; it is not mounted on this machine yet and shows here once a refresh of {source} reaches it"
                )),
            );
        }
    }
}

/// After `source` removed `domain` (this machine's name for it): read that
/// source's routing again so the mount goes at once. While it still shows
/// (the refresh did not reach the server), the answer says so.
async fn unmounted_here(sources: &Arc<SourceSet>, source: &str, domain: &str, answer: &mut Value) {
    sources
        .refresh_source(source, sources.limits().one_domain)
        .await;
    if sources.routing_table().source_of(domain) == Some(source)
        && let Some(obj) = answer.as_object_mut()
    {
        obj.insert(
            "note".into(),
            json!(format!(
                "'{domain}' was removed on {source}; it still shows on this machine until a refresh of {source} reaches it"
            )),
        );
    }
}

/// What an agent reads when the server behind a mounted domain is older than
/// 0.39.0 and does not take `tool` from a connected machine: what is needed,
/// and the domain's page on that server when its address is known.
fn older_collab_sentence(local: &str, source: &str, tool: &str, page: Option<&str>) -> String {
    let needs = format!(
        "'{local}' comes from {source}, which runs an older Crystalline: {tool} on a connected domain needs 0.39.0 there."
    );
    // Only sharing has a page to do it in meanwhile: a skill or a
    // provisioning decision on that server serves no other machine.
    match page {
        Some(page) if !matches!(tool, "skills" | "provision" | "remove_domain") => {
            format!("{needs} Until then, share it in {source}'s web UI: {page}")
        }
        _ => needs,
    }
}

/// Whether this call is a `write_engram` that carries `expected_checksum`.
fn guards_a_write(tool: &str, args: &Value) -> bool {
    tool == "write_engram"
        && args
            .get("expected_checksum")
            .is_some_and(|value| !value.is_null())
}

/// What an agent reads when the server behind a guarded write cannot keep the
/// guard: it is older than [`crystalline_remote::WRITE_CHECKSUM_RELEASE`], or
/// it does not say which version it runs.
fn unguarded_server_sentence(url: &str, version: Option<&str>) -> String {
    let runs = match version {
        Some(version) => format!("runs Crystalline {version}"),
        None => "runs a Crystalline that does not name its version".to_string(),
    };
    let needed = crystalline_remote::WRITE_CHECKSUM_RELEASE
        .strip_suffix(".0")
        .unwrap_or(crystalline_remote::WRITE_CHECKSUM_RELEASE);
    format!(
        "The server at {url} {runs}, which cannot guard a write with expected_checksum; \
         it needs {needed} or newer. Leave expected_checksum out to write without the guard."
    )
}

/// One file of a mounted domain, as its server answered it.
#[derive(Debug)]
pub struct RoutedFile {
    /// The file's bytes.
    pub bytes: Vec<u8>,
    /// Its MIME type, as the server resolved it.
    pub mime: String,
}

/// Read one file of a mounted domain from the source that holds it: an
/// engram attachment (`assets/...`) or a Reflection's file
/// (`reflections/assets/...`), `path` domain-relative. `None` when no source
/// mounts `domain`, and the caller reads its own file as before.
///
/// The server reads the file under the account's own right for its kind
/// (engram rights for an attachment, the Reflection read right for a
/// Reflection's file) and answers its own refusal, which comes back word for
/// word. That includes a Reflection whose home is another instance on the
/// server's shared database (`hosted_elsewhere`): the refusal names that
/// instance, and this machine does not follow it there. A server older than
/// 0.27.0 has no `file` command; that refusal is said in this machine's
/// words and names the version.
///
/// Owner only, as [`routed`]: a stdio session asks, an HTTP session never
/// does.
pub async fn routed_file(
    engine: &Arc<Engine>,
    domain: &str,
    path: &str,
) -> Option<Result<RoutedFile, RouteError>> {
    let sources = engine.sources()?;
    if sources.is_empty() {
        return None;
    }
    sync_local(engine, &sources).await;
    let table = sources.routing_table();
    let source = table.source_of(domain)?.to_string();
    // A run reads a file as it reads the engram that shows it: the one
    // decision, `run_routing`, says whether, and the read carries the
    // limit, this source's names of the mounts the run admits.
    let run = crate::read_limit::current();
    let mut run_limit: Option<Vec<String>> = None;
    if let Some(limit) = &run {
        let read = serde_json::json!({ "identifier": format!("crystalline://{domain}/{path}") });
        match run_routing(&sources, limit, "read_engram", &read) {
            RunRouting::Route => {}
            RunRouting::Local => return None,
            RunRouting::Refused(text) => return Some(Err(RouteError::Refused(text))),
        }
        let admitted = narrowed(&table, &limit.mounts.clone().unwrap_or_default());
        run_limit = Some(admitted.names(&source).to_remote.into_values().collect());
    }
    let names = table.names(&source);
    let remote = names.to_remote.get(domain)?.clone();
    // The mime is this machine's, from the file name, never the server's: it
    // decides whether the bytes are served as text.
    let Some(mime) = file_mime(path) else {
        return Some(Err(RouteError::Refused(format!(
            "'{path}' is not a file a domain keeps: a file lives under assets/ or \
             reflections/assets/ and has a known file type"
        ))));
    };
    // A file has the long limit: a large one over a slow link takes time,
    // and the read runs as a cut that never marks the source down.
    let answer = sources
        .fetch_file(&source, &remote, path, CTL_TIMEOUT, run_limit.as_deref())
        .await;
    let failed = |failure: RemoteFailure| RouteError::Source {
        source: source.clone(),
        domain: domain.to_string(),
        failure,
    };
    Some(match answer {
        Ok(value) => {
            decoded_file(&value, mime).map_err(|text| failed(RemoteFailure::Refused(text)))
        }
        Err(failure) if older_run_failure(&failure) => Err(RouteError::Refused(
            crate::engine::older_server_run_sentence(domain, &source),
        )),
        Err(RemoteFailure::Refused(text)) if is_no_file_command(&text) => {
            let url = sources.source_url(&source).unwrap_or_default();
            Err(RouteError::Refused(format!(
                "{source} at {url} cannot hand out files yet: reading a file of '{domain}' needs \
                 Crystalline 0.27 or newer on that server"
            )))
        }
        Err(failure) => Err(failed(within(
            failure,
            CTL_TIMEOUT,
            sources.limits().connect,
        ))),
    })
}

/// The MIME type of a file of a mounted domain, decided on this machine:
/// `path` (domain-relative) must name a file of either kind
/// (`assets/...` or `reflections/assets/...`) that a domain may hold, and
/// the type comes from its name. `None` for anything else. A server's own
/// word on either is never taken.
pub fn file_mime(path: &str) -> Option<&'static str> {
    let url = crystalline_core::CrystallineUrl {
        domain: String::new(),
        permalink: path.to_string(),
        glob: false,
    };
    let (_, inner) = url.asset_ref()?;
    crystalline_core::validate_asset_path(inner).ok()?;
    // By the domain-relative path, so a skill's markdown file under the
    // domain's own `assets/skills/<name>/` is a file and one under a
    // Reflection's `assets/` is not.
    crystalline_core::asset_mime(path)
}

/// Whether a server's refusal is the one a server without the `file`
/// command answers (0.26 and older): the allow-list's own sentence.
fn is_no_file_command(text: &str) -> bool {
    text == format!(
        "'{}' {}",
        crystalline_remote::FILE_COMMAND,
        crate::remote_ctl::NOT_REMOTE
    )
}

/// A `file` answer's bytes, checked against what it says about them: valid
/// base64, the size it names, and never past the largest file a domain
/// keeps. `mime` is this machine's ([`file_mime`]); the server's is ignored.
fn decoded_file(value: &Value, mime: &'static str) -> Result<RoutedFile, String> {
    use base64::Engine as _;
    let broken = || "the server answered a file this machine cannot read".to_string();
    let size = value["size"].as_u64().ok_or_else(broken)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value["base64"].as_str().ok_or_else(broken)?)
        .map_err(|_| broken())?;
    if bytes.len() as u64 != size || size > crystalline_core::MAX_ATTACHMENT_BYTES {
        return Err(broken());
    }
    Ok(RoutedFile {
        bytes,
        mime: mime.to_string(),
    })
}

/// Read this machine's domains again when the configuration file changed
/// since the last look (a stat, no parse when it did not), on a blocking
/// thread, and hand them to the sources.
pub async fn sync_local(engine: &Arc<Engine>, sources: &Arc<SourceSet>) {
    let path = engine.config_file_path();
    let stamp = tokio::task::spawn_blocking(move || {
        path.and_then(|p| std::fs::metadata(p).ok())
            .map(|m| (m.modified().ok(), m.len()))
    })
    .await
    .unwrap_or(None);
    if !sources.note_config_stamp(stamp) {
        return;
    }
    let reading = engine.clone();
    if let Ok(local) = tokio::task::spawn_blocking(move || reading.local_domains()).await {
        sources.set_local_if_changed(local);
    }
}

/// A timed-out failure names the limit the caller set, not what was left of
/// it once the connection was open. A server that could not be reached
/// ([`RemoteFailure::TimedOut`]) names the shorter of that limit and the
/// connect's own (`connect`), the one that ran out.
fn within(failure: RemoteFailure, limit: Duration, connect: Duration) -> RemoteFailure {
    match failure {
        RemoteFailure::TimedOut { source, url, .. } => RemoteFailure::TimedOut {
            source,
            url,
            after: limit.min(connect.min(crystalline_remote::CONNECT_TIMEOUT)),
        },
        RemoteFailure::Slow { source, url, .. } => RemoteFailure::Slow {
            source,
            url,
            after: limit,
        },
        RemoteFailure::Unanswered(mut write) => {
            if let crystalline_remote::Silence::Waited(after) = &mut write.silence {
                *after = limit;
            }
            RemoteFailure::Unanswered(write)
        }
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
async fn fan_out(
    engine: &Arc<Engine>,
    set: &Arc<SourceSet>,
    table: &MountTable,
    tool: &str,
    args: &Value,
    agent: &ForwardedAgent,
    limited: bool,
    local: bool,
    asked: Vec<String>,
    deadline: Duration,
    budget: crystalline_remote::Budget,
) -> Result<Value, RouteError> {
    let page = args.get("page").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
    let limit_default = if tool == "search_engrams" {
        SEARCH_DEFAULT_LIMIT
    } else {
        EVOLVE_DEFAULT_LIMIT
    };
    let limit_max = if tool == "search_engrams" {
        MAX_PAGE_LIMIT
    } else {
        EVOLVE_MAX_LIMIT
    };
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(limit_default, |l| l as usize)
        .clamp(1, limit_max);
    let paged = tool == "search_engrams" || tool == crate::EVOLVE_TOOL_NAME || tool == "reflect";
    let part_args = |mut a: Value| {
        if paged && let Some(obj) = a.as_object_mut() {
            obj.insert("page".into(), json!(1));
            obj.insert("limit".into(), json!(part_request_limit(page, limit)));
        }
        a
    };
    let named_filter = args
        .get("domains")
        .and_then(Value::as_array)
        .is_some_and(|d| !d.is_empty());

    let mut remote = tokio::task::JoinSet::new();
    let mut spawned = std::collections::BTreeMap::new();
    for source in asked {
        let names = table.names(&source);
        // A part names its source's domains: the ones the filter asked for,
        // or every one this source mounts here, so the source's counts and
        // pages cover exactly the rows shown here. `list_domains` has no
        // filter to name them in; its rows are narrowed below instead.
        let mut forwarded = part_args(forwarded_args(args, &names, tool != "list_domains"));
        // An unnamed `reflect` names the mounted domains only to scope the
        // part: one whose Reflection is off there is left out, as an unnamed
        // queue leaves it out, never refused.
        if tool == "reflect"
            && !named_filter
            && let Some(obj) = forwarded.as_object_mut()
        {
            obj.insert("skip_unavailable".into(), json!(true));
        }
        let set = set.clone();
        let tool = tool.to_string();
        // A run's part carries its limit: this source's names of the
        // domains it admits, the only ones `names` holds.
        let agent = ForwardedAgent {
            run_limit: limited.then(|| names.to_remote.values().cloned().collect()),
            ..agent.clone()
        };
        let asked_name = source.clone();
        let task = remote.spawn(async move {
            let answer = set
                .forward_as(&source, &tool, forwarded, &agent, deadline, budget)
                .await;
            (source, names, answer)
        });
        spawned.insert(task.id(), asked_name);
    }
    // The local part runs while the sources are asked.
    let local_part = if local {
        let mut local_args = part_args(args.clone());
        if named_filter && let Some(obj) = local_args.as_object_mut() {
            let kept: Vec<Value> = args["domains"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d.as_str().is_some_and(|d| table.mount(d).is_none()))
                .cloned()
                .collect();
            obj.insert("domains".into(), Value::Array(kept));
        }
        let local_args = localized_local(engine, tool, local_args).await?;
        let mut value = run_local_part(engine, tool, local_args)
            .await
            .map_err(RouteError::Local)?;
        crate::web_url::attach_template(&mut value, &engine.local_web_base());
        Some(Part {
            source: None,
            answer: value,
        })
    } else {
        None
    };

    let mut parts: Vec<Part> = local_part.into_iter().collect();
    let mut missing = Vec::new();
    let mut answered: Vec<(String, Part)> = Vec::new();
    while let Some(done) = remote.join_next_with_id().await {
        let (source, names, answer) = match done {
            Ok((_, part)) => part,
            // The task asking a source stopped (a panic on this machine):
            // that source is named, never silently left out.
            Err(stopped) => {
                if let Some(source) = spawned.get(&stopped.id()) {
                    missing.push(crystalline_remote::Missing {
                        source: source.clone(),
                        reason: "was not asked to the end (the request stopped on this machine; the next call asks it again)".to_string(),
                        recovers: false,
                    });
                }
                continue;
            }
        };
        match answer {
            Ok(mut value) => {
                attach_row_urls(&mut value);
                if tool == "list_domains"
                    && let Some(rows) = value.get_mut("domains").and_then(Value::as_array_mut)
                {
                    // Only the domains this machine mounts from this source:
                    // a duplicate another source keeps, or one nobody here
                    // mounts, is not listed under its server name.
                    rows.retain(|row| {
                        row.get("name")
                            .and_then(Value::as_str)
                            .is_some_and(|name| names.to_local.contains_key(name))
                    });
                    for row in rows.iter_mut() {
                        row["remote_name"] = row["name"].clone();
                        // A server's path means nothing on this machine.
                        row["path"] = Value::Null;
                        // Nor does whether that server hosts it: this
                        // machine never does, and the row names its server.
                        row["hosted_here"] = json!(false);
                        row["server"] = json!(source);
                        if let Some(host) = row.get_mut("host").and_then(Value::as_object_mut) {
                            host.insert("hosted_here".to_string(), json!(false));
                        }
                    }
                }
                translate_answer(&mut value, &names);
                answered.push((
                    source.clone(),
                    Part {
                        source: Some(source),
                        answer: value,
                    },
                ));
            }
            Err(failure) if older_run_failure(&failure) => {
                missing.push(crystalline_remote::Missing {
                    source: source.clone(),
                    reason: OLDER_RUN_REASON.to_string(),
                    recovers: false,
                });
            }
            Err(failure) => {
                let failure = within(failure, deadline, set.limits().connect);
                missing.push(if tool == crate::EVOLVE_TOOL_NAME {
                    let example = names.to_remote.keys().next().map(String::as_str);
                    missing_from_evolve(&source, &failure, example)
                } else {
                    missing_from(&source, &failure)
                });
            }
        }
    }
    // Part order is connect order, whatever order the answers arrived in.
    let order = set.records();
    let position = |name: &str| order.iter().position(|r| r.name == name);
    answered.sort_by_key(|(name, _)| position(name));
    missing.sort_by_key(|m| position(&m.source));
    parts.extend(answered.into_iter().map(|(_, part)| part));
    Ok(match tool {
        "search_engrams" => merge_search(parts, page, limit, &missing),
        "recent_activity" => merge_recent(parts, &missing),
        "list_domains" => merge_list_domains(parts, &missing),
        "reflect" => merge_reflect(parts, page, limit, &missing),
        _ => merge_evolve(parts, page, limit, &missing),
    })
}

/// Why a fan-out of a run leaves out a server too old to apply the run's
/// limit, as the end of a sentence that starts with its name.
const OLDER_RUN_REASON: &str =
    "runs an older Crystalline; this run may not reach its domains until it runs 0.39.0";

/// The local part of a fan-out: the control socket's dispatcher for the
/// fifteen engine verbs, and the engine's own `reflect` for the machine
/// owner (only owner sessions route, decision D8; `dispatch_engine` serves
/// no Reflection tool, and no CLI verb or hook calls one).
async fn run_local_part(engine: &Arc<Engine>, tool: &str, args: Value) -> anyhow::Result<Value> {
    if tool == "reflect" {
        let p: ReflectParams =
            serde_json::from_value(args).map_err(|e| anyhow::anyhow!("invalid arguments: {e}"))?;
        return Ok(engine
            .reflect(&p, &crate::ReflectionCaller::owner())
            .await?);
    }
    crate::client::dispatch_engine(engine, tool, args).await
}

/// The local half of a sweep with every domain it names spelled as the
/// local name, the way the MCP verb cores spell theirs
/// (`Engine::localized_for`): an old name or an alias resolves exactly as on
/// a machine without sources, and a domain being renamed is waited for.
async fn localized_local(engine: &Engine, tool: &str, args: Value) -> Result<Value, RouteError> {
    async fn respelled<P>(engine: &Engine, args: Value) -> Result<Value, RouteError>
    where
        P: DomainArgs + Clone + DeserializeOwned + serde::Serialize,
    {
        let p: P = serde_json::from_value(args)
            .map_err(|e| RouteError::Local(anyhow::anyhow!("invalid arguments: {e}")))?;
        let p = engine
            .localized_for(&p, &crate::scope::Scope::Unrestricted)
            .await
            .map_err(|e| RouteError::Local(e.into()))?;
        serde_json::to_value(p).map_err(|e| RouteError::Local(e.into()))
    }
    match tool {
        "search_engrams" => respelled::<SearchParams>(engine, args).await,
        "recent_activity" => respelled::<RecentParams>(engine, args).await,
        t if t == crate::EVOLVE_TOOL_NAME => respelled::<EvolveParams>(engine, args).await,
        "reflect" => respelled::<ReflectParams>(engine, args).await,
        _ => Ok(args),
    }
}

/// The ctl `tool` command's whole answer, and the in-process CLI's: routed
/// when the call names a mounted domain or all domains, local otherwise. A
/// routed read answers as a local one does: the server's `files` list,
/// which only an MCP session turns into links, is left out.
pub async fn run_tool_routed(
    engine: &Arc<Engine>,
    tool: &str,
    args: Value,
    agent: &ForwardedAgent,
    deadline: Option<Duration>,
) -> anyhow::Result<Value> {
    match routed(engine, tool, &args, agent, deadline).await {
        Some(Ok(mut value)) => {
            if matches!(tool, "read_engram" | "read_reflection")
                && let Some(obj) = value.as_object_mut()
            {
                obj.remove("files");
            }
            Ok(value)
        }
        Some(Err(e)) => Err(anyhow::anyhow!(e.to_string())),
        None => crate::client::dispatch_engine(engine, tool, args).await,
    }
}

/// A control socket `origin_*` command on a mounted domain, as the tool it
/// stands for, sent to the server that holds the domain; `None` for a local
/// domain, a command without a domain, or a machine with no sources, which
/// the command answers itself as before.
///
/// `origin status`, `update`, `share`, `withdraw`, `resolve` and `discard`
/// go as `origin_status`, `update_domain`, `share_changes`,
/// `withdraw_proposal`, `resolve_conflict` and `discard_changes`, so the
/// server decides with the connected account's rights. `origin diff` (and
/// the preview `origin discard` prints first) is the server's own
/// `origin_changes` command, which it runs as the account too.
///
/// A discard is never sent without the person's yes: the CLI asks before it
/// sends the command (`--yes` is that answer given ahead), as it does for a
/// local domain. The server then asks its own question, bound to what the
/// preview showed, and the command answers it with that yes; a change on
/// the server since the preview makes the second round refuse instead.
pub async fn origin_command_routed(
    engine: &Arc<Engine>,
    request: &Value,
) -> Option<Result<Value, RouteError>> {
    let cmd = request.get("cmd").and_then(Value::as_str)?;
    let domain = request.get("domain").and_then(Value::as_str)?;
    let sources = engine.sources()?;
    let source = sources.routing_table().source_of(domain)?.to_string();
    if cmd == "origin_changes" {
        return Some(origin_changes_routed(engine, &sources, domain, request).await);
    }
    let field = |key: &str| request.get(key).cloned().unwrap_or(Value::Null);
    let flag = |key: &str| request.get(key).and_then(Value::as_bool).unwrap_or(false);
    let (tool, args) = match cmd {
        "origin_status" => (
            "origin_status",
            json!({ "domain": domain, "detail": flag("detail"), "diff": flag("diff") }),
        ),
        "origin_update" => ("update_domain", json!({ "domain": domain })),
        "origin_share" => (
            "share_changes",
            json!({
                "domain": domain,
                "title": field("title"),
                "description": field("description"),
                "proposal": field("proposal"),
                "files": field("files"),
                "as_proposal": field("as_proposal"),
            }),
        ),
        "origin_withdraw" => (
            "withdraw_proposal",
            json!({ "domain": domain, "proposal": field("proposal"), "revert": field("revert") }),
        ),
        "origin_resolve" => {
            use base64::Engine as _;
            let content = match request.get("content_b64").and_then(Value::as_str) {
                Some(b64) => match base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                {
                    Some(text) => Some(text),
                    None => {
                        return Some(Err(RouteError::Refused(
                            "invalid content_b64: a merged text for a connected domain must be UTF-8 text".to_string(),
                        )));
                    }
                },
                None => None,
            };
            let resolution = match (request.get("keep").and_then(Value::as_str), &content) {
                (Some(keep), _) => Some(keep.to_string()),
                (None, Some(_)) => Some("merged".to_string()),
                (None, None) => None,
            };
            (
                "resolve_conflict",
                json!({
                    "domain": domain,
                    "path": field("path"),
                    "resolution": resolution,
                    "content": content,
                    "expected_upstream_sha256": field("expected_upstream_sha256"),
                }),
            )
        }
        "origin_discard" => {
            let Some(targets) = request.get("targets").and_then(Value::as_array) else {
                return Some(Err(RouteError::Refused(
                    "invalid targets: expected an array of { path, sha }".to_string(),
                )));
            };
            let mut paths = Vec::new();
            let mut expected = serde_json::Map::new();
            for target in targets {
                let Some(path) = target.get("path").and_then(Value::as_str) else {
                    continue;
                };
                paths.push(json!(path));
                if let Some(sha) = target.get("sha").and_then(Value::as_str) {
                    expected.insert(path.to_string(), json!(sha));
                }
            }
            let args = json!({ "domain": domain, "paths": paths, "expected": expected });
            return match routed(
                engine,
                "discard_changes",
                &args,
                &ForwardedAgent::default(),
                None,
            )
            .await?
            {
                // The person said yes at the CLI before the command was sent.
                Err(RouteError::Source {
                    failure: RemoteFailure::Confirm { question, .. },
                    ..
                }) if question.kind == crate::mcp::DISCARD_KIND => {
                    let agent = ForwardedAgent {
                        confirm: Some(question.as_ref().into()),
                        ..ForwardedAgent::default()
                    };
                    routed(engine, "discard_changes", &args, &agent, None).await
                }
                other => Some(other),
            };
        }
        _ => return None,
    };
    let answer = routed(engine, tool, &args, &ForwardedAgent::default(), None).await?;
    // The status's `connection` is the server's GitHub sign-in, not this
    // machine's: `source` names whose it is, so the CLI says so.
    Some(answer.map(|mut value| {
        if tool == "origin_status"
            && let Some(object) = value.as_object_mut()
        {
            object.insert("source".to_string(), json!(source));
        }
        value
    }))
}

/// A name that stands for two domains, with what a person decides by: this
/// machine's own domain (`local`: its kind, folder and engram count, from
/// [`Engine::local_place_facts`]) and `source`'s domain mounted under the
/// name, by its name there.
#[derive(Debug, Clone)]
pub struct PlaceChoice {
    /// The name.
    pub domain: String,
    /// The source whose mount has it.
    pub source: String,
    /// Its name on the source.
    pub remote: String,
    /// The local domain's facts.
    pub local: Value,
    /// The server's domain's kind (`file`, `team` or `virtual`), when the
    /// server's removal question said it.
    pub server_kind: Option<String>,
    /// Its engram count, when the server's removal question said it.
    pub server_engrams: Option<u64>,
    /// Why the server's domain is not offered: the server refused the
    /// removal for this account, or could not be asked.
    pub server_refused: Option<String>,
    /// Whether that is because the server cannot be reached right now.
    pub server_unreachable: bool,
}

/// The [`PlaceChoice`] for `domain`, when this machine's sources make it a
/// name of two domains ([`crystalline_remote::MountTable::ambiguous`]).
pub async fn place_choice(engine: &Arc<Engine>, domain: &str) -> Option<PlaceChoice> {
    let sources = engine.sources()?;
    if sources.is_empty() {
        return None;
    }
    sync_local(engine, &sources).await;
    let table = sources.routing_table();
    let (mount, _) = table.ambiguous(domain)?;
    let local = engine
        .local_place_facts(domain)
        .await
        .unwrap_or_else(|_| json!({}));
    Some(PlaceChoice {
        domain: domain.to_string(),
        source: mount.source.clone(),
        remote: mount.remote.clone(),
        local,
        server_kind: None,
        server_engrams: None,
        server_refused: None,
        server_unreachable: false,
    })
}

impl PlaceChoice {
    /// The local option, in a person's words.
    pub fn local_option(&self) -> String {
        let kind = self.local["kind"].as_str().unwrap_or("file");
        let place = match self.local["path"].as_str() {
            Some(path) => format!(", in the folder {path}"),
            None if kind == "virtual" => ", in the database".to_string(),
            None => String::new(),
        };
        let engrams = match self.local["engrams"].as_u64() {
            Some(1) => ", 1 engram".to_string(),
            Some(n) => format!(", {n} engrams"),
            None => ", engram count unknown".to_string(),
        };
        format!(
            "this machine's own '{}': a {kind} domain{place}{engrams}; hidden while {} is connected",
            self.domain, self.source
        )
    }

    /// What the server's removal question says about its domain, without
    /// a call of its own: its kind from how the question starts and its
    /// engram count where it names one ("3 engrams", "1 engram"). A
    /// question in other words leaves both unknown.
    pub fn learn_from_removal_question(&mut self, question: &str) {
        self.server_kind = [
            ("Delete the domain", "virtual"),
            ("Remove the team domain", "team"),
            ("Remove the domain", "file"),
        ]
        .iter()
        .find(|(start, _)| question.starts_with(start))
        .map(|(_, kind)| kind.to_string());
        let words: Vec<&str> = question
            .split(|c: char| c.is_whitespace() || c == '(')
            .collect();
        self.server_engrams = words.windows(2).find_map(|pair| {
            let unit = pair[1].trim_end_matches(|c: char| !c.is_alphanumeric());
            if unit == "engram" || unit == "engrams" {
                pair[0].parse().ok()
            } else {
                None
            }
        });
    }

    /// The server's option, in a person's words; `removes` says what a
    /// removal there does.
    pub fn server_option(&self, removes: bool) -> String {
        let named = if self.remote == self.domain {
            String::new()
        } else {
            format!(" (called '{}' there)", self.remote)
        };
        let kind = match &self.server_kind {
            Some(kind) => format!("a {kind} domain, "),
            None => String::new(),
        };
        let engrams = match self.server_engrams {
            Some(1) => "1 engram".to_string(),
            Some(n) => format!("{n} engrams"),
            None => "engram count unknown".to_string(),
        };
        let effect = if removes {
            format!(
                "; this removes it on {} for everyone who uses it",
                self.source
            )
        } else {
            String::new()
        };
        format!("the one on {}{named}: {kind}{engrams}{effect}", self.source)
    }

    /// The question, with every option and what it means. A server that
    /// refused is named on a line of its own and not offered.
    pub fn question(&self, removes: bool) -> String {
        let local = format!("- local: {}", self.local_option());
        match &self.server_refused {
            Some(_) if self.server_unreachable => format!(
                "'{}' names two domains. {} cannot be reached right now, so only the local copy is offered.\nWhat now?\n{local}\n- cancel: change nothing",
                self.domain, self.source
            ),
            Some(why) => format!(
                "'{}' names two domains. {} refuses it for this account: {why}\nWhat now?\n{local}\n- cancel: change nothing",
                self.domain, self.source
            ),
            None => format!(
                "'{}' names two domains. Which one do you mean?\n{local}\n- {}: {}\n- cancel: change nothing",
                self.domain,
                self.source,
                self.server_option(removes)
            ),
        }
    }
}

#[cfg(test)]
mod place_tests {
    use super::*;

    fn choice() -> PlaceChoice {
        PlaceChoice {
            domain: "platform".into(),
            source: "acme".into(),
            remote: "platform".into(),
            local: json!({}),
            server_kind: None,
            server_engrams: None,
            server_refused: None,
            server_unreachable: false,
        }
    }

    /// Final review, Minor 2: a server that cannot be reached is not said to
    /// refuse; the question says only the local copy is offered.
    #[test]
    fn an_unreachable_server_is_not_said_to_refuse() {
        let mut c = choice();
        c.server_refused = Some("acme cannot be reached right now".into());
        c.server_unreachable = true;
        let question = c.question(true);
        assert!(
            question.starts_with(
                "'platform' names two domains. acme cannot be reached right now, so only the local copy is offered.\nWhat now?"
            ),
            "{question}"
        );
        assert!(!question.contains("refuses"), "{question}");
        c.server_unreachable = false;
        c.server_refused = Some("no right to remove it".into());
        assert!(
            c.question(true)
                .contains("acme refuses it for this account: no right to remove it"),
            "{}",
            c.question(true)
        );
    }

    /// The server's removal question carries its kind and count.
    #[test]
    fn a_removal_question_tells_the_kind_and_the_count() {
        for (question, kind, engrams) in [
            (
                "Remove the team domain 'platform' (3 engrams) from this machine? The local",
                Some("team"),
                Some(3),
            ),
            (
                "Delete the domain 'x' and its 1 engram? It lives only in the database",
                Some("virtual"),
                Some(1),
            ),
            (
                "Remove the domain 'x' from Crystalline? Its files stay on disk.",
                Some("file"),
                None,
            ),
            ("Something else entirely", None, None),
        ] {
            let mut c = choice();
            c.learn_from_removal_question(question);
            assert_eq!(c.server_kind.as_deref(), kind, "{question}");
            assert_eq!(c.server_engrams, engrams, "{question}");
        }
        let mut c = choice();
        c.learn_from_removal_question("Remove the domain 'x' from Crystalline?");
        assert!(
            c.server_option(true)
                .contains("a file domain, engram count unknown"),
            "{}",
            c.server_option(true)
        );
    }
}

/// A server's question as this machine puts it to its person: led by the
/// server's name, since the question speaks of "this instance" and of its
/// disk, which is the server's and not this machine's.
pub fn asked_on(source: &str, question: &str) -> String {
    format!("On {source}: {question}")
}

/// `crystalline domain remove` on a mounted domain: `remove_domain` sent to
/// the server that holds it, which decides with its owner rule. The command
/// alone is no yes. Without `confirm` the answer is the server's question
/// (`confirm` with `kind`, `basis` and the question led by the server's
/// name, see [`asked_on`]) and nothing is removed; the command puts it to
/// its person and sends the yes back as `confirm`, bound to what the server
/// asked, so a change there in between is asked again. A removal answers
/// with `source`; a refusal by the server says it was the server's.
/// `server` is the place the command picked for a name that stands for two
/// domains ([`RouteError::Ambiguous`] without it). `None` for a domain no
/// source mounts, which the command removes here as before.
pub async fn remove_mounted(
    engine: &Arc<Engine>,
    domain: &str,
    purge: bool,
    end_drafts: &[String],
    server: Option<&str>,
    confirm: Option<crystalline_remote::Confirmation>,
) -> Option<Result<Value, RouteError>> {
    let sources = engine.sources()?;
    let source = sources.routing_table().source_of(domain)?.to_string();
    let mut args = json!({ "domain": domain, "purge": purge, "end_drafts": end_drafts });
    if let Some(server) = server {
        args["server"] = json!(server);
    }
    let agent = ForwardedAgent {
        confirm,
        ..ForwardedAgent::default()
    };
    let answer = routed(engine, "remove_domain", &args, &agent, None).await?;
    Some(match answer {
        Ok(mut value) => {
            if let Some(obj) = value.as_object_mut() {
                obj.insert("source".into(), json!(source));
            }
            Ok(value)
        }
        Err(RouteError::Source {
            failure: RemoteFailure::Confirm { question, .. },
            ..
        }) if question.kind == crate::mcp::REMOVE_DOMAIN_KIND => Ok(json!({
            "domain": domain,
            "source": source,
            "confirm": {
                "kind": question.kind,
                "basis": question.basis,
                "question": asked_on(&source, &question.question),
            },
        })),
        Err(RouteError::Source {
            failure: RemoteFailure::Refused(text) | RemoteFailure::Invalid(text),
            ..
        }) => Err(RouteError::Refused(format!("refused by {source}: {text}"))),
        Err(other) => Err(other),
    })
}

/// The cached `provision status` answer of a source, in its host folder:
/// what `provision status` shows for that source's domains while it cannot
/// be reached.
pub const PROVISION_STATUS_FILE: &str = "provision_status.json";

/// `provision` for this machine's owner when it names a mounted domain:
/// allow, deny, take and skip go to the server that holds it, which keeps
/// the decision on the connected account, and this machine then installs
/// what the decision admits (`decided_on_source`). `None` for a call this
/// machine answers itself (status, apply, a local domain, no sources).
///
/// A read-only instance refuses a decision here, before any server is
/// asked, as it refuses one on a local domain: nothing may be installed.
pub async fn provision_mounted(
    engine: &Arc<Engine>,
    args: &Value,
    agent: &ForwardedAgent,
) -> Option<Result<Value, RouteError>> {
    let sources = engine.sources()?;
    let domain = args.get("domain").and_then(Value::as_str)?.to_string();
    let source = sources.routing_table().source_of(&domain)?.to_string();
    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
    if !matches!(action, "allow" | "deny" | "take" | "skip") {
        return None;
    }
    if engine.read_only() {
        return Some(Err(RouteError::Local(EngineError::ReadOnly.into())));
    }
    let answer = routed(engine, "provision", args, agent, None).await?;
    Some(match answer {
        Ok(value) => Ok(decided_on_source(engine, &source, &domain, value).await),
        Err(e) => Err(e),
    })
}

/// A decision the server of `domain` kept on the account, as this machine
/// answers it: the server's `decided` block with this machine's notice of
/// where the decision lives in place of the server's.
async fn decided_on_source(
    engine: &Arc<Engine>,
    source: &str,
    domain: &str,
    mut value: Value,
) -> Value {
    let mut notices = vec![format!(
        "Your decision on `{domain}` is kept on your account on {source}; it decides which of the domain's skills and tools {source} gives you, and this machine installs what it admits."
    )];
    match install_connected(engine, true).await {
        Ok(Some(applied)) => {
            if let Some(object) = value.as_object_mut() {
                object.insert("applied".to_string(), applied);
            }
        }
        Ok(None) => {}
        Err(note) => notices.push(note),
    }
    if let Some(object) = value.as_object_mut() {
        object.insert("notices".to_string(), json!(notices));
    }
    value
}

/// Fetch every connected domain's bundle and, when one changed, reconcile
/// this machine's harnesses: the report of that apply, `None` when nothing
/// changed, or the sentence for a source that could not be asked (what was
/// installed from it stays). `explicit` is a person's own decision, which
/// applies in full; the poll reconciles in the background
/// ([`Engine::provision_in_background`]): files only, MCP servers deferred
/// to an explicit apply. A read-only instance installs nothing.
pub async fn install_connected(
    engine: &Arc<Engine>,
    explicit: bool,
) -> Result<Option<Value>, String> {
    let Some(sources) = engine.sources() else {
        return Ok(None);
    };
    let deadline = Duration::from_millis(engine.config().remote_deadline_ms());
    // A person's own decision waits longer per bundle than the poll.
    let limits = if explicit {
        crystalline_remote::BundleLimits::explicit(deadline)
    } else {
        crystalline_remote::BundleLimits::poll(deadline)
    };
    let refreshed = crystalline_remote::refresh_bundles(&sources, limits).await;
    let applied = if refreshed.changed && !engine.read_only() {
        let applied = if explicit {
            engine
                .provision_as_operator(
                    &crate::engine::ProvisionAction::Apply,
                    &crate::scope::Scope::Unrestricted,
                )
                .await
        } else {
            engine.provision_in_background().await
        };
        let applied = applied.map_err(|e| e.to_string())?;
        if !explicit {
            log_background(&applied);
        }
        Some(applied)
    } else {
        None
    };
    if refreshed.changed {
        engine.announce_skills_changed().await;
    }
    match refreshed.notes.is_empty() {
        true => Ok(applied),
        false => Err(refreshed.notes.join(" ")),
    }
}

/// The notices of a reconcile nobody asked for, in the log: the person
/// hears of a deferred MCP server and of a default at the next session
/// start, which finds the same work.
fn log_background(report: &Value) {
    for notice in report["notices"].as_array().into_iter().flatten() {
        if let Some(text) = notice.as_str() {
            tracing::info!("provisioning from connected domains: {text}");
        }
    }
}

/// Fetch every connected domain's bundle into the cache for an apply a
/// person asked for, within the longer limits of an explicit apply
/// ([`crystalline_remote::BundleLimits::explicit`]): one sentence per source
/// that could not be asked, whose cache stays as it was. A changed bundle
/// tells the skill list's subscribers.
pub async fn refresh_connected_bundles(engine: &Arc<Engine>) -> Vec<String> {
    let Some(sources) = engine.sources() else {
        return Vec::new();
    };
    if sources.is_empty() {
        return Vec::new();
    }
    let deadline = Duration::from_millis(engine.config().remote_deadline_ms());
    let refreshed = crystalline_remote::refresh_bundles(
        &sources,
        crystalline_remote::BundleLimits::explicit(deadline),
    )
    .await;
    if refreshed.changed {
        engine.announce_skills_changed().await;
    }
    refreshed.notes
}

/// Reconcile this machine's harnesses when its install receipt still holds
/// artifacts of a domain that is neither a local domain nor mounted from a
/// connected source any more: what a disconnected source installed leaves.
/// A read-only instance installs and removes nothing.
pub async fn retire_gone_sources(engine: &Arc<Engine>) {
    if engine.read_only() {
        return;
    }
    let Ok(receipt_path) = crystalline_core::provision::receipt_path() else {
        return;
    };
    let Ok(receipt) = crystalline_core::provision::load(&receipt_path) else {
        return;
    };
    let mut known: HashSet<String> = engine.config().domains.keys().cloned().collect();
    if let Some(sources) = engine.sources() {
        known.extend(
            sources
                .routing_table()
                .mounts
                .iter()
                .map(|m| m.local.clone()),
        );
    }
    let gone = receipt.harnesses.values().any(|state| {
        state.files.values().any(|row| !known.contains(&row.domain))
            || state.mcps.values().any(|row| !known.contains(&row.domain))
    });
    if !gone {
        return;
    }
    match engine.provision_in_background().await {
        Ok(report) => log_background(&report),
        Err(e) => tracing::warn!("removing what a disconnected source installed failed: {e}"),
    }
    engine.announce_skills_changed().await;
}

/// `provision status` with every connected server's part: `local` is this
/// machine's own report, and each source that mounts a domain here is asked
/// for the account's status there, within `remote.deadline_ms`. Its rows
/// for the domains this machine mounts join `domains` (each with `source`)
/// and `pending`, under their local names. A source that does not answer
/// shows the rows of its last answer, and one sentence in `notices` says
/// so; nothing of it is ever read as removed.
pub async fn provision_status_with_sources(
    engine: &Arc<Engine>,
    mut local: Value,
    agent: &ForwardedAgent,
) -> Value {
    let Some(sources) = engine.sources() else {
        return local;
    };
    if sources.is_empty() {
        return local;
    }
    sync_local(engine, &sources).await;
    let table = sources.routing_table();
    let deadline = Duration::from_millis(engine.config().remote_deadline_ms());
    let mut asked = tokio::task::JoinSet::new();
    for record in sources.records() {
        if table.of_source(&record.name).next().is_none() {
            continue;
        }
        let set = sources.clone();
        let agent = agent.clone();
        asked.spawn(async move {
            let answer = set
                .forward_as(
                    &record.name,
                    "provision",
                    json!({ "action": "status" }),
                    &agent,
                    deadline,
                    crystalline_remote::Budget::Own,
                )
                .await;
            (record, answer)
        });
    }
    let mut parts = Vec::new();
    while let Some(done) = asked.join_next().await {
        if let Ok(part) = done {
            parts.push(part);
        }
    }
    let order = sources.records();
    parts.sort_by_key(|(record, _)| order.iter().position(|r| r.name == record.name));
    let mut rows = Vec::new();
    let mut pending = Vec::new();
    let mut notices = Vec::new();
    for (record, answer) in parts {
        let names = table.names(&record.name);
        let host_dir = record.host_dir(sources.remote_dir());
        let (data, note) = match answer {
            Ok(data) => {
                let _ = crystalline_remote::write_cached(
                    &host_dir,
                    PROVISION_STATUS_FILE,
                    &crystalline_remote::Cached {
                        account: record.account.clone(),
                        etag: String::new(),
                        fetched_at: crystalline_core::time::now(),
                        data: data.clone(),
                        last_failure: None,
                    },
                );
                (Some(data), None)
            }
            Err(failure) => {
                let failure = within(failure, deadline, sources.limits().connect);
                let missing = crystalline_remote::missing_from(&record.name, &failure);
                match crystalline_remote::read_cached(
                    &host_dir,
                    PROVISION_STATUS_FILE,
                    &record.account,
                ) {
                    Some(cached) => (
                        Some(cached.data),
                        Some(format!(
                            "{} {}; its domains show the decisions from {}",
                            record.name,
                            missing.reason,
                            cached.fetched_at.ymd_hm_utc()
                        )),
                    ),
                    None => (None, Some(crystalline_remote::missing_note(&missing))),
                }
            }
        };
        notices.extend(note);
        let Some(mut data) = data else {
            continue;
        };
        translate_answer(&mut data, &names);
        let mounted = |row: &Value| {
            row["domain"]
                .as_str()
                .is_some_and(|d| names.to_remote.contains_key(d))
        };
        for mut row in data["domains"].as_array().cloned().unwrap_or_default() {
            if mounted(&row) {
                row["source"] = json!(record.name);
                rows.push(row);
            }
        }
        for row in data["pending"].as_array().cloned().unwrap_or_default() {
            if mounted(&row) {
                pending.push(row);
            }
        }
    }
    if let Some(object) = local.as_object_mut() {
        if let Some(domains) = object.get_mut("domains").and_then(Value::as_array_mut) {
            domains.extend(rows);
        }
        if let Some(list) = object.get_mut("pending").and_then(Value::as_array_mut) {
            list.extend(pending);
        }
        if !notices.is_empty() {
            object.insert("notices".to_string(), json!(notices));
        }
    }
    local
}

/// `origin_changes` for a mounted domain: the server's own command, in its
/// names, within the one-domain limit, with the answer back in this
/// machine's names.
async fn origin_changes_routed(
    engine: &Arc<Engine>,
    sources: &Arc<SourceSet>,
    domain: &str,
    request: &Value,
) -> Result<Value, RouteError> {
    sync_local(engine, sources).await;
    let table = sources.routing_table();
    let Some(source) = table.source_of(domain).map(str::to_string) else {
        return Err(RouteError::Refused(format!(
            "domain '{domain}' is not mounted"
        )));
    };
    let names = table.names(&source);
    let remote = names.remote_of(domain).unwrap_or(domain).to_string();
    let limits = sources.limits();
    let limit = limits.one_domain;
    let command = json!({
        "v": 1,
        "cmd": "origin_changes",
        "domain": remote,
        "path": request.get("path").cloned().unwrap_or(Value::Null),
        "sides": request.get("sides").and_then(Value::as_bool).unwrap_or(false),
    });
    match sources
        .command(
            &source,
            command,
            limit,
            crystalline_remote::Budget::of(limit, limit),
        )
        .await
    {
        Ok(mut value) => {
            translate_answer(&mut value, &names);
            Ok(value)
        }
        Err(failure) => Err(RouteError::Source {
            source,
            domain: domain.to_string(),
            failure: within(failure, limit, limits.connect),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 0.26 server's refusal of `file` is told apart from every other
    /// refusal, and a file answer is checked against what it says.
    #[test]
    fn a_server_without_the_file_command_and_a_broken_file_answer_are_recognized() {
        assert!(is_no_file_command(
            "'file' is not available over a remote connection"
        ));
        assert!(!is_no_file_command(
            "domain 'open' not registered; registered: [notes]"
        ));
        let file = decoded_file(
            &json!({ "mime": "text/html", "size": 2, "base64": "aGk=" }),
            "image/png",
        )
        .unwrap();
        assert_eq!(file.bytes, b"hi");
        assert_eq!(file.mime, "image/png", "the server's mime is ignored");
        for broken in [
            json!({ "size": 3, "base64": "aGk=" }),
            json!({ "size": 2, "base64": "not base64!" }),
            json!({ "base64": "aGk=" }),
        ] {
            assert!(decoded_file(&broken, "image/png").is_err(), "{broken}");
        }
    }

    /// A file's mime is decided from its own name, for a path a domain may
    /// hold, and nothing else gets one.
    #[test]
    fn a_mounted_files_mime_comes_from_its_name() {
        assert_eq!(file_mime("assets/shot.png"), Some("image/png"));
        assert_eq!(
            file_mime("reflections/assets/deck.pdf"),
            Some("application/pdf")
        );
        for refused in [
            "MANIFEST.md",
            "assets/../x.png",
            "reflections/assets/../../assets/shot.png",
            "../notes/assets/x.png",
            "/etc/passwd",
            "Assets/shot.png",
            "assets/run.exe",
        ] {
            assert_eq!(file_mime(refused), None, "{refused}");
        }
    }

    /// A one-domain call whose source was not asked yet (this process was
    /// still starting) says so, and never reads as if the source had failed.
    #[test]
    fn a_source_not_asked_yet_is_not_called_unavailable() {
        let text = RouteError::Source {
            source: "acme".into(),
            domain: "open".into(),
            failure: RemoteFailure::Starting {
                source: "acme".into(),
            },
        }
        .to_string();
        assert_eq!(
            text,
            "acme was not asked yet: this process was still setting up its network connection. \
             'open' comes from acme; ask again and the next call reaches it"
        );
        assert!(!text.contains("not available until"), "{text}");
    }

    /// A write that went out and was never answered reads as the source's
    /// sentence alone, with the call's whole limit, and never as a source
    /// that is unavailable.
    #[test]
    fn a_write_never_answered_says_it_may_have_happened() {
        let check = "The file may or may not be written. Read assets/shot.png with read_engram \
                     to check its sha256, or upload the same file again: the same bytes are \
                     accepted.";
        let text = RouteError::Source {
            source: "acme".into(),
            domain: "open".into(),
            failure: within(
                RemoteFailure::Unanswered(Box::new(crystalline_remote::UnansweredWrite {
                    source: "acme".into(),
                    url: "https://crystalline.acme.test".into(),
                    silence: crystalline_remote::Silence::Waited(Duration::from_millis(119_870)),
                    check: check.into(),
                })),
                CTL_TIMEOUT,
                crystalline_remote::DEFAULT_CONNECT_LIMIT,
            ),
        }
        .to_string();
        assert_eq!(
            text,
            format!("acme (https://crystalline.acme.test) did not answer within 120 s. {check}")
        );
    }
}
