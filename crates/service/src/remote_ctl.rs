//! `POST /api/v1/ctl`: the control protocol for a local Crystalline that
//! `crystalline connect` signed in to this server.
//!
//! The body is the envelope the socket speaks (`{ "v": 1, "cmd": ... }`) and
//! so is the answer (`{ "v", "ok", "data" | "error" }`). Everything else about
//! it is different from the socket, on purpose:
//!
//! - **It always needs a token**, a personal MCP token or, where `auth.oauth`
//!   is on, an OAuth access token minted for this origin, whatever
//!   `auth.mcp` says. There is no anonymous ctl: the open tier is a promise
//!   about MCP, and nothing here is MCP. The check is
//!   `crate::mcp_gate::resolve_bearer`, the one the MCP gate runs.
//! - **It runs as the token's account** ([`Scope::User`]), or as the agent
//!   of the loops an agent token names ([`Scope::Agent`], which gets the
//!   automation verbs and nothing else, and only while `auth.mcp` is on),
//!   never as the machine owner. The control socket's handler ([`crate::control`]) is
//!   `Scope::Unrestricted` and `ShareActor::Owner` in every arm, which is
//!   right for a process on this machine and wrong for anybody else, so this
//!   route has a dispatcher of its own and never calls that one.
//! - **It serves an allow-list.** [`REMOTE_COMMANDS`] is the whole of it; any
//!   other command, including every command added to the socket later, is
//!   refused with [`NOT_REMOTE`] until somebody adds it here on purpose.
//!
//! It lives in the service crate beside the MCP mount rather than in
//! `crates/rest`, because a remote `tool` call runs through the MCP server's
//! own gate path (`McpServer::remote_tool`), and the rest crate never reaches
//! the MCP router.

use std::sync::Arc;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use crystalline_core::metrics::Action;
use crystalline_engine::request_id::RequestFacts;
use crystalline_identity::usage::Door;
use serde_json::{Value, json};

use crate::control::{envelope_err, envelope_err_kind, envelope_ok};
use crate::engine::{Engine, ShareActor};
use crate::mcp_gate::{Bearer, McpIdentity, resolve_bearer};
use crate::params::ListDomainsParams;
use crate::rest::{AuthStore, OriginRule};
use crate::scope::Scope;
use crate::web_url::WebBase;

/// Where the route is mounted; the client in `crystalline_remote` posts to
/// the same constant.
pub use crystalline_remote::CTL_PATH;

/// The commands a connected Crystalline may send. Pinned exactly by
/// `tests/remote/ctl.rs::the_remote_allow_lists_are_pinned`.
pub const REMOTE_COMMANDS: &[&str] = &[
    "status",
    "tool",
    "routing_bullets",
    "hook_status",
    "origin_status",
    "origin_changes",
    crystalline_remote::FILE_COMMAND,
    "automation_status",
    "automation_prompt",
    "automation_lease_take",
    "automation_lease_renew",
    "automation_lease_release",
    "automation_run_record",
    "automation_share",
    "automation_runs",
    "reflect_mark_stale",
    crystalline_remote::SESSION_END_COMMAND,
    crystalline_remote::BUNDLE_COMMAND,
];

/// The commands whose answer carries an etag, because a client caches it.
pub const ETAG_COMMANDS: &[&str] = &[
    "routing_bullets",
    "hook_status",
    crystalline_remote::BUNDLE_COMMAND,
];

/// The etag of an answer: the sha256 of its JSON. `serde_json` sorts object
/// keys in this workspace (no `preserve_order`), so the same answer always
/// hashes the same.
pub fn etag_of(data: &Value) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(data).unwrap_or_default();
    crystalline_index::hex_lower(&Sha256::digest(&bytes))
}

/// `data` as an envelope with its etag, or the short `not_modified` answer
/// when the request already holds that etag.
fn conditional(request: &Value, data: Value) -> Value {
    let etag = etag_of(&data);
    if request.get("if_none_match").and_then(Value::as_str) == Some(etag.as_str()) {
        return json!({
            "v": crate::control::CTL_VERSION,
            "ok": true,
            "not_modified": true,
            "etag": etag,
        });
    }
    let mut envelope = envelope_ok(data);
    envelope["etag"] = json!(etag);
    envelope
}

/// The engine verbs and Reflection tools a remote `tool` call may run: the
/// fifteen engine verbs the control socket's `tool` command dispatches, and
/// the four Reflection tools (0.26.0), each with its arm in
/// `McpServer::remote_tool`, which runs what the MCP handler of that name
/// runs, and `engram_facts` (0.39.0), which no MCP handler has: it is a ctl
/// tool only, `route::shape_of` gives it no shape and the router never
/// forwards it. Pinned exactly by
/// `tests/remote/ctl.rs::the_remote_allow_lists_are_pinned`. A connected
/// machine forwards these, except `engram_facts`, which only its own
/// reflection queue asks for (`route::FORWARDED_TOOLS` is this constant, and
/// `route::shape_of` gives `engram_facts` no shape). The six collaboration
/// tools and `configure` (0.39.0) come last: a connected machine shares and
/// settles a mounted domain here, and `configure` with a domain is about
/// that domain. `skills` and `provision` (0.39.0) follow: the account's
/// skills index and its provisioning decisions, kept on its own rows here.
/// `add_domain` and `remove_domain` (0.39.0) close the list: a connected
/// machine creates a virtual or team domain here and removes one under this
/// server's owner rule, and `configure` without a domain is this server's
/// settings page, a read for any account, with its admin rule deciding a
/// change (Task 15).
pub const REMOTE_TOOLS: &[&str] = &[
    "write_engram",
    "read_engram",
    "edit_engram",
    "move_engram",
    "split_engram",
    "delete_engram",
    "search_engrams",
    "build_context",
    "recent_activity",
    "list_domains",
    "browse_domain",
    "validate_engrams",
    "infer_schema",
    "vocabulary",
    crate::EVOLVE_TOOL_NAME,
    "reflect",
    "read_reflection",
    "write_reflection",
    "discuss",
    "engram_facts",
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

/// The client half a remote write records when the connected machine named
/// no agent: a CLI verb or a hook.
pub const REMOTE_CLIENT: &str = "crystalline-cli";

/// The end of every refusal of a command off the allow-list; the client
/// half recognises an older server by it ([`crystalline_remote::NOT_REMOTE`]).
pub const NOT_REMOTE: &str = crystalline_remote::NOT_REMOTE;

/// The route a control request over HTTP is logged and measured under.
const CTL_ROUTE: &str = "ctl";

/// What the route needs, resolved once when the HTTP surface starts.
#[derive(Clone)]
pub struct CtlState {
    /// The shared engine.
    pub engine: Arc<Engine>,
    /// The accounts store. Always present: the route needs a token even where
    /// the MCP gate is off.
    pub auth: Arc<AuthStore>,
    /// This instance's origin rule when `auth.oauth` is on, which is what lets
    /// an OAuth access token through.
    pub oauth: Option<OriginRule>,
    /// The same rule, always: a `Host` the transport would refuse is refused
    /// here too.
    pub origin_rule: OriginRule,
}

/// The route. The tool body ceiling ([`crate::rest::MAX_TOOL_BODY_BYTES`],
/// room for a 10 MiB file as base64) is applied by `handle` itself, after the
/// bearer check, rather than by a body-limit layer in front of an extractor
/// that would read the body first.
pub fn route(state: CtlState) -> axum::Router {
    axum::Router::new()
        .route(CTL_PATH, axum::routing::post(handle))
        .with_state(state)
        // A verb whose client goes away still finishes; see
        // `crystalline_rest::detach`.
        .layer(axum::middleware::from_fn(
            crate::rest::detach::detached_writes,
        ))
}

/// The body is read only once the origin and the bearer passed, so a caller
/// with no token cannot make the server buffer a request body at all.
async fn handle(State(state): State<CtlState>, request: axum::extract::Request) -> Response {
    if let Some(facts) = request.extensions().get::<Arc<RequestFacts>>() {
        facts.set_route(CTL_ROUTE);
    }
    let peer = crate::mcp_gate::peer_of(&request);
    let (parts, body) = request.into_parts();
    let headers: HeaderMap = parts.headers;
    if let Err(refused) = state.origin_rule.origin(&headers) {
        return refused.into_response();
    }
    // Agents need `auth.mcp` on. With it off an agent token is told so from
    // its prefix alone, before any lookup, as at the MCP door.
    if !state.engine.auth_mcp() && crate::mcp_gate::presents_agent_token(&headers) {
        return crate::mcp_gate::agents_need_auth_mcp();
    }
    let caller = match resolve_bearer(&state.auth, state.oauth.as_ref(), &headers, peer).await {
        Bearer::Account(identity) => Ok(identity),
        Bearer::Agent { scope, .. } => Err(scope),
        Bearer::Refused(response) | Bearer::Unavailable(response) => return response,
    };
    let body = match axum::body::to_bytes(body, crate::rest::MAX_TOOL_BODY_BYTES).await {
        Ok(body) => body,
        Err(e) => return axum::Json(envelope_err(format!("invalid body: {e}"))).into_response(),
    };
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(e) => return axum::Json(envelope_err(format!("invalid json: {e}"))).into_response(),
    };
    match caller {
        Ok(identity) => {
            let base = state.engine.request_web_base(&headers);
            axum::Json(dispatch(&state.engine, &request, &identity, &base).await).into_response()
        }
        Err(agent) => {
            axum::Json(dispatch_agent(&state.engine, &request, &agent).await).into_response()
        }
    }
}

/// Answer one request of an agent of the loops ([`Scope::Agent`]): the eight
/// automation verbs ([`crate::automation_ctl::AUTOMATION_COMMANDS`]) and
/// nothing else, so `tool` and `file` are refused with a sentence that says
/// where tool calls go. The engine decides each verb under the agent's scope
/// (its loops, its leases, the lease rules of an agent). Every request is
/// logged with the agent, the verb and the domain it names: at DEBUG, since a
/// runner makes these calls all the time, and at WARN when it is refused.
pub(crate) async fn dispatch_agent(engine: &Arc<Engine>, request: &Value, scope: &Scope) -> Value {
    let cmd = request.get("cmd").and_then(Value::as_str).unwrap_or("");
    let agent = match scope {
        Scope::Agent { name, .. } => name.as_str(),
        _ => "",
    };
    let typed = request.get("domain").and_then(Value::as_str).unwrap_or("");
    let allowed = crate::automation_ctl::AUTOMATION_COMMANDS.contains(&cmd);
    // Debug-formatted: the values come from the client, and a newline in
    // them must not start a log line of its own.
    if allowed {
        tracing::debug!(
            agent = ?agent,
            command = ?cmd,
            domain = ?typed,
            refused = false,
            "agent ctl call"
        );
    } else {
        tracing::warn!(
            agent = ?agent,
            command = ?cmd,
            domain = ?typed,
            refused = true,
            "agent ctl call"
        );
    }
    if !allowed {
        return envelope_err(format!(
            "'{cmd}' is refused for an agent token. {}",
            crate::agent_gate::AGENT_CTL_AUTOMATION_ONLY
        ));
    }
    let mut request = request.clone();
    if !typed.is_empty() {
        match localized(engine, typed, scope).await {
            Ok(local) => request["domain"] = Value::String(local),
            Err(message) => return envelope_err(message),
        }
    }
    let answer = crate::automation_ctl::answer(engine, cmd, &request, scope).await;
    plain_envelope(answer)
}

/// An envelope whose error is told in plain words, as a token that is no
/// admin's reads it ([`reader_message`]).
fn plain_envelope(mut envelope: Value) -> Value {
    if let Some(message) = envelope.get("error").and_then(Value::as_str)
        && let Some(plain) = crate::engine::plain_refusal_text(message)
    {
        envelope["error"] = Value::String(plain);
    }
    envelope
}

/// What a request of a connected machine is for its person, for the usage
/// metrics. `None` for what the machine asks by itself, and for a run: every
/// call of one carries its read limit. A `file` is none either, because a
/// machine fetches the pictures of an engram one by one after the read.
fn person_action(request: &Value) -> Option<Action> {
    if request.get(crystalline_remote::RUN_LIMIT_KEY).is_some()
        || request.get(crystalline_remote::AUTOMATIC_KEY) == Some(&Value::Bool(true))
        || is_older_recall(request)
    {
        return None;
    }
    let text = |key: &str| request.get(key).and_then(Value::as_str);
    match text("cmd")? {
        "tool" => crate::tool_usage::tool_action(text("tool")?),
        crate::automation_ctl::MARK_STALE_COMMAND => Some(Action::Write),
        _ => None,
    }
}

/// The page the recall hook asks for.
const RECALL_PAGE: u64 = 8;

/// Whether this is the lookup the recall hook of a machine before 0.42.0
/// sends at every prompt. It carries no mark, but it differs from every
/// search a person makes: an agent's comes with the program or its session,
/// and `crystalline search` names every filter, set or not. The hook names
/// none.
fn is_older_recall(request: &Value) -> bool {
    let Some(args) = request.get("args").and_then(Value::as_object) else {
        return false;
    };
    request.get("tool").and_then(Value::as_str) == Some("search_engrams")
        && request.get("agent").is_none()
        && request.get("session").is_none()
        && args.get("search_type").and_then(Value::as_str) == Some("hybrid")
        && args.get("limit").and_then(Value::as_u64) == Some(RECALL_PAGE)
        && args.keys().all(|key| {
            // `page` and `domains` are the daemon's, which splits the search
            // over the servers.
            matches!(
                key.as_str(),
                "query" | "search_type" | "limit" | "page" | "domains"
            )
        })
}

/// Answer one remote request as `identity`, and count what the person did
/// with it once it is answered.
pub(crate) async fn dispatch(
    engine: &Arc<Engine>,
    request: &Value,
    identity: &McpIdentity,
    base: &WebBase,
) -> Value {
    let envelope = answer(engine, request, identity, base).await;
    if let Some(usage) = engine.usage()
        && envelope["ok"] == true
        && let Some(action) = person_action(request)
    {
        let agent = request.get("agent").and_then(|agent| agent.get("client"));
        let client = agent.and_then(Value::as_str).unwrap_or("crystalline");
        usage.acted(&identity.name, Door::Program(Some(client)), action);
    }
    envelope
}

/// The answer to one remote request as `identity`.
async fn answer(
    engine: &Arc<Engine>,
    request: &Value,
    identity: &McpIdentity,
    base: &WebBase,
) -> Value {
    let cmd = request.get("cmd").and_then(Value::as_str).unwrap_or("");
    if !REMOTE_COMMANDS.contains(&cmd) {
        return envelope_err(format!("'{cmd}' {NOT_REMOTE}"));
    }
    let scope = Scope::User {
        account: identity.name.clone(),
        admin: identity.admin,
    };
    // A connected machine's run sends its read limit with a verb; it is
    // applied on top of the account's own rights, so it only narrows, and
    // the answer says it was. One that cannot be read, or that comes with
    // a command that is no verb, is refused: never answered without it.
    let run_limit = match run_limit_of(request) {
        Ok(limit) => limit,
        Err(message) => return envelope_err(message),
    };
    if run_limit.is_some() && !matches!(cmd, "tool" | crystalline_remote::FILE_COMMAND) {
        return envelope_err(format!("'{cmd}' {RUN_LIMIT_REFUSED}"));
    }
    if let Some(admitted) = run_limit {
        let limit = engine.forwarded_limit(&admitted).await;
        let verb = crate::read_limit::within(Some(limit), async {
            if cmd == "tool" {
                remote_tool(engine, request, identity, &scope, base).await
            } else {
                remote_file(engine, request, identity, &scope, base).await
            }
        })
        .await;
        let mut envelope = verb_envelope(identity, verb);
        envelope[crystalline_remote::RUN_LIMIT_APPLIED_KEY] = Value::Bool(true);
        return envelope;
    }
    let answer = match cmd {
        "status" => remote_status(engine, identity, &scope).await,
        "routing_bullets" => routing_model(engine, identity, &scope).await,
        "hook_status" => hook_status(engine, identity, &scope).await,
        "origin_status" => origin_status(engine, request, &scope).await,
        "origin_changes" => origin_changes(engine, request, identity, &scope).await,
        crystalline_remote::SESSION_END_COMMAND => Ok(session_end(engine, request, identity)),
        crystalline_remote::BUNDLE_COMMAND => {
            provision_bundle(engine, request, identity, &scope).await
        }
        // The two commands that run a verb: an argument error among their
        // failures is told apart by its kind.
        "tool" => {
            return verb_envelope(
                identity,
                remote_tool(engine, request, identity, &scope, base).await,
            );
        }
        crystalline_remote::FILE_COMMAND => {
            return verb_envelope(
                identity,
                remote_file(engine, request, identity, &scope, base).await,
            );
        }
        // A not-fresh mark, as the token's account (an agent token never
        // reaches this door, and the engine refuses an agent anyway).
        crate::automation_ctl::MARK_STALE_COMMAND => {
            let mut request = request.clone();
            if let Some(typed) = request.get("domain").and_then(Value::as_str) {
                match localized(engine, typed, &scope).await {
                    Ok(local) => request["domain"] = Value::String(local),
                    Err(message) => return envelope_err(message),
                }
            }
            let caller = remote_person(&scope, &identity.name);
            return crate::automation_ctl::mark_stale(engine, &request, &caller).await;
        }
        // A runner's verbs: the token's account holds the lease and is the
        // one whose MCP writes the share carries.
        automation if crate::automation_ctl::AUTOMATION_COMMANDS.contains(&automation) => {
            let mut request = request.clone();
            if let Some(typed) = request.get("domain").and_then(Value::as_str) {
                match localized(engine, typed, &scope).await {
                    Ok(local) => request["domain"] = Value::String(local),
                    Err(message) => return envelope_err(message),
                }
            }
            return crate::automation_ctl::answer(engine, automation, &request, &scope).await;
        }
        other => Err(format!("'{other}' {NOT_REMOTE}")),
    };
    match answer {
        Ok(data) if ETAG_COMMANDS.contains(&cmd) => conditional(request, data),
        Ok(data) => envelope_ok(data),
        Err(message) => envelope_err(reader_message(identity, message)),
    }
}

/// What a command that is no verb answers to a run's read limit.
const RUN_LIMIT_REFUSED: &str = "does not take a run's read limit";

/// The read limit a connected machine's run sent with its request
/// ([`crystalline_remote::RUN_LIMIT_KEY`]): `Ok(None)` without one, the
/// domains it admits, or the refusal of one that cannot be read (another
/// version, another shape, an unknown member).
fn run_limit_of(request: &Value) -> Result<Option<Vec<String>>, String> {
    const UNREADABLE: &str = "this run's read limit cannot be read here; nothing was answered";
    let Some(member) = request.get(crystalline_remote::RUN_LIMIT_KEY) else {
        return Ok(None);
    };
    let Some(object) = member.as_object() else {
        return Err(UNREADABLE.to_string());
    };
    if object.get("v").and_then(Value::as_u64) != Some(1)
        || object.keys().any(|key| key != "v" && key != "domains")
    {
        return Err(UNREADABLE.to_string());
    }
    let Some(domains) = object.get("domains").and_then(Value::as_array) else {
        return Err(UNREADABLE.to_string());
    };
    domains
        .iter()
        .map(|domain| {
            domain
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| UNREADABLE.to_string())
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

/// The bundle of one domain for the account (0.39.0): every artifact its
/// decision there admits, each file base64 with its sha256, for the
/// connected machine to install on its own side. A bundle over
/// [`crystalline_remote::BUNDLE_CAP`] is refused whole, never cut.
async fn provision_bundle(
    engine: &Arc<Engine>,
    request: &Value,
    identity: &McpIdentity,
    scope: &Scope,
) -> Result<Value, String> {
    use base64::Engine as _;
    let typed = request
        .get("domain")
        .and_then(Value::as_str)
        .ok_or_else(|| "provision_bundle needs a domain".to_string())?;
    let domain = localized(engine, typed, scope).await?;
    let bundle = engine
        .provision_bundle(&domain, scope, &identity.name)
        .await
        .map_err(|e| e.to_string())?;
    let files: Vec<Value> = bundle
        .files
        .iter()
        .map(|file| {
            json!({
                "kind": file.kind,
                "path": file.path,
                "sha256": crystalline_core::provision::sha256_hex(&file.bytes),
                "executable": file.executable,
                "content": base64::engine::general_purpose::STANDARD.encode(&file.bytes),
            })
        })
        .collect();
    let data = json!({
        "domain": typed,
        "keys": bundle.keys,
        "files": files,
        "default": bundle.by_default,
    });
    let size = serde_json::to_vec(&data).map_or(usize::MAX, |b| b.len());
    if size > crystalline_remote::BUNDLE_CAP {
        return Err(format!(
            "the provisioning bundle of '{typed}' is larger than {} MiB; take fewer of its artifacts or make them smaller",
            crystalline_remote::BUNDLE_CAP / (1024 * 1024)
        ));
    }
    Ok(data)
}

/// The bundle cap is the MCP tool body cap, on both ends.
const _: () = assert!(crystalline_remote::BUNDLE_CAP == crate::rest::MAX_TOOL_BODY_BYTES);

/// A refusal in the words of who reads it: a runner's token need not be an admin's.
fn reader_message(identity: &McpIdentity, message: String) -> String {
    if identity.admin {
        return message;
    }
    crate::engine::plain_refusal_text(&message).unwrap_or(message)
}

/// The envelope of a verb's answer: an argument error carries its kind, and
/// a refusal is told in the words of who reads it ([`reader_message`]), as
/// the MCP handler tells it to the same account on a direct session.
fn verb_envelope(
    identity: &McpIdentity,
    verb: Result<Value, crate::mcp::RemoteToolError>,
) -> Value {
    match verb {
        Ok(data) => envelope_ok(data),
        // A refusal a person may lift: the refusal's own envelope, with the
        // question beside it, so an older machine reads the refusal alone.
        Err(crate::mcp::RemoteToolError::Confirm {
            message,
            invalid,
            question,
        }) => {
            let message = reader_message(identity, message);
            let mut envelope = if invalid {
                envelope_err_kind(message, crystalline_remote::INVALID_KIND)
            } else {
                envelope_err(message)
            };
            envelope["confirm"] = json!(question);
            envelope
        }
        Err(failure) if failure.is_invalid() => envelope_err_kind(
            reader_message(identity, failure.into_message()),
            crystalline_remote::INVALID_KIND,
        ),
        Err(failure) => envelope_err(reader_message(identity, failure.into_message())),
    }
}

/// What a connected Crystalline's `status` is told: this server's version and
/// mode, who the token is, and the domains that account may see with their
/// sizes. Nothing about the process or the machine it runs on.
async fn remote_status(
    engine: &Arc<Engine>,
    identity: &McpIdentity,
    scope: &Scope,
) -> Result<Value, String> {
    let listing = engine
        .list_domains(
            &ListDomainsParams {
                include_routing: false,
            },
            scope,
        )
        .await
        .map_err(|e| e.to_string())?;
    let domains: Vec<Value> = listing["domains"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| json!({ "name": row["name"], "engrams": row["engrams"] }))
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({
        "version": crystalline_core::VERSION,
        // What this server can do that an older one cannot, for a client that
        // must not send such a call to a server without it.
        "capabilities": [crystalline_remote::AGENT_FILES_CAPABILITY],
        "read_only": engine.read_only(),
        "account": identity.name,
        "admin": identity.admin,
        "domains": domains,
    }))
}

/// The routing model for a connected machine: the whole block's content for
/// this account, because the machine has no MANIFEST of these domains on
/// disk, and each domain's origin identity, so it recognizes a domain it
/// already holds (decision D3). Each domain carries `domain_read_only`: whether this token cannot write there (the
/// domain lock, a viewer role, or a write list), taken from
/// `PromptDomain.read_only`, which `routing_model_scoped` already computed for
/// this token with the same `write_block` the write verbs ask, so no second
/// rights question is asked per row; the top-level `read_only` is the
/// instance's. Each row of a Reflection this account curates carries its open
/// reflect items; a row with nothing open carries no `reflect_open`, so the
/// answer, and its etag, is 0.25.0's until something is open.
/// Since 0.38.0 a row carries the optional `hint`, the first sentence of the
/// domain's first Scope bullet, when it has one; an older client ignores it.
/// It changes the answer, and so its etag, once for every domain with a Scope.
async fn routing_model(
    engine: &Arc<Engine>,
    identity: &McpIdentity,
    scope: &Scope,
) -> Result<Value, String> {
    let output = engine
        .routing_model_scoped(scope)
        .await
        .map_err(|e| e.to_string())?;
    let curated = curated_for(engine, identity, scope).await;
    let open = crate::maintenance::ReflectStatus::from_state(&crate::maintenance::load(), &curated)
        .domains;
    let domains: Vec<Value> = output
        .domains
        .iter()
        .map(|d| {
            let mut row = json!({
                "name": d.name,
                "bullets": d.bullets,
                "origin": engine.origin_identity_of(&d.name),
                "domain_read_only": d.read_only,
            });
            if let Some(n) = open.get(&d.name) {
                row["reflect_open"] = json!(n);
            }
            if let Some(hint) = &d.hint {
                row["hint"] = json!(hint);
            }
            row
        })
        .collect();
    Ok(json!({ "read_only": output.read_only, "domains": domains }))
}

/// The names this account may see, which is also the set of names still
/// registered: a pending domain that was removed since is not named.
async fn visible_names(
    engine: &Arc<Engine>,
    scope: &Scope,
) -> Result<std::collections::HashSet<String>, String> {
    let listing = engine
        .list_domains(
            &ListDomainsParams {
                include_routing: false,
            },
            scope,
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(listing["domains"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

/// The token's account as a Reflection caller: a call a connected machine
/// sends never reaches the domains this machine's own connected servers
/// serve.
fn remote_person(scope: &Scope, name: &str) -> crate::ReflectionCaller {
    let mut caller = crate::ReflectionCaller::person(scope.clone(), name);
    caller.reaches_mounts = false;
    caller
}

/// The Reflections this account curates here, for the reflect counts.
/// Empty on any failure: a hook answer never fails on a Reflection.
async fn curated_for(
    engine: &Arc<Engine>,
    identity: &McpIdentity,
    scope: &Scope,
) -> std::collections::BTreeSet<String> {
    let caller = remote_person(scope, &identity.name);
    match engine.curated_reflections(&caller).await {
        Ok(curated) => curated,
        Err(e) => {
            tracing::debug!("reflect counts left out, the curated Reflections are unreadable: {e}");
            std::collections::BTreeSet::new()
        }
    }
}

/// What a connected machine's Stop hook reads: this server's maintenance
/// record, narrowed to what the account may see (evolve) and to the
/// Reflections it curates (reflect). One read of the record, so the answer,
/// and with it the etag, changes exactly when the record does. A read-only
/// domain is left out of the backlog, as the local arms leave it out: nobody
/// can sweep it.
async fn hook_status(
    engine: &Arc<Engine>,
    identity: &McpIdentity,
    scope: &Scope,
) -> Result<Value, String> {
    let mut visible = visible_names(engine, scope).await?;
    let locked = engine.read_only_domain_names().await;
    visible.retain(|name| !locked.contains(name));
    let curated = curated_for(engine, identity, scope).await;
    let state = crate::maintenance::load();
    let mut status = crate::maintenance::HookStatus::from_state(&state, &visible);
    status.reflect = crate::maintenance::ReflectStatus::from_state(&state, &curated);
    status.unshared = unshared_for(engine, identity, scope).await;
    status.undecided = engine.undecided_for_account(scope, &identity.name).await;
    serde_json::to_value(status).map_err(|e| e.to_string())
}

/// The team domains this account may share here that hold work it has not
/// shared, for the share line of a connected machine's Stop hook (0.39.0):
/// what a write receipt's share ask counts, narrowed to the domains its role
/// and write list let it share. A right that cannot be read leaves the
/// domain out: a hook answer never fails on it.
async fn unshared_for(
    engine: &Arc<Engine>,
    identity: &McpIdentity,
    scope: &Scope,
) -> Vec<crate::maintenance::UnsharedDomain> {
    let mut out = Vec::new();
    for (domain, changes) in
        crate::nudge::unshared_for(engine, Some(&identity.name), scope, None).await
    {
        match engine.write_access_block(scope, &domain).await {
            Ok(Some(
                crate::engine::WriteBlock::Role | crate::engine::WriteBlock::WriteList { .. },
            ))
            | Err(_) => continue,
            Ok(_) => {}
        }
        out.push(crate::maintenance::UnsharedDomain {
            domain,
            changes: usize::try_from(changes).unwrap_or(usize::MAX),
        });
    }
    out
}

/// A domain the request names, spelled as this server's local name for this
/// account. A domain it may not see stays as typed, so it is refused in the
/// caller's own words.
async fn localized(engine: &Arc<Engine>, typed: &str, scope: &Scope) -> Result<String, String> {
    let hidden = engine.hidden_for(scope).await.map_err(|e| e.to_string())?;
    Ok(engine.localize_visible(typed, &hidden).await)
}

async fn origin_status(
    engine: &Arc<Engine>,
    request: &Value,
    scope: &Scope,
) -> Result<Value, String> {
    let domain = match request.get("domain").and_then(Value::as_str) {
        Some(typed) => Some(localized(engine, typed, scope).await?),
        None => None,
    };
    let detail = request
        .get("detail")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let diff = request
        .get("diff")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    engine
        .origin_status(domain.as_deref(), detail, diff, scope)
        .await
        .map_err(|e| e.to_string())
}

async fn origin_changes(
    engine: &Arc<Engine>,
    request: &Value,
    identity: &McpIdentity,
    scope: &Scope,
) -> Result<Value, String> {
    let typed = request.get("domain").and_then(Value::as_str).unwrap_or("");
    let domain = localized(engine, typed, scope).await?;
    engine
        .require_domain(&domain, scope)
        .await
        .map_err(|e| e.to_string())?;
    let path = request.get("path").and_then(Value::as_str);
    let sides = request
        .get("sides")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    crate::control::origin_changes_inline(
        engine,
        &domain,
        path,
        sides,
        &ShareActor::Account(identity.name.clone()),
    )
    .await
    .map_err(|e| e.to_string())
}

/// The client half the connected machine forwarded (decision D11), at most
/// 200 characters of it (the actor and the chip each budget their own share),
/// or [`REMOTE_CLIENT`] when it named none.
fn forwarded_client(request: &Value) -> String {
    request
        .get("agent")
        .and_then(|agent| agent.get("client"))
        .and_then(Value::as_str)
        .map(|client| client.chars().take(200).collect::<String>())
        .filter(|client| !client.trim().is_empty())
        .unwrap_or_else(|| REMOTE_CLIENT.to_string())
}

/// A remote `file` read (0.27.0): one file of a domain, `{domain, path}`
/// with `path` domain-relative, answered as `{mime, size, base64}` under the
/// account's own right for the kind of the file (engram rights for
/// `assets/...`, the Reflection read right for `reflections/assets/...`).
/// The bytes are the file's, never past `MAX_ATTACHMENT_BYTES`; the client
/// reads the answer with that ceiling (`crystalline_remote::FILE_ANSWER_CAP`).
async fn remote_file(
    engine: &Arc<Engine>,
    request: &Value,
    identity: &McpIdentity,
    scope: &Scope,
    base: &WebBase,
) -> Result<Value, crate::mcp::RemoteToolError> {
    let domain = request.get("domain").and_then(Value::as_str).unwrap_or("");
    let path = request.get("path").and_then(Value::as_str).unwrap_or("");
    crate::mcp::McpServer::new_http(engine.clone())
        .remote_file(domain, path, &remote_caller(request, identity, scope, base))
        .await
}

/// The caller of a remote call: the token's account, never anything the
/// request says, as the agent the connected machine forwarded.
///
/// The holder is the local session the call came from when the request
/// names one ([`forwarded_session`]): a draft a share link opened holds
/// that session alone, and ends when the machine reports the session
/// closed ([`session_end`]) or by `IDLE_JOIN_LIMIT`. A request from a
/// machine older than 0.39.0 names none and gets the holder a sessionless
/// HTTP peer gets (decision D10): keyed by the account, ended by idleness.
fn remote_caller(
    request: &Value,
    identity: &McpIdentity,
    scope: &Scope,
    base: &WebBase,
) -> crate::mcp::Caller {
    let holder = match forwarded_session(request) {
        Some(session) => crate::join::Holder::Forwarded {
            account: identity.name.clone(),
            session,
        },
        None => crate::join::Holder::Token(identity.name.clone()),
    };
    crate::mcp::Caller {
        run_loop: None,
        scope: scope.clone(),
        account: Some(identity.name.clone()),
        client: Some(forwarded_client(request)),
        holder: Some(holder),
        base: base.clone(),
    }
}

/// The digest a connected machine names its local session by
/// (`crystalline_remote::Connection::session_digest`): 64 hex characters,
/// or `None` for anything else.
fn forwarded_session(request: &Value) -> Option<String> {
    request
        .get("session")
        .and_then(Value::as_str)
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

/// A connected machine's word that one of its sessions ended
/// ([`crystalline_remote::SESSION_END_COMMAND`]): every draft join that
/// session held for this account ends now. Answers how many ended; a
/// session nobody knows ends none.
fn session_end(engine: &Arc<Engine>, request: &Value, identity: &McpIdentity) -> Value {
    let ended = forwarded_session(request).map_or(0, |session| {
        engine.joins().end_holder(&crate::join::Holder::Forwarded {
            account: identity.name.clone(),
            session,
        })
    });
    json!({ "ended": ended })
}

/// A remote `tool` call, through `McpServer::remote_tool` on a server object
/// built for this one request, as the forwarded agent for the account
/// ([`remote_caller`]).
async fn remote_tool(
    engine: &Arc<Engine>,
    request: &Value,
    identity: &McpIdentity,
    scope: &Scope,
    base: &WebBase,
) -> Result<Value, crate::mcp::RemoteToolError> {
    let tool = request.get("tool").and_then(Value::as_str).unwrap_or("");
    if !REMOTE_TOOLS.contains(&tool) {
        return Err(crate::mcp::RemoteToolError::Refused(format!(
            "the tool '{tool}' {NOT_REMOTE}"
        )));
    }
    let args = request.get("args").cloned().unwrap_or_else(|| json!({}));
    // A person's yes to a question asked before, beside the arguments; one
    // that does not parse is no yes.
    let confirm = request
        .get("confirm")
        .cloned()
        .and_then(|c| serde_json::from_value(c).ok());
    crate::mcp::McpServer::new_http(engine.clone())
        .remote_tool(
            tool,
            args,
            &remote_caller(request, identity, scope, base),
            confirm,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTED: &str =
        "this domain's Reflection is served by alpha; move it with crystalline serve --take-over";

    fn identity(admin: bool) -> McpIdentity {
        McpIdentity {
            name: "keeper".into(),
            admin,
        }
    }

    /// What each command counts as for the usage metrics. A new command is
    /// added here once somebody has decided it.
    #[test]
    fn usage_has_a_decision_for_every_remote_command() {
        for command in REMOTE_COMMANDS {
            let mut request = json!({ "cmd": command, "tool": "discuss" });
            let expected = match *command {
                "tool" => Some(Action::Discuss),
                "reflect_mark_stale" => Some(Action::Write),
                "status"
                | "file"
                | "routing_bullets"
                | "hook_status"
                | "origin_status"
                | "origin_changes"
                | "automation_status"
                | "automation_prompt"
                | "automation_lease_take"
                | "automation_lease_renew"
                | "automation_lease_release"
                | "automation_run_record"
                | "automation_share"
                | "automation_runs"
                | "session_end"
                | "provision_bundle" => None,
                other => panic!("{other} has no decision"),
            };
            assert_eq!(person_action(&request), expected, "{command}");
            request["run_limit"] = json!({ "v": 1, "domains": [] });
            assert_eq!(person_action(&request), None, "{command} of a run");
            request.as_object_mut().unwrap().remove("run_limit");
            request["automatic"] = json!(true);
            assert_eq!(person_action(&request), None, "{command} of a hook");
        }
    }

    /// Spec Task 16 item 5: a forwarded refusal reads exactly as on a direct
    /// session: in plain words for an account that is no admin, word for
    /// word for an admin, through the `tool` and `file` envelope alike.
    #[test]
    fn a_non_admin_gets_plain_words_through_the_mount() {
        let refused = || Err(crate::mcp::RemoteToolError::Refused(HOSTED.to_string()));
        let plain = crate::engine::plain_refusal_text(HOSTED).unwrap();
        assert_eq!(
            verb_envelope(&identity(false), refused())["error"],
            json!(plain)
        );
        assert_eq!(
            verb_envelope(&identity(true), refused())["error"],
            json!(HOSTED)
        );
        let invalid = verb_envelope(
            &identity(false),
            Err(crate::mcp::RemoteToolError::Failed {
                message: HOSTED.to_string(),
                invalid: true,
            }),
        );
        assert_eq!(invalid["error"], json!(plain));
        assert_eq!(invalid["kind"], json!(crystalline_remote::INVALID_KIND));
    }
}
