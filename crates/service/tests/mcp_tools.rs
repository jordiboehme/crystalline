//! In-process rmcp duplex tests over the real tool router.
//!
//! A `tokio::io::duplex` pair connects an rmcp client to the `McpServer` in the
//! same process, driving the tools through the actual JSON-RPC path. The
//! engine shares an in-memory store; domains are real temp directories because
//! files are the source of truth.

mod support;

use std::sync::Arc;

use crystalline_core::config::{
    DomainEntry, GitHubConfig, GlobalConfig, ResponseFormat, ReviewMode, ServiceConfig,
};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::Engine;
use crystalline_service::Scope;
use crystalline_service::mcp::McpServer;
use rmcp::RoleClient;
use rmcp::model::{CallToolRequestParams, ClientConfig};
use rmcp::service::{Peer, RunningService};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use std::ffi::OsString;
use std::path::Path;

const OFF_RECORD: &str = "---\ntype: engram\ntitle: Gamma\npermalink: gamma\ntags:\n  - eng\nstatus: weird\n---\n\n# Gamma\n\nNo date.\n";
const OVERRIDES: &str = "verify:\n  rules:\n    T001: warning\n    T002: off\n";

struct Harness {
    _tmp: tempfile::TempDir,
    engine: Arc<Engine>,
    root: std::path::PathBuf,
}

impl Harness {
    async fn new(domains: &[&str]) -> Harness {
        Harness::build(domains, false, true).await
    }

    /// A harness whose engine serves the content API read-only.
    async fn new_read_only(domains: &[&str]) -> Harness {
        Harness::build(domains, true, true).await
    }

    /// A harness whose engine keeps the default TOON response format, for
    /// the dedicated format tests; every other test pins json so its
    /// assertions stay on data semantics over byte-identical JSON.
    async fn new_toon(domains: &[&str]) -> Harness {
        Harness::build(domains, false, false).await
    }

    async fn build(domains: &[&str], read_only: bool, pin_json: bool) -> Harness {
        Harness::build_tweaked(domains, read_only, pin_json, |_, _| {}).await
    }

    /// [`Harness::build`], with `tweak` run over the configuration and the
    /// root once the domain folders exist and before the engine is built.
    async fn build_tweaked(
        domains: &[&str],
        read_only: bool,
        pin_json: bool,
        tweak: impl FnOnce(&mut GlobalConfig, &Path),
    ) -> Harness {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let mut cfg = GlobalConfig::default();
        for d in domains {
            let dir = root.join(d);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("MANIFEST.md"),
                format!(
                    "---\ntype: manifest\ntitle: {d}\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {d}\n\n## Scope\n\n- Everything about {d}\n\n## When to Use\n\n- Route here for {d} questions\n"
                ),
            )
            .unwrap();
            cfg.domains.insert(d.to_string(), DomainEntry::file(dir));
        }
        tweak(&mut cfg, &root);
        if pin_json {
            cfg.service = Some(ServiceConfig {
                response_format: Some(ResponseFormat::Json),
                ..ServiceConfig::default()
            });
        }
        let config_path = root.join("config.yaml");
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
        // The `configure` tool's snapshot reads the GitHub credential once
        // github.enabled is on, and a test here can turn it on mid-call, so
        // point the token store at the tempdir: nothing in this file may
        // reach the developer's real OS keychain.
        let token_store = root.join("token-store");
        std::fs::create_dir_all(&token_store).unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Arc::new(
            Engine::new(
                Arc::new(StoreLock::new(store)),
                cfg,
                None,
                Some(config_path),
            )
            .with_token_store_dir(token_store)
            // `remove_domain` sweeps the overlay journal, and the sweep is a
            // recursive delete: it belongs inside the temp directory like
            // everything else this harness writes.
            .with_state_dir(root.join("state"))
            .with_read_only(read_only),
        );
        engine.sync(None).await.unwrap();
        Harness {
            _tmp: tmp,
            engine,
            root,
        }
    }

    async fn connect(
        &self,
    ) -> (
        RunningService<RoleClient, ClientConfig>,
        RunningService<rmcp::RoleServer, McpServer>,
    ) {
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        // The server handshake blocks until the client sends `initialize`, so the
        // two must run concurrently.
        let engine = self.engine.clone();
        let server_task =
            tokio::spawn(
                async move { rmcp::serve_server(McpServer::new(engine), server_io).await },
            );
        let client = rmcp::serve_client(named_client(), client_io).await.unwrap();
        let server = server_task.await.unwrap().unwrap();
        (client, server)
    }

    /// [`Harness::connect`] over the HTTP transport, which with no identity
    /// extension inserted is [`crystalline_service::Scope::Anonymous`] - the
    /// legacy open tier, the one scope reachable in-process that is narrower
    /// than the machine owner's.
    async fn connect_http(
        &self,
    ) -> (
        RunningService<RoleClient, ClientConfig>,
        RunningService<rmcp::RoleServer, McpServer>,
    ) {
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let engine = self.engine.clone();
        let server_task = tokio::spawn(async move {
            rmcp::serve_server(McpServer::new_http(engine), server_io).await
        });
        let client = rmcp::serve_client(named_client(), client_io).await.unwrap();
        let server = server_task.await.unwrap().unwrap();
        (client, server)
    }
}

/// The name and the version of the clients a [`Harness`] connects.
const CLIENT: [&str; 2] = ["tools-test", "1.2.3"];

/// A client that says who it is. One that does not carries the name of the
/// MCP library, which is the writer of nothing.
fn named_client() -> ClientConfig {
    let mut info = ClientConfig::default();
    info.client_info = rmcp::model::Implementation::new(CLIENT[0], CLIENT[1]);
    info
}

/// Call a tool, returning its JSON body on success.
async fn call(peer: &Peer<RoleClient>, tool: &str, args: Value) -> Result<Value, String> {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Value::Object(map) = args {
        params = params.with_arguments(map);
    }
    match peer.call_tool(params).await {
        Ok(result) => {
            let v = serde_json::to_value(&result).unwrap();
            let text = v
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Ok(serde_json::from_str(text).unwrap_or(Value::String(text.to_string())))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Call a tool and return the whole `CallToolResult`, so a test can tell a
/// tool-level refusal (`is_error: true`, whose text the caller's client
/// renders) from a JSON-RPC protocol error (which clients render opaquely).
/// The gates this task moved off the listing refuse in the first shape, on
/// purpose: see rmcp 3.1.2 `handler/server.rs:454-480`.
async fn call_result(
    peer: &Peer<RoleClient>,
    tool: &str,
    args: Value,
) -> rmcp::model::CallToolResult {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Value::Object(map) = args {
        params = params.with_arguments(map);
    }
    peer.call_tool(params).await.unwrap_or_else(|e| {
        panic!("{tool} must answer rather than fail at the protocol level: {e}")
    })
}

/// The text of a tool result's first content block.
fn result_text(result: &rmcp::model::CallToolResult) -> String {
    serde_json::to_value(result)
        .unwrap()
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Call a tool, returning the raw text of its first content block on success.
async fn call_text(peer: &Peer<RoleClient>, tool: &str, args: Value) -> Result<String, String> {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Value::Object(map) = args {
        params = params.with_arguments(map);
    }
    match peer.call_tool(params).await {
        Ok(result) => {
            let v = serde_json::to_value(&result).unwrap();
            Ok(v.pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// A title that will not read back the way it was written reaches the agent
/// that wrote it, under the DEFAULT response format rather than only in JSON.
/// The write receipt is a confirmation, so it stays compact JSON while the
/// list-shaped tools render TOON, and the notices ride inside it - an agent
/// that only learned about the nested permalink weeks later, through a link
/// that would not resolve, is the whole case for the key existing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_title_that_will_not_read_back_reaches_the_agent_that_wrote_it() {
    let h = Harness::new_toon(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let slashed = call_text(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Q3/Q4 planning", "content": "What the quarter holds." }),
    )
    .await
    .unwrap();
    let receipt: Value = serde_json::from_str(&slashed).unwrap_or_else(|e| {
        panic!("the confirmation is JSON under the TOON default: {e}: {slashed}")
    });
    assert_eq!(receipt["permalink"], "q3/q4-planning");
    let notice = receipt["notices"][0]
        .as_str()
        .unwrap_or_else(|| panic!("the notice reached the agent: {slashed}"));
    assert!(
        notice.contains("q3/q4-planning") && notice.contains("folder"),
        "whole, not truncated by the renderer: {notice}"
    );

    let coloned = call_text(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Murmur: the dispatch pipeline",
            "content": "How dispatch works."
        }),
    )
    .await
    .unwrap();
    let receipt: Value = serde_json::from_str(&coloned).unwrap();
    let notice = receipt["notices"][0]
        .as_str()
        .unwrap_or_else(|| panic!("and so does the colon's: {coloned}"));
    assert!(
        notice.contains("`[[murmur-the-dispatch-pipeline]]`")
            && notice.contains("`[[eng:murmur-the-dispatch-pipeline]]`"),
        "naming the two forms that always resolve, both of them pasteable: {notice}"
    );

    // A plain title's receipt gains no key at all.
    let plain = call_text(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Plain title", "content": "Nothing surprising." }),
    )
    .await
    .unwrap();
    let receipt: Value = serde_json::from_str(&plain).unwrap();
    assert!(receipt.get("notices").is_none(), "{plain}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_shaped_responses_default_to_toon_and_configure_restores_json() {
    let h = Harness::new_toon(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Alpha", "content": "Alpha knowledge", "tags": ["alpha"] }),
    )
    .await
    .unwrap();

    // The default format serves search results as TOON: an envelope of
    // key: value lines with a tabular hits header, not a JSON object.
    let text = call_text(peer, "search_engrams", json!({ "query": "alpha" }))
        .await
        .unwrap();
    assert!(
        !text.trim_start().starts_with('{'),
        "TOON expected, got JSON: {text}"
    );
    assert!(
        text.contains("count: 1"),
        "TOON envelope line expected: {text}"
    );
    assert!(
        text.contains("hits[1]{"),
        "tabular hits header expected: {text}"
    );

    // A confirmation tool stays compact JSON under the same default.
    let confirm = call_text(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Beta", "content": "Beta knowledge" }),
    )
    .await
    .unwrap();
    assert!(
        confirm.starts_with('{'),
        "confirmations stay JSON: {confirm}"
    );

    // configure switches the format back to plain JSON at runtime. Its own
    // response to the set call is TOON (configure is a list-shaped tool and
    // the switch applies from the next call on), so take the raw text and
    // ignore it.
    call_text(
        peer,
        "configure",
        json!({ "set": { "service.response_format": "json" } }),
    )
    .await
    .unwrap();
    let text = call_text(peer, "search_engrams", json!({ "query": "alpha" }))
        .await
        .unwrap();
    assert!(
        text.starts_with('{'),
        "json mode restores compact JSON: {text}"
    );
}

/// What a default install actually lists: every tool except the six that do
/// nothing but talk to a forge nobody connected.
///
/// MCP 2026-07-28 (SEP-2567) forbids `tools/list` varying per connection or as
/// a side effect of another request on the connection. Two gates read that
/// differently and both are deliberate. `Engine::provisioning_offered` has no single
/// setting to point at - `add_domain` and `update_domain` can create a
/// declaration mid-call - so `provision` is listed always and refuses its
/// mutating actions. `github.enabled` is one shared setting, so hiding on it
/// keeps every client's answer identical at any given instant; what a flip
/// owes is an announcement, and `tests/mcp/mcp_subscriptions.rs` is where that is
/// pinned. `read_only` gates the listing as it always did: fixed at engine
/// construction (`Engine::with_read_only` takes `self` by value), no request
/// can move it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_writable_default_install_lists_everything_but_the_collaboration_surface() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();
    for expected in [
        "add_domain",
        "browse_domain",
        "build_context",
        // The enable path, never hidden by the gate it opens.
        "configure",
        "delete_engram",
        // The Reflection tools are listed whatever the domains say; they
        // refuse at call time where Reflection is off.
        "discuss",
        "edit_engram",
        "evolve_engrams",
        "infer_schema",
        "list_domains",
        "move_engram",
        // Nothing here declares a `## Provisioning` section, and `provision`
        // is listed all the same; its mutating actions refuse instead.
        "provision",
        "read_engram",
        "read_reflection",
        "recent_activity",
        "reflect",
        "remove_domain",
        "search_engrams",
        "skills",
        "split_engram",
        "validate_engrams",
        "vocabulary",
        "write_engram",
        "write_reflection",
    ] {
        assert!(names.contains(&expected.to_string()), "missing {expected}");
    }
    // GitHub collaboration is off in this harness, so the six tools that need
    // it are withheld rather than listed-and-refusing. Calling one by name
    // still reaches the handler and says how to turn it on
    // (`hidden_collab_tools_refuse_at_call_time_when_github_is_disabled` in
    // tests/collab/mcp_collab.rs).
    for hidden in [
        "share_changes",
        "update_domain",
        "origin_status",
        "resolve_conflict",
        "withdraw_proposal",
        "discard_changes",
    ] {
        assert!(
            !names.contains(&hidden.to_string()),
            "{hidden} must be withheld while github.enabled is off: {names:?}"
        );
    }
    assert_eq!(names.len(), 24, "every tool, exactly once: {names:?}");

    // The deterministic-ordering SHOULD on `/server/tools`, satisfied by
    // rmcp's `ToolRouter::list_all` (3.1.2 `handler/server/router/tool.rs:588`
    // sorts by name). Pinned here rather than inherited by luck.
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "tools/list is ordered by name");
}

/// No agent administers a private domain.
///
/// The identity plan's own line: agents INHERIT visibility - an MCP session
/// acts as the account whose token it carries, and every read and write it
/// makes is already filtered by that account's memberships - and they do not
/// hand it out. Inviting somebody into a domain, changing a level, handing a
/// domain on and deciding whether a domain is private at all are decisions a
/// person makes, over REST or at the `crystalline` CLI.
///
/// Pinned as a property of the whole list rather than as five absent names,
/// because the failure mode is a LATER task adding a membership verb because
/// it was convenient, not somebody re-adding one of today's names. Both the
/// default install and the collaboration-enabled list are checked: the gated
/// surface is where such a tool would most plausibly land.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_tool_administers_a_domains_membership() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    call(
        client.peer(),
        "configure",
        json!({"set": {"github.enabled": "true"}}),
    )
    .await
    .unwrap();
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    for tool in &tools.tools {
        let name = tool.name.to_string();
        for word in ["member", "invite", "visibility", "private"] {
            assert!(
                !name.contains(word),
                "'{name}' looks like a membership verb: agents inherit what \
                 they may see and never administer it"
            );
        }
    }
}

/// Turning collaboration on adds exactly the six tools it enables, and takes
/// them away again when it goes back off.
///
/// This is the one list on this server that moves, and the reading of SEP-2567
/// behind it: the prohibition is on two clients getting different answers at
/// the same moment, not on a shared setting changing what everybody is served
/// from the next call on. The obligation the "MAY change over time" clause
/// carries is the announcement, and `tests/mcp/mcp_subscriptions.rs` pins who
/// receives it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flipping_github_enabled_moves_the_tool_list_by_exactly_the_six() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let before: Vec<String> = peer
        .list_tools(Default::default())
        .await
        .unwrap()
        .tools
        .iter()
        .map(|t| t.name.to_string())
        .collect();

    // Prove the flip really landed, so the invariance below cannot pass
    // because nothing happened.
    let snapshot = call(
        peer,
        "configure",
        json!({ "set": { "github.enabled": "true" } }),
    )
    .await
    .unwrap();
    assert_ne!(
        snapshot["github"]["github_enabled"],
        json!(false),
        "the setting must actually be on: {snapshot}"
    );

    let after: Vec<String> = peer
        .list_tools(Default::default())
        .await
        .unwrap()
        .tools
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    let gated = [
        "share_changes",
        "update_domain",
        "origin_status",
        "resolve_conflict",
        "withdraw_proposal",
        "discard_changes",
    ];
    for tool in gated {
        assert!(
            !before.contains(&tool.to_string()),
            "{tool} was withheld while the setting was off: {before:?}"
        );
        assert!(
            after.contains(&tool.to_string()),
            "{tool} appears once it is on: {after:?}"
        );
    }
    assert_eq!(
        after.len(),
        before.len() + gated.len(),
        "exactly the six arrived and nothing else moved: {before:?} -> {after:?}"
    );

    // And back again: the gate reads the live setting rather than latching on
    // the first flip, so unsetting the key restores the default install's list.
    let snapshot = call(peer, "configure", json!({ "unset": ["github.enabled"] }))
        .await
        .unwrap();
    assert_ne!(
        snapshot["github"]["github_enabled"],
        json!(true),
        "the setting must actually be off again: {snapshot}"
    );
    let restored: Vec<String> = peer
        .list_tools(Default::default())
        .await
        .unwrap()
        .tools
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(restored, before, "the gate is live in both directions");
}

/// The same prohibition for the last gate that had a request-mutable input.
/// `skills.serve` is `configure`-settable, and it used to be read live on
/// every list call, so a flip moved three lists on the connection that flipped
/// it. The effective value is now snapshotted while the engine is built
/// (`Engine::skills_serve`), so `configure` writes the setting for the next
/// daemon start and this connection's lists cannot move.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tool_list_does_not_move_across_a_configure_that_flips_skills_serve() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let before: Vec<String> = peer
        .list_tools(Default::default())
        .await
        .unwrap()
        .tools
        .iter()
        .map(|t| t.name.to_string())
        .collect();

    // Prove the write really landed, so the invariance below cannot pass
    // because the call failed: in rmcp 3.1.2 a bad-parameters call comes back
    // as a tool-level error, which `call(...).unwrap()` would not catch.
    let snapshot = call(
        peer,
        "configure",
        json!({ "set": { "skills.serve": "false" } }),
    )
    .await
    .unwrap();
    let written = snapshot["settings"]
        .as_array()
        .and_then(|s| s.iter().find(|v| v["key"] == json!("skills.serve")))
        .cloned()
        .expect("the key is in the registry snapshot");
    assert_eq!(
        written["value"],
        json!("false"),
        "the setting must actually be written: {snapshot}"
    );

    let after: Vec<String> = peer
        .list_tools(Default::default())
        .await
        .unwrap()
        .tools
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(
        before, after,
        "the surface a connection is listed cannot move under it"
    );
}

/// Hiding a tool never disables it. All six GitHub-gated tools here are
/// withheld from the listing while the setting is off and still answer a call
/// by name, with a **tool-level** error - the shape whose text the caller's
/// client actually renders - naming the setting and the call that flips it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_github_gated_tools_refuse_at_call_time_and_name_the_setting() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let cases: [(&str, Value); 6] = [
        ("share_changes", json!({ "domain": "eng" })),
        ("update_domain", json!({})),
        ("origin_status", json!({})),
        (
            "resolve_conflict",
            json!({ "domain": "eng", "path": "a.md", "resolution": "mine" }),
        ),
        ("withdraw_proposal", json!({ "domain": "eng" })),
        (
            "discard_changes",
            json!({ "domain": "eng", "paths": ["a.md"] }),
        ),
    ];
    for (tool, args) in cases {
        let result = call_result(peer, tool, args).await;
        assert_eq!(
            result.is_error,
            Some(true),
            "{tool} must refuse while github.enabled is off"
        );
        let text = result_text(&result);
        assert!(
            text.contains("github.enabled") && text.contains("configure"),
            "{tool}'s refusal must name the setting and how to change it: {text}"
        );
    }
}

/// And the descriptions carry the same dependency, because SEP-2567 puts it
/// "in the tool's input schema and description rather than in the list
/// result". A tool that is listed and sometimes refuses has to say so where a
/// client's tool search can read it.
///
/// `provision` is that shape on any instance. The collaboration tools are that
/// shape once `github.enabled` is on - which is when they are listed at all -
/// so the setting is flipped here first, and the descriptions are read off the
/// list a collaborating client actually sees.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_descriptions_of_the_call_time_gated_tools_state_their_condition() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "configure",
        json!({ "set": { "github.enabled": "true" } }),
    )
    .await
    .unwrap();
    let tools = peer.list_tools(Default::default()).await.unwrap();
    let description = |name: &str| {
        tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} is listed"))
            .description
            .as_deref()
            .unwrap_or_default()
            .to_string()
    };
    for name in [
        "share_changes",
        "update_domain",
        "origin_status",
        "resolve_conflict",
        "withdraw_proposal",
        "discard_changes",
    ] {
        let text = description(name);
        assert!(
            text.contains("github.enabled"),
            "{name}'s description must name the setting it needs: {text}"
        );
    }
    let provision = description("provision");
    assert!(
        provision.contains("## Provisioning"),
        "provision's description must name what has to declare before it can act: {provision}"
    );
    for word in ["take", "skip", "optional"] {
        assert!(
            provision.contains(word),
            "provision's description must name `{word}`: {provision}"
        );
    }
    assert!(
        provision.contains("your own decision on your account")
            && provision.contains("config.yaml"),
        "provision's description must say where a member's decision and the admin's live: {provision}"
    );
    for name in ["reflect", "read_reflection", "write_reflection", "discuss"] {
        let text = description(name);
        assert!(
            text.contains("reflection: on"),
            "{name}'s description must name the switch it needs: {text}"
        );
    }
    let read = description("read_reflection");
    assert!(
        read.contains("query") && read.contains("search_type"),
        "{read}"
    );
    // Open point 1: write_reflection names the section operations it shares
    // with edit_engram.
    let write = description("write_reflection");
    assert!(
        write.contains("replace_section") && write.contains("insert_after_section"),
        "{write}"
    );
    // A novel skill is found through the text that points to it: the write
    // names the presentation skill and how to read it without an install.
    assert!(
        write.contains("crystalline-presentation") && write.contains("skills tool"),
        "{write}"
    );
    // The bookkeeping is Crystalline's: the write says so, so an agent does
    // not invent id lines or a reflection: block.
    assert!(
        write.contains("Crystalline gives a new heading its id line; never write one yourself.")
            && write.contains("The `reflection:` frontmatter key is Crystalline's bookkeeping; never write it (pass `sources` instead)."),
        "{write}"
    );
    // A freshness in `m` is months, the one grammar build_context shares;
    // the write says so, as Fluid's custom freshness note does.
    assert!(
        write.contains("m means months and there is no minute unit"),
        "{write}"
    );
    // The skills tool is found when an agent is about to present a page.
    let skills = description("skills");
    assert!(
        skills.contains("present reflections")
            && skills.contains("callouts")
            && skills.contains("diagrams")
            && skills.contains("tables"),
        "{skills}"
    );
    // Discuss teaches the conventional comment shape.
    let discuss = description("discuss");
    assert!(
        discuss.contains("`<label> [decorations]: <subject>`") && discuss.contains("non-blocking"),
        "discuss must teach conventional comments: {discuss}"
    );
    // And who closes a person's thread.
    assert!(
        discuss.contains(
            "Answer a person's thread and leave it open. The person who opened it resolves it."
        ),
        "discuss must say who resolves a thread: {discuss}"
    );
}

/// T8-a: configure says up front which domain calls it refuses, so an agent
/// does not learn them one refusal at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_configure_description_names_its_domain_refusals() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let configure = tools
        .tools
        .iter()
        .find(|t| t.name == "configure")
        .expect("configure tool present");
    let text = configure.description.as_deref().unwrap_or("");
    for needle in [
        "switching read_only off",
        "any other change on a read-only domain",
        "a domain that reviews changes",
        "a virtual domain",
        "A domain from a connected server is answered by that server",
    ] {
        assert!(text.contains(needle), "configure names {needle}: {text}");
    }
}

/// build_context names the node fields, the tentative statuses, and that
/// `draft: true` is the caller's own unshared copy, never the status draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_build_context_description_tells_the_draft_flag_from_the_draft_status() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let tool = tools
        .tools
        .iter()
        .find(|t| t.name == "build_context")
        .expect("build_context tool present");
    let text = tool.description.as_deref().unwrap_or("");
    for needle in [
        "status, tags and seed",
        "status draft, proposed, idea, poc or open",
        "A node with draft: true is your own unshared copy in a review-mode domain, not the status draft.",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }
}

/// The salience prior (Tasks 1-4) is invisible to an agent unless the tool
/// copy teaches it: `write_engram` documents the `salience` metadata key an
/// agent sets to mark exceptionally valuable knowledge, and `search_engrams`
/// documents that hybrid ranking lifts a salient hit without ever excluding
/// one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_salience() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();

    let write = tools
        .tools
        .iter()
        .find(|t| t.name == "write_engram")
        .expect("write_engram tool present");
    let write_description = write.description.as_deref().unwrap_or("");
    assert!(
        write_description.to_lowercase().contains("salience"),
        "write_engram teaches salience: {write_description}"
    );

    let search = tools
        .tools
        .iter()
        .find(|t| t.name == "search_engrams")
        .expect("search_engrams tool present");
    let search_description = search.description.as_deref().unwrap_or("");
    assert!(
        search_description.to_lowercase().contains("salience"),
        "search_engrams teaches salience: {search_description}"
    );
}

/// The opening sentence of a tool description, up to its first `. `.
fn opening_sentence(description: &str) -> &str {
    description
        .split_once(". ")
        .map_or(description, |(first, _)| first)
}

/// A client with no session hook learns when to search from the tool list
/// alone, and a client that cuts a long description keeps its start. So the
/// first sentence of `search_engrams` says when to call it: before an answer
/// from memory or a web search, also for research, compare, evaluate and
/// recommend questions. The mechanics follow it unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_engrams_opens_with_when_to_call_it() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let description = |name: &str| -> String {
        tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .and_then(|t| t.description.as_deref())
            .unwrap_or_else(|| panic!("{name} tool present"))
            .to_string()
    };

    let search = description("search_engrams");
    let opening = opening_sentence(&search);
    for needle in [
        "Call this first",
        "answer from memory",
        "web search",
        "research, compare, evaluate and recommend",
    ] {
        assert!(opening.contains(needle), "{needle}: {opening}");
    }
    assert!(
        search.contains(
            ". Search across every registered domain by default (an all-domain sweep) or a chosen few"
        ),
        "the mechanics follow the opening sentence: {search}"
    );

    // build_context needs an anchor, so it opens with where that anchor comes
    // from instead of competing with search_engrams for the first call.
    let context = description("build_context");
    let opening = opening_sentence(&context);
    for needle in [
        "after search_engrams",
        "anchor",
        "before a task or an answer",
    ] {
        assert!(opening.contains(needle), "{needle}: {opening}");
    }
}

/// The Claude Desktop extension lists its own line for each tool, so those
/// lines and the server's descriptions have to name the same triggers: each
/// trigger below appears in the opening sentence of the description and in the
/// extension line, whatever the wording around it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_desktop_lines_and_the_server_openings_name_the_same_triggers() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let triggers: [(&str, &[&str]); 2] = [
        (
            "search_engrams",
            &[
                "memory",
                "guess",
                "web search",
                "research, compare, evaluate and recommend",
            ],
        ),
        (
            "build_context",
            &["search_engrams", "anchor", "before a task or an answer"],
        ),
    ];
    for (name, words) in triggers {
        let description = tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .and_then(|t| t.description.as_deref())
            .unwrap_or_else(|| panic!("{name} tool present"))
            .to_lowercase();
        let opening = opening_sentence(&description);
        let line = crystalline_core::desktop_extension::TOOLS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, d)| d.to_lowercase())
            .unwrap_or_else(|| panic!("{name} in the extension"));
        for word in words {
            assert!(
                opening.contains(word),
                "{name} server opening lacks {word}: {opening}"
            );
            assert!(
                line.contains(word),
                "{name} extension line lacks {word}: {line}"
            );
        }
    }
}

/// How often an acknowledgment stacks is a rule-by-rule fact, and `edit_engram`
/// is where an agent learns it. The stacking clause has to name `V301` and
/// `V302`: they are the only rules whose entries are kept per pair. Stated
/// generally it is false of `V103`, which fires once per reciprocal pair and so
/// can raise several findings on one engram whose acknowledgments replace one
/// another - an agent reading the general form would expect a second note to
/// sit beside the first and find it had overwritten it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_which_rule_acknowledges_per_pair() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();

    let edit = tools
        .tools
        .iter()
        .find(|t| t.name == "edit_engram")
        .expect("edit_engram tool present");
    let text = edit.description.as_deref().unwrap_or("");
    // Clause by clause rather than as one string, so the check is about which
    // claim names the rule and not about how the rest of the copy is worded.
    let stacking: Vec<&str> = text
        .split(['.', ';'])
        .filter(|clause| clause.contains("beside the first"))
        .collect();
    assert_eq!(
        stacking.len(),
        1,
        "edit_engram teaches stacking exactly once: {text}"
    );
    assert!(
        stacking[0].contains("V301"),
        "the clause that says a second acknowledgment is kept has to name the \
         one rule that keeps it: {}",
        stacking[0]
    );
    assert!(
        stacking[0].contains("V302"),
        "and the other rule that keeps it: {}",
        stacking[0]
    );
}

/// Working in a document somebody has open is not a private act, and both
/// verbs that can do it say so.
///
/// An agent that reads or edits a live document appears in that person's
/// participant strip by name for a minute. That is a fact about the agent's
/// own visibility rather than about the engram, so it belongs where an agent
/// learns what a verb does - in the description it is handed - and not only in
/// the code that does it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_that_working_in_an_open_document_is_seen() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();

    for name in ["read_engram", "edit_engram"] {
        let text = tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} tool present"))
            .description
            .as_deref()
            .unwrap_or("")
            .to_lowercase();
        assert!(
            text.contains("participant strip"),
            "{name} teaches where the person sees the agent: {text}"
        );
        assert!(
            text.contains("for a minute"),
            "{name} teaches how long that name stands: {text}"
        );
    }
}

/// And that replacing one wholesale is not something an agent does quietly:
/// `write_engram` teaches the refusal, and names the verb to reach for when the
/// change is a targeted one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_that_a_wholesale_overwrite_is_refused() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();

    let text = tools
        .tools
        .iter()
        .find(|t| t.name == "write_engram")
        .expect("write_engram tool present")
        .description
        .as_deref()
        .unwrap_or("")
        .to_lowercase();
    assert!(
        text.contains("an overwrite of a live document is refused and names who is in there"),
        "write_engram teaches that an overwrite of an open document is refused: {text}"
    );
    assert!(
        !text.contains("asks them first"),
        "and no longer that anybody is asked: {text}"
    );
    assert!(
        text.contains("edit_engram"),
        "and names the targeted verb to use instead: {text}"
    );
}

/// Review mode is a routing decision every write-facing tool's description
/// has to teach on its own, since a model reads one tool's copy at a time:
/// every write verb (`write_engram`, `edit_engram`, `move_engram`,
/// `delete_engram`, `split_engram`) names where its write lands and what a
/// `draft` receipt means, `read_engram` names that a live editor is read
/// through the live document, `share_changes` names what a review-mode share
/// carries and `evolve_engrams` names that the sweep covers an agent's own
/// drafts too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_review_mode() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    // share_changes is one of the six collaboration tools withheld from
    // tools/list while github.enabled is off; turn it on so its description
    // is there to read, the same way
    // flipping_github_enabled_moves_the_tool_list_by_exactly_the_six does.
    call(
        peer,
        "configure",
        json!({ "set": { "github.enabled": "true" } }),
    )
    .await
    .unwrap();
    let tools = peer.list_tools(Default::default()).await.unwrap();

    let description_of = |name: &str| {
        tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} tool present"))
            .description
            .as_deref()
            .unwrap_or("")
            .to_lowercase()
    };

    for name in [
        "write_engram",
        "edit_engram",
        "move_engram",
        "delete_engram",
        "split_engram",
    ] {
        let text = description_of(name);
        assert!(
            text.contains("review mode") && text.contains("private draft"),
            "{name} teaches where a write in a review-mode domain lands: {text}"
        );
        assert!(
            text.contains("share_changes proposes exactly your drafts"),
            "and that share_changes is what proposes it for review: {text}"
        );
        assert!(
            text.contains("receipt marked draft means the tree did not move"),
            "and what a draft receipt means: {text}"
        );
    }

    let read = description_of("read_engram");
    // "live document" alone does not bite: the description carried it before
    // this sentence existed ("Reading a live document is not a private
    // act"), so a reword that dropped "live editor" while keeping that older
    // sentence would still pass a conjunction of only those two.
    // "participant strip" does not bite either - it entered `read_engram` in
    // Task 15 (an ancestor of Task 18, the commit this pin means to bite on)
    // and is already pinned by
    // `tool_descriptions_teach_that_working_in_an_open_document_is_seen`. "so
    // you see what the person sees" is the phrase that came in WITH Task 18's
    // sentence and nowhere else, so it is what actually strengthens this
    // conjunction against a reword of that sentence.
    //
    // The needle lost its "always" when the sentence did. The claim was not
    // true on the path a share-link takes: a granted read answers the draft
    // row its author last saved, never their open document (ruled onto the
    // backlog, `plans/backlog.md`), so the description says which reads are
    // live and the second half of this assertion pins the qualification rather
    // than the promise it replaced.
    assert!(
        read.contains("live editor")
            && read.contains("live document")
            && read.contains("so you see what the person sees")
            && read.contains(
                "a draft you reach with a share_link answers its author's last \
                              saved text"
            ),
        "read_engram teaches that a live editor is read through the live document, \
         and which read is answered from the row instead: {read}"
    );

    let share = description_of("share_changes");
    assert!(
        share.contains("review-mode domain") && share.contains("exactly your draft entries"),
        "share_changes teaches what a review-mode share carries: {share}"
    );

    let evolve = description_of("evolve_engrams");
    assert!(
        evolve.contains("review-mode domain") && evolve.contains("your own drafts too"),
        "evolve_engrams teaches that the sweep covers an agent's own drafts too: {evolve}"
    );
}

/// Folder hierarchy inside a domain is invisible to an agent unless the tool
/// copy teaches it: `write_engram` documents the `folder` argument and the
/// `build_context` glob it unlocks, and `move_engram` says a destination
/// inside the same domain is a normal re-filing move.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_folders() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();

    let write = tools
        .tools
        .iter()
        .find(|t| t.name == "write_engram")
        .expect("write_engram tool present");
    let write_description = write.description.as_deref().unwrap_or("").to_lowercase();
    assert!(
        write_description.contains("folder"),
        "write_engram teaches the folder argument: {write_description}"
    );
    assert!(
        write_description.contains("build_context"),
        "write_engram names the build_context glob a folder unlocks: {write_description}"
    );

    let move_tool = tools
        .tools
        .iter()
        .find(|t| t.name == "move_engram")
        .expect("move_engram tool present");
    let move_description = move_tool
        .description
        .as_deref()
        .unwrap_or("")
        .to_lowercase();
    assert!(
        move_description.contains("same domain"),
        "move_engram teaches the same-domain re-file: {move_description}"
    );
    assert!(
        move_description.contains("subfolder"),
        "move_engram names the topic subfolder a cluster earns: {move_description}"
    );
    assert!(
        move_description.contains("[[old#heading]]"),
        "move_engram names the heading link it keeps: {move_description}"
    );
    assert!(
        !move_description.contains("never resolves"),
        "move_engram no longer calls a heading link dead: {move_description}"
    );
}

/// A remote client never sees the initialize instructions, so `list_domains`
/// with `include_routing` has to carry the behavior rules itself: the response
/// returns exactly the shared bullet set, read-write here and the read-only
/// set in a read-only deployment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_domains_routing_carries_the_behavior_rules() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let plain = call(peer, "list_domains", json!({})).await.unwrap();
    assert!(
        plain.get("behavior").is_none(),
        "behavior rides along with include_routing only: {plain}"
    );

    let routed = call(peer, "list_domains", json!({ "include_routing": true }))
        .await
        .unwrap();
    assert_eq!(
        routed["behavior"],
        json!(crystalline_core::behavior_bullets(false))
    );

    let ro = Harness::new_read_only(&["eng"]).await;
    let (ro_client, _ro_server) = ro.connect().await;
    let ro_routed = call(
        ro_client.peer(),
        "list_domains",
        json!({ "include_routing": true }),
    )
    .await
    .unwrap();
    assert_eq!(
        ro_routed["behavior"],
        json!(crystalline_core::behavior_bullets(true))
    );
}

/// Every domain in `list_domains` carries its canonical name, its aliases,
/// how it got its name, whether that name is shadowed and whether a rename
/// has it paused right now - and `renaming` rides along even when false, so
/// the rows stay uniform enough for the TOON encoder to render them as one
/// tabular block rather than falling back to the expanded list form.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_domains_carries_name_fields_as_uniform_toon_columns() {
    let h = Harness::new_toon(&["eng", "ops"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let text = call_text(peer, "list_domains", json!({})).await.unwrap();
    let header = text
        .lines()
        .find(|line| line.trim_start().starts_with("domains["))
        .unwrap_or_else(|| panic!("no tabular domains header: {text}"));
    for column in [
        "canonical_name",
        "aliases",
        "name_origin",
        "shadowed",
        "renaming",
    ] {
        assert!(
            header.contains(column),
            "the tabular header names every column, {column} included: {header}"
        );
    }
    // Only the JSON API says whether a domain has a MANIFEST.
    assert!(!text.contains("has_manifest"), "{text}");
}

/// The `configure` tool's `set` and `unset` inputs must advertise the plain
/// `object`/`array` JSON Schema `type` rather than a `["object", "null"]` or
/// `["array", "null"]` union: some MCP clients (Claude Desktop) do not
/// recognize the union form and stringify object/array values on the wire,
/// which then fails to deserialize with `expected a map`/`expected a sequence`.
/// Regression guard for that class of client-side stringification.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_tool_schema_advertises_plain_object_and_array_types() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let configure = tools
        .tools
        .iter()
        .find(|t| t.name == "configure")
        .expect("configure tool present");
    let schema = serde_json::to_value(&configure.input_schema).unwrap();
    let set_type = &schema["properties"]["set"]["type"];
    assert_eq!(
        set_type,
        &json!("object"),
        "configure.set must advertise a plain object type, got {set_type}"
    );
    let unset_type = &schema["properties"]["unset"]["type"];
    assert_eq!(
        unset_type,
        &json!("array"),
        "configure.unset must advertise a plain array type, got {unset_type}"
    );
    assert_eq!(
        schema["properties"]["domain"]["type"],
        json!("string"),
        "configure.domain must advertise a plain string type"
    );
}

/// `configure` with a domain answers how that domain behaves instead of the
/// settings page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_with_a_domain_answers_the_domain_view() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let out = call(peer, "configure", json!({ "domain": "eng" }))
        .await
        .unwrap();
    assert_eq!(out["domain"], "eng", "{out}");
    assert_eq!(out["policies"].as_array().unwrap().len(), 11);
    assert_eq!(out["sections"].as_array().unwrap().len(), 4);
    assert_eq!(out["rules"]["available"], true);
    assert_eq!(out["how"].as_array().unwrap().len(), 4);
    assert!(
        out.get("settings").is_none(),
        "not the settings page: {out}"
    );
}

/// The view is list-shaped, so it renders as TOON under the default format.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_with_a_domain_is_toon_by_default() {
    let h = Harness::new_toon(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let text = call_text(client.peer(), "configure", json!({ "domain": "eng" }))
        .await
        .unwrap();
    assert!(
        serde_json::from_str::<Value>(&text).is_err(),
        "TOON, not JSON: {text}"
    );
    assert!(
        text.contains("sharing") && text.contains("When to Use"),
        "{text}"
    );
}

/// A virtual domain has no `.crystalline.yaml`, and the view says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_with_a_virtual_domain_says_it_has_no_rule_overrides() {
    let h = Harness::build_tweaked(&["eng"], false, true, |cfg, _| {
        cfg.domains
            .insert("notes".to_string(), DomainEntry::virtual_domain());
    })
    .await;
    let (client, _server) = h.connect().await;
    let out = call(client.peer(), "configure", json!({ "domain": "notes" }))
        .await
        .unwrap();
    assert_eq!(out["rules"]["available"], false, "{out}");
    assert_eq!(
        out["rules"]["note"],
        "A virtual domain has no .crystalline.yaml, so it has no rule overrides."
    );
}

/// A domain nobody registered is answered the way `read_engram` answers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_with_an_unknown_domain_is_the_domain_not_found() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let configured = call(peer, "configure", json!({ "domain": "nope" }))
        .await
        .unwrap_err();
    // The domain-level not-found a domain read gives (read_engram on an
    // unknown domain words an engram miss instead, so browse_domain is the
    // comparable read).
    let browsed = call(peer, "browse_domain", json!({ "domain": "nope" }))
        .await
        .unwrap_err();
    assert_eq!(configured, browsed);
}

/// A read-only instance refuses `configure` whole, a domain view included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_with_a_domain_is_refused_on_a_read_only_instance() {
    let h = Harness::new_read_only(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let err = call(client.peer(), "configure", json!({ "domain": "eng" }))
        .await
        .unwrap_err();
    assert!(
        err.contains("this instance is read-only") && err.contains("crystalline config show"),
        "{err}"
    );
}

/// The bare settings page points at the domain view, in one line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bare_configure_points_at_the_domain_view() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let out = call(client.peer(), "configure", json!({})).await.unwrap();
    assert_eq!(
        out["domain_settings"],
        "Call configure with domain to see and change a domain's policies, sections and rule overrides."
    );
}

/// A connect is about the instance, so a call naming a domain refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_with_a_domain_refuses_a_connect() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let result = call_result(
        client.peer(),
        "configure",
        json!({ "domain": "eng", "connect": "github" }),
    )
    .await;
    assert_eq!(result.is_error, Some(true));
    assert!(
        result_text(&result).contains("without domain"),
        "{}",
        result_text(&result)
    );
}

fn eng_manifest(h: &Harness) -> String {
    std::fs::read_to_string(h.root.join("eng/MANIFEST.md")).unwrap()
}

fn eng_yaml(h: &Harness) -> Option<String> {
    std::fs::read_to_string(h.root.join("eng/.crystalline.yaml")).ok()
}

fn policy<'a>(view: &'a Value, key: &str) -> &'a Value {
    view["policies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["key"] == key)
        .unwrap_or_else(|| panic!("no {key} row: {view}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_sets_and_unsets_a_policy_of_a_domain() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let out = call(
        peer,
        "configure",
        json!({ "domain": "eng", "set": { "sharing": "direct" } }),
    )
    .await
    .unwrap();
    assert!(
        eng_manifest(&h).contains("\nsharing: direct\n"),
        "{}",
        eng_manifest(&h)
    );
    assert_eq!(policy(&out, "sharing")["declared"], "direct", "{out}");
    assert!(out.get("draft").is_none(), "{out}");
    let out = call(
        peer,
        "configure",
        json!({ "domain": "eng", "unset": ["sharing"] }),
    )
    .await
    .unwrap();
    assert!(!eng_manifest(&h).contains("sharing:"));
    assert_eq!(policy(&out, "sharing")["effective"], "proposal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_sets_and_unsets_a_rule_override_and_the_token_budget() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let out = call(
        peer,
        "configure",
        json!({ "domain": "eng", "set": { "rules.e007": "off", "token_budget": "5000" } }),
    )
    .await
    .unwrap();
    assert_eq!(
        eng_yaml(&h).as_deref(),
        Some("verify:\n  rules:\n    E007: off\n  token_budget: 5000\n"),
        "the id is written upper case, as verify matches it"
    );
    assert_eq!(out["rules"]["overrides"][0]["rule"], "E007", "{out}");
    assert_eq!(out["rules"]["token_budget"], 5000);
    call(
        peer,
        "configure",
        json!({ "domain": "eng", "unset": ["rules.E007", "token_budget"] }),
    )
    .await
    .unwrap();
    assert_eq!(eng_yaml(&h), None, "the file goes with its last key");
}

/// A number or a boolean in `set` is read as its string form, for a domain
/// key and an instance setting alike, so `{"token_budget": 4000}` works the
/// way `{"token_budget": "4000"}` does. A list or an object is refused with a
/// sentence the model can read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_set_takes_numbers_and_booleans_as_their_string_form() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let out = call(
        peer,
        "configure",
        json!({ "domain": "eng", "set": { "token_budget": 4000 } }),
    )
    .await
    .unwrap();
    assert_eq!(out["rules"]["token_budget"], 4000, "{out}");
    assert_eq!(
        eng_yaml(&h).as_deref(),
        Some("verify:\n  token_budget: 4000\n")
    );
    call(
        peer,
        "configure",
        json!({ "set": { "github.enabled": true } }),
    )
    .await
    .unwrap();
    assert!(h.engine.github_enabled());
    let refused = match call(
        peer,
        "configure",
        json!({ "domain": "eng", "set": { "token_budget": [4000] } }),
    )
    .await
    {
        Err(e) => e,
        Ok(Value::String(text)) => text,
        Ok(v) => v.to_string(),
    };
    assert!(
        refused.contains("set values are strings: write \"4000\""),
        "{refused}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_configure_call_sets_a_policy_and_a_rule_override_together() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let out = call(
        client.peer(),
        "configure",
        json!({ "domain": "eng", "set": { "sharing": "direct", "rules.E007": "off" } }),
    )
    .await
    .unwrap();
    assert!(eng_manifest(&h).contains("\nsharing: direct\n"));
    assert!(eng_yaml(&h).unwrap().contains("E007: off"));
    assert_eq!(policy(&out, "sharing")["declared"], "direct");
}

/// Every key is checked before any is written: one bad key refuses the
/// whole call, and the refusal says what is wrong.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_with_a_domain_refuses_a_bad_key_and_writes_nothing() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let before = eng_manifest(&h);
    for (args, said) in [
        (
            json!({ "domain": "eng", "set": { "zzz": "x" } }),
            "is not a domain setting",
        ),
        (
            json!({ "domain": "eng", "set": { "sharing": "sideways" } }),
            "is not a value `sharing` takes",
        ),
        (
            json!({ "domain": "eng", "set": { "rules.X999": "off" } }),
            "is not a verify rule id",
        ),
        (
            json!({ "domain": "eng", "set": { "rules.V105": "off" } }),
            "is not a verify rule id",
        ),
        (
            json!({ "domain": "eng", "set": { "rules.E007": "loud" } }),
            "is not a severity",
        ),
        (
            json!({ "domain": "eng", "set": { "domain_name": "other" } }),
            "crystalline domain rename eng <new>",
        ),
        (
            json!({ "domain": "eng", "unset": ["domain_name"] }),
            "crystalline domain rename eng <new>",
        ),
        (
            json!({ "domain": "eng", "set": { "github.enabled": "true", "sharing": "direct" } }),
            "is an instance setting",
        ),
        (
            json!({ "domain": "eng", "set": { "sharing": "direct", "rules.X999": "off" } }),
            "is not a verify rule id",
        ),
        (
            json!({ "domain": "eng", "set": { "token_budget": "0" } }),
            "rules.Q002: off",
        ),
        (
            json!({ "domain": "eng", "set": { "token_budget": "-5" } }),
            "rules.Q002: off",
        ),
        (
            json!({ "domain": "eng", "set": { "token_budget": "abc" } }),
            "rules.Q002: off",
        ),
        (
            json!({ "domain": "eng", "set": { "token_budget": "1.5", "sharing": "direct" } }),
            "rules.Q002: off",
        ),
        (
            json!({ "domain": "eng", "set": { "auth.mcp": "false" } }),
            "This setting is changed only with the crystalline CLI.",
        ),
        (
            json!({ "domain": "eng", "unset": ["auth.mcp"] }),
            "This setting is changed only with the crystalline CLI.",
        ),
    ] {
        let result = call_result(peer, "configure", args.clone()).await;
        assert_eq!(result.is_error, Some(true), "{args}");
        assert!(
            result_text(&result).contains(said),
            "{args}: {}",
            result_text(&result)
        );
    }
    assert_eq!(eng_manifest(&h), before, "nothing was written");
    assert_eq!(eng_yaml(&h), None);
    assert!(
        !h.engine.github_enabled(),
        "the instance key was not applied"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_keeps_the_other_keys_of_crystalline_yaml_and_says_comments_went() {
    let h = Harness::new(&["eng"]).await;
    std::fs::write(
        h.root.join("eng/.crystalline.yaml"),
        "# tuned by hand\nverify:\n  rules:\n    T001: warning\n    e008: off\n  token_budgets:\n    notes/a.md: 900\n",
    )
    .unwrap();
    let (client, _server) = h.connect().await;
    let out = call(
        client.peer(),
        "configure",
        json!({ "domain": "eng", "set": { "rules.E007": "off" } }),
    )
    .await
    .unwrap();
    let yaml = eng_yaml(&h).unwrap();
    for kept in ["T001: warning", "e008: off", "notes/a.md: 900", "E007: off"] {
        assert!(yaml.contains(kept), "{kept} in {yaml}");
    }
    assert!(!yaml.contains('#'), "{yaml}");
    assert_eq!(
        out["note"], "The edit kept every key of .crystalline.yaml but not its comments.",
        "{out}"
    );
}

/// A change to what the files already say writes nothing: no comment is
/// lost, and a team domain gets no local change nobody made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_configure_change_that_changes_nothing_leaves_the_files_alone() {
    let h = Harness::new(&["eng"]).await;
    let yaml = "# tuned by hand\nverify:\n  rules:\n    T001: warning\n";
    std::fs::write(h.root.join("eng/.crystalline.yaml"), yaml).unwrap();
    let manifest = eng_manifest(&h);
    let (client, _server) = h.connect().await;
    let out = call(
        client.peer(),
        "configure",
        json!({ "domain": "eng", "set": { "rules.T001": "warning" }, "unset": ["sharing", "rules.E007"] }),
    )
    .await
    .unwrap();
    assert_eq!(eng_yaml(&h).as_deref(), Some(yaml), "the comment stays");
    assert_eq!(
        eng_manifest(&h),
        manifest,
        "an undeclared key unset is no write"
    );
    assert!(out.get("note").is_none(), "{out}");
}

/// A key named twice in one call is refused, whatever its spelling, and
/// nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_refuses_a_key_named_twice() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let before = eng_manifest(&h);
    for (args, said) in [
        (
            json!({ "domain": "eng", "set": { "rules.e007": "off", "rules.E007": "error" } }),
            "`rules.E007` is named twice in this call",
        ),
        (
            json!({ "domain": "eng", "set": { "sharing": "direct" }, "unset": ["sharing"] }),
            "`sharing` is named twice in this call",
        ),
        (
            json!({ "domain": "eng", "set": { "token_budget": "900" }, "unset": ["token_budget"] }),
            "`token_budget` is named twice in this call",
        ),
    ] {
        let result = call_result(peer, "configure", args.clone()).await;
        assert_eq!(result.is_error, Some(true), "{args}");
        assert!(
            result_text(&result).contains(said),
            "{args}: {}",
            result_text(&result)
        );
    }
    assert_eq!(eng_manifest(&h), before);
    assert_eq!(eng_yaml(&h), None);
}

/// A rule id the file spells in lower case is the same rule: set and unset
/// replace or remove it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_replaces_and_removes_a_rule_id_written_in_lower_case() {
    let h = Harness::new(&["eng"]).await;
    let lower = "verify:\n  rules:\n    T001: warning\n    e008: off\n";
    std::fs::write(h.root.join("eng/.crystalline.yaml"), lower).unwrap();
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "configure",
        json!({ "domain": "eng", "set": { "rules.E008": "error" } }),
    )
    .await
    .unwrap();
    assert_eq!(
        eng_yaml(&h).as_deref(),
        Some("verify:\n  rules:\n    T001: warning\n    E008: error\n")
    );
    std::fs::write(h.root.join("eng/.crystalline.yaml"), lower).unwrap();
    call(
        peer,
        "configure",
        json!({ "domain": "eng", "unset": ["rules.e008"] }),
    )
    .await
    .unwrap();
    assert_eq!(
        eng_yaml(&h).as_deref(),
        Some("verify:\n  rules:\n    T001: warning\n")
    );
}

/// An unset on a domain with no .crystalline.yaml creates no file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unset_with_no_crystalline_yaml_creates_no_file() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    call(
        client.peer(),
        "configure",
        json!({ "domain": "eng", "unset": ["rules.E007", "token_budget"] }),
    )
    .await
    .unwrap();
    assert_eq!(eng_yaml(&h), None);
}

/// When the .crystalline.yaml write fails after the MANIFEST write, the
/// answer says which policy keys were applied, and they stay applied. It is a
/// tool error the model reads, not a protocol error a client may hide.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_crystalline_yaml_write_says_what_was_applied() {
    let h = Harness::new(&["eng"]).await;
    // The atomic write goes through this sibling; a directory there makes it
    // fail after the file was read and the MANIFEST written.
    let blocker = h
        .root
        .join(format!("eng/.crystalline.yaml.tmp.{}", std::process::id()));
    std::fs::create_dir_all(&blocker).unwrap();
    let (client, _server) = h.connect().await;
    let result = call_result(
        client.peer(),
        "configure",
        json!({ "domain": "eng", "set": { "sharing": "direct", "rules.E007": "off" } }),
    )
    .await;
    assert_eq!(result.is_error, Some(true));
    let err = result_text(&result);
    assert!(
        err.starts_with("applied [sharing]; .crystalline.yaml was not changed:"),
        "{err}"
    );
    assert!(
        eng_manifest(&h).contains("\nsharing: direct\n"),
        "the policy stays"
    );
    assert_eq!(eng_yaml(&h), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_refuses_a_crystalline_yaml_that_does_not_parse() {
    let h = Harness::new(&["eng"]).await;
    let broken = "verify: [unclosed\n";
    std::fs::write(h.root.join("eng/.crystalline.yaml"), broken).unwrap();
    let (client, _server) = h.connect().await;
    let result = call_result(
        client.peer(),
        "configure",
        json!({ "domain": "eng", "set": { "rules.E007": "off", "sharing": "direct" } }),
    )
    .await;
    assert_eq!(result.is_error, Some(true));
    assert!(
        result_text(&result).contains("does not parse"),
        "{}",
        result_text(&result)
    );
    assert_eq!(eng_yaml(&h).as_deref(), Some(broken));
    assert!(
        !eng_manifest(&h).contains("sharing:"),
        "nothing at all was written"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rule_override_is_refused_on_a_virtual_domain() {
    let h = Harness::build_tweaked(&["eng"], false, true, |cfg, _| {
        cfg.domains
            .insert("notes".to_string(), DomainEntry::virtual_domain());
    })
    .await;
    let (client, _server) = h.connect().await;
    let result = call_result(
        client.peer(),
        "configure",
        json!({ "domain": "notes", "set": { "rules.E007": "off" } }),
    )
    .await;
    assert_eq!(result.is_error, Some(true));
    assert!(
        result_text(&result).contains("a virtual domain has no .crystalline.yaml"),
        "{}",
        result_text(&result)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_review_mode_a_policy_is_a_draft_and_a_rule_override_is_refused() {
    let h = Harness::build_tweaked(&["eng"], false, true, |cfg, _| {
        cfg.domains.get_mut("eng").unwrap().review = Some(ReviewMode::Overlay);
    })
    .await;
    let before = eng_manifest(&h);
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let out = call(
        peer,
        "configure",
        json!({ "domain": "eng", "set": { "sharing": "direct" } }),
    )
    .await
    .unwrap();
    assert_eq!(out["draft"], true, "{out}");
    assert_eq!(
        policy(&out, "sharing")["declared"],
        "direct",
        "the view is the draft"
    );
    assert_eq!(eng_manifest(&h), before, "the folder does not move");
    let refused = call_result(
        peer,
        "configure",
        json!({ "domain": "eng", "set": { "rules.E007": "off" } }),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    assert!(
        result_text(&refused).contains("reviews changes"),
        "{}",
        result_text(&refused)
    );
    assert_eq!(eng_yaml(&h), None);
}

/// A mixed call in review mode is refused whole: no draft of the policy key
/// is written either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_review_mode_a_mixed_call_writes_no_draft() {
    let h = Harness::build_tweaked(&["eng"], false, true, |cfg, _| {
        cfg.domains.get_mut("eng").unwrap().review = Some(ReviewMode::Overlay);
    })
    .await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let refused = call_result(
        peer,
        "configure",
        json!({ "domain": "eng", "set": { "sharing": "direct", "rules.E007": "off" } }),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    assert!(
        result_text(&refused).contains("reviews changes"),
        "{}",
        result_text(&refused)
    );
    let view = call(peer, "configure", json!({ "domain": "eng" }))
        .await
        .unwrap();
    assert!(
        policy(&view, "sharing")["declared"].is_null(),
        "no draft: {view}"
    );
    assert_eq!(eng_yaml(&h), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_instance_refuses_configure_with_a_domain() {
    let h = Harness::new_read_only(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let err = call(
        client.peer(),
        "configure",
        json!({ "domain": "eng", "set": { "sharing": "direct" } }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("read-only"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_hides_the_write_gated_tools() {
    let h = Harness::new_read_only(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();

    // The seven write-gated tools (five content-mutating plus add_domain and
    // remove_domain, which create and unregister domains) are absent from the
    // surface.
    for hidden in [
        "write_engram",
        "edit_engram",
        "move_engram",
        "split_engram",
        "delete_engram",
        "add_domain",
        "remove_domain",
    ] {
        assert!(
            !names.contains(&hidden.to_string()),
            "{hidden} must be hidden in read-only mode: {names:?}"
        );
    }
    // The eleven read tools remain, `skills` among them: reading a skill is a
    // read, so the gate that hides it is `skills.serve`, never read-only.
    // `read_reflection` is a read too.
    for expected in [
        "read_engram",
        "read_reflection",
        "search_engrams",
        "build_context",
        "recent_activity",
        "list_domains",
        "browse_domain",
        "validate_engrams",
        "infer_schema",
        "vocabulary",
        "skills",
    ] {
        assert!(names.contains(&expected.to_string()), "missing {expected}");
    }
    // Read-only hides the five write-shaped collaboration tools and
    // `provision` (the full gating matrix lives in tests/collab/mcp_collab.rs).
    // `evolve_engrams` is hidden on its own gate: it is a read, but every
    // finding it returns prescribes a mutation, so the queue is noise where
    // mutation is impossible.
    for hidden in [
        "configure",
        "share_changes",
        "resolve_conflict",
        "withdraw_proposal",
        "discard_changes",
        "evolve_engrams",
        "provision",
        // `reflect` for the reason `evolve_engrams` is hidden, the other two
        // because they write.
        "reflect",
        "write_reflection",
        "discuss",
    ] {
        assert!(
            !names.contains(&hidden.to_string()),
            "{hidden} must be hidden read-only: {names:?}"
        );
    }
    // `update_domain` and `origin_status` are the two collaboration tools
    // read-only exempts (a pull is a derived-truth update, status is a pure
    // read) - but the two gates compose, and GitHub is off in this harness, so
    // they are withheld here too. On a read-only instance with collaboration
    // on they are the only two of the seven that show.
    for hidden in ["update_domain", "origin_status"] {
        assert!(
            !names.contains(&hidden.to_string()),
            "{hidden} needs github.enabled to be listed: {names:?}"
        );
    }
    assert_eq!(names.len(), 11, "exactly 11 tools in read-only: {names:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_call_by_name_returns_the_read_only_error() {
    let h = Harness::new_read_only(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // Calling a hidden tool by name is dispatched to the engine guard, which
    // returns the read-only error rather than a bare "tool not found".
    let err = call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Nope", "content": "no" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("read-only"), "read-only error expected: {err}");
    // Nothing was written.
    assert!(!h.root.join("eng/nope.md").exists());
}

/// The engine guard is defense in depth: it refuses the four mutating methods
/// regardless of the MCP layer, so the embedded CLI dispatch is covered too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_engine_guard_refuses_mutations() {
    use crystalline_service::EngineError;
    use crystalline_service::params::{DeleteParams, WriteParams};

    let h = Harness::new_read_only(&["eng"]).await;

    let write: WriteParams =
        serde_json::from_value(json!({ "domain": "eng", "title": "Blocked", "content": "body" }))
            .unwrap();
    assert!(
        matches!(
            h.engine.write_engram(&write).await,
            Err(EngineError::ReadOnly)
        ),
        "write_engram must refuse on a read-only engine"
    );

    let delete: DeleteParams =
        serde_json::from_value(json!({ "identifier": "anything", "domain": "eng" })).unwrap();
    assert!(
        matches!(
            h.engine.delete_engram(&delete).await,
            Err(EngineError::ReadOnly)
        ),
        "delete_engram must refuse on a read-only engine"
    );
}

/// The resource links a tool result carries, in order.
fn resource_links(result: &rmcp::model::CallToolResult) -> Vec<Value> {
    serde_json::to_value(result).unwrap()["content"]
        .as_array()
        .expect("a tool result carries content blocks")
        .iter()
        .filter(|block| block["type"] == json!("resource_link"))
        .cloned()
        .collect()
}

/// **A write hands back a handle to what it touched.**
///
/// The permalink is in the payload either way, so this is not about the
/// address being knowable - it is about the address being *addressable*: a
/// resource link is a thing an era-aware client follows, and reconstructing
/// `crystalline://domain/permalink` out of two JSON fields is a thing every
/// client has to be taught separately.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_and_an_edit_link_the_engram_they_touched() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let written = call_result(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Alpha", "content": "Alpha knowledge" }),
    )
    .await;
    let links = resource_links(&written);
    assert_eq!(
        links.len(),
        1,
        "one link, for the one engram written: {links:?}"
    );
    assert_eq!(links[0]["uri"], json!("crystalline://eng/alpha"));
    assert_eq!(
        links[0]["name"],
        json!("Alpha"),
        "named by the title a person would recognize"
    );
    assert_eq!(links[0]["mimeType"], json!("text/markdown"));
    assert!(
        links[0].get("_meta").is_none(),
        "no serve intent in this binary, so no page and no meta: {:?}",
        links[0]
    );
    // The payload still leads, so every client that reads the first block
    // reads exactly what it always did.
    assert_eq!(
        serde_json::to_value(&written).unwrap()["content"][0]["type"],
        json!("text")
    );

    let edited = call_result(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "alpha",
            "operation": "append",
            "content": "\nMore alpha.\n",
        }),
    )
    .await;
    let links = resource_links(&edited);
    assert_eq!(links.len(), 1, "the edited engram, once: {links:?}");
    assert_eq!(links[0]["uri"], json!("crystalline://eng/alpha"));
}

/// **A move links where the engram landed, not where it came from.** The
/// destination is the whole point of the call, and a handle pointing at the
/// old address would be worse than no handle at all.
///
/// Which is not the same thing as the permalink it went in with: a permalink
/// that was derived from the path follows the file, so an `alpha.md` re-filed
/// as `notes/alpha.md` answers to `notes/alpha` afterwards. That is why the
/// receipt's `to` block names the permalink the destination resolves by
/// instead of repeating `from`'s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_links_the_destination_it_resolves_to() {
    let h = Harness::new(&["eng", "vault"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    for (title, content) in [("Alpha", "Alpha knowledge"), ("Beta", "Beta knowledge")] {
        call(
            peer,
            "write_engram",
            json!({ "domain": "eng", "title": title, "content": content }),
        )
        .await
        .unwrap();
    }

    // A same-domain re-file into a folder.
    let moved = call_result(
        peer,
        "move_engram",
        json!({ "domain": "eng", "identifier": "alpha", "destination": "notes/alpha.md" }),
    )
    .await;
    let links = resource_links(&moved);
    assert_eq!(links.len(), 1, "the moved engram, once: {links:?}");
    let uri = links[0]["uri"].as_str().unwrap().to_string();
    assert_eq!(
        uri, "crystalline://eng/notes/alpha",
        "a path-derived permalink follows its file, so the handle follows it too"
    );

    // The handle has to resolve, which is the only thing that makes it worth
    // carrying: read it back by the address the link names.
    let read = call(peer, "read_engram", json!({ "identifier": uri }))
        .await
        .unwrap_or_else(|e| panic!("the link a move hands back must resolve: {uri}: {e}"));
    assert_eq!(read["path"], json!("notes/alpha.md"));

    // A cross-domain move names the domain it landed in.
    let moved = call_result(
        peer,
        "move_engram",
        json!({
            "domain": "eng",
            "identifier": "beta",
            "destination": "beta.md",
            "destination_domain": "vault",
        }),
    )
    .await;
    let links = resource_links(&moved);
    assert_eq!(links.len(), 1, "the moved engram, once: {links:?}");
    let uri = links[0]["uri"].as_str().unwrap().to_string();
    assert_eq!(uri, "crystalline://vault/beta");
    let read = call(peer, "read_engram", json!({ "identifier": uri }))
        .await
        .unwrap_or_else(|e| panic!("the link a move hands back must resolve: {uri}: {e}"));
    assert_eq!(read["domain"], json!("vault"));
}

/// Seed three findable engrams in `eng`, in a fixed order.
async fn seed_findable(peer: &Peer<RoleClient>) {
    for title in ["Alpha", "Beta", "Gamma"] {
        call(
            peer,
            "write_engram",
            json!({
                "domain": "eng",
                "title": title,
                "content": format!("{title} knowledge, plainly stated."),
            }),
        )
        .await
        .unwrap();
    }
}

/// **Every hit comes back as something a client can follow.**
///
/// The rows already name the domain and the permalink, so this is the same
/// trade the write receipts make: an address a client reconstructs by hand is
/// an address every client has to be taught, and a `resource_link` is one the
/// era already knows how to fetch. One link per hit on the returned page, in
/// hit order, so a client can pair the nth link with the nth row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_links_every_hit_on_the_page_it_returns() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    seed_findable(peer).await;

    let found = call_result(
        peer,
        "search_engrams",
        json!({ "query": "knowledge", "search_type": "text" }),
    )
    .await;
    // The payload still leads: the text block is what every client already
    // reads, and the links ride behind it.
    let body: Value = serde_json::from_str(&result_text(&found)).unwrap();
    let hits = body["hits"].as_array().expect("a page of hits").clone();
    assert_eq!(hits.len(), 3, "three seeded engrams match: {body}");

    let links = resource_links(&found);
    assert_eq!(links.len(), hits.len(), "one link per hit: {links:?}");
    for (link, hit) in links.iter().zip(&hits) {
        assert_eq!(
            link["uri"],
            json!(format!(
                "crystalline://{}/{}",
                hit["domain"].as_str().unwrap(),
                hit["permalink"].as_str().unwrap()
            )),
            "the nth link addresses the nth hit"
        );
        assert_eq!(link["name"], hit["title"], "named by the hit's own title");
        assert_eq!(link["mimeType"], json!("text/markdown"));
    }

    // The handles have to resolve, which is the only thing that makes them
    // worth carrying.
    let uri = links[0]["uri"].as_str().unwrap().to_string();
    call(peer, "read_engram", json!({ "identifier": uri }))
        .await
        .unwrap_or_else(|e| panic!("a search link must resolve: {uri}: {e}"));

    // A page carries the page's links, not the corpus's.
    let one = call_result(
        peer,
        "search_engrams",
        json!({ "query": "knowledge", "search_type": "text", "limit": 1 }),
    )
    .await;
    let body: Value = serde_json::from_str(&result_text(&one)).unwrap();
    assert_eq!(body["total"], json!(3), "the corpus still matches three");
    assert_eq!(
        resource_links(&one).len(),
        1,
        "the returned page is one hit, so it is one link"
    );

    // Nothing found is nothing to link.
    let none = call_result(
        peer,
        "search_engrams",
        json!({ "query": "zzzznotathing", "search_type": "text" }),
    )
    .await;
    assert!(
        resource_links(&none).is_empty(),
        "an empty page carries no links"
    );
}

/// The links are content blocks beside the text, never inside it, so the
/// response format cannot reach them: a TOON table gets the same handles a
/// JSON body does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_toon_search_carries_the_same_links_as_a_json_one() {
    let h = Harness::new_toon(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    seed_findable(peer).await;

    let found = call_result(
        peer,
        "search_engrams",
        json!({ "query": "knowledge", "search_type": "text" }),
    )
    .await;
    let text = result_text(&found);
    assert!(
        serde_json::from_str::<Value>(&text).is_err(),
        "this harness renders TOON, not JSON: {text}"
    );
    let links = resource_links(&found);
    let uris: Vec<&str> = links.iter().map(|l| l["uri"].as_str().unwrap()).collect();
    assert_eq!(
        uris.len(),
        3,
        "one link per hit in TOON mode too: {links:?}"
    );
    for uri in uris {
        assert!(
            uri.starts_with("crystalline://eng/"),
            "a link addresses the engram it found: {uri}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_read_overwrite_and_domain_errors() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // Happy path write.
    let out = call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Alpha", "content": "- [decision] we chose alpha #core" }),
    )
    .await
    .unwrap();
    assert_eq!(out["permalink"], json!("alpha"));
    assert_eq!(out["action"], json!("created"));
    assert!(h.root.join("eng/alpha.md").exists());

    // Read it back.
    let read = call(
        peer,
        "read_engram",
        json!({ "identifier": "alpha", "domain": "eng" }),
    )
    .await
    .unwrap();
    assert!(read["markdown"].as_str().unwrap().contains("chose alpha"));
    assert_eq!(read["title"], json!("Alpha"));

    // Overwrite conflict without the flag.
    let err = call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Alpha", "content": "dup" }),
    )
    .await
    .unwrap_err();
    assert!(err.to_lowercase().contains("already exists"), "{err}");

    // Overwrite with the flag succeeds.
    let ok = call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Alpha", "content": "replaced", "overwrite": true }),
    )
    .await
    .unwrap();
    assert_eq!(ok["action"], json!("written"));

    // Missing/unknown domain on a write is a tool error listing the registered set.
    let err = call(
        peer,
        "write_engram",
        json!({ "domain": "nope", "title": "X", "content": "y" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("not registered"), "{err}");
    assert!(err.contains("eng"), "{err}");
}

/// The MCP tool honours `.crystalline.yaml` overrides like `crystalline
/// verify`: T002 off, T001 ranked a warning.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_engrams_honours_the_domains_rule_overrides() {
    let h = Harness::new(&["eng"]).await;
    std::fs::write(h.root.join("eng/gamma.md"), OFF_RECORD).unwrap();
    std::fs::write(h.root.join("eng/.crystalline.yaml"), OVERRIDES).unwrap();
    h.engine.sync(None).await.unwrap();
    let (client, _server) = h.connect().await;

    let out = call(
        client.peer(),
        "validate_engrams",
        json!({ "domain": "eng" }),
    )
    .await
    .unwrap();
    let issues = out["issues"].as_array().unwrap();
    assert!(
        issues
            .iter()
            .any(|i| i["kind"] == "T001" && i["severity"] == "warning"),
        "{out}"
    );
    assert!(
        issues
            .iter()
            .all(|i| i["kind"] != "T001" || i["severity"] == "warning"),
        "{out}"
    );
    assert!(issues.iter().all(|i| i["kind"] != "T002"), "{out}");
}

/// Issue 91 end to end: an agent rewrites a MANIFEST's routing section with
/// content that opens with the section's own heading. Before the guard, the
/// heading came out twice, the reader kept the empty first one, and
/// `list_domains` routed on nothing while the edit reported success. Now the
/// repeat is dropped, the receipt says so, and routing reads the new bullets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routing_rewrite_that_repeats_its_heading_still_routes() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let receipt = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "manifest",
            "domain": "eng",
            "operation": "replace_section",
            "section": "## When to Use",
            "content": "## When to Use\n\n- Route here for eng runbooks and on-call notes",
        }),
    )
    .await
    .unwrap();
    assert_eq!(receipt["heading_stripped"], "## When to Use", "{receipt}");
    assert!(
        receipt["guidance"]
            .as_str()
            .is_some_and(|g| g.contains("Send only the body next time")),
        "{receipt}"
    );
    assert!(receipt.get("manifest_findings").is_none(), "{receipt}");

    let domains = call(peer, "list_domains", json!({ "include_routing": true }))
        .await
        .unwrap();
    let bullets = domains["domains"][0]["when_to_use"].as_array().unwrap();
    assert_eq!(
        bullets,
        &vec![json!("Route here for eng runbooks and on-call notes")],
        "{domains}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_operations_and_subsection_regression() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Guide",
            "content": "## API\n\nintro text\n\n### Auth\n\nauth details\n\n## Other\n\ntail",
        }),
    )
    .await
    .unwrap();

    // replace_section on "## API" must keep the ### Auth subsection (regression).
    call(
        peer,
        "edit_engram",
        json!({
            "identifier": "guide",
            "domain": "eng",
            "operation": "replace_section",
            "section": "## API",
            "content": "new api intro",
        }),
    )
    .await
    .unwrap();
    let read = call(
        peer,
        "read_engram",
        json!({ "identifier": "guide", "domain": "eng" }),
    )
    .await
    .unwrap();
    let body = read["markdown"].as_str().unwrap();
    assert!(body.contains("new api intro"), "section replaced: {body}");
    assert!(body.contains("### Auth"), "subsection kept: {body}");
    assert!(
        body.contains("auth details"),
        "subsection body kept: {body}"
    );

    // Section not found is a tool error.
    let err = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "guide", "domain": "eng", "operation": "replace_section",
            "section": "## Missing", "content": "x",
        }),
    )
    .await
    .unwrap_err();
    assert!(err.to_lowercase().contains("no section"), "{err}");

    // find_replace with a wrong expected count errors instead of editing.
    let err = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "guide", "domain": "eng", "operation": "find_replace",
            "content": "X", "find_text": "api", "expected_replacements": 5,
        }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("expected 5"), "{err}");

    // append works.
    call(
        peer,
        "edit_engram",
        json!({ "identifier": "guide", "domain": "eng", "operation": "append", "content": "appended line" }),
    )
    .await
    .unwrap();
    let read = call(
        peer,
        "read_engram",
        json!({ "identifier": "guide", "domain": "eng" }),
    )
    .await
    .unwrap();
    assert!(read["markdown"].as_str().unwrap().contains("appended line"));
}

/// Whether the vocabulary response reports a near-duplicate cluster that contains
/// every one of `tags`.
fn cluster_contains(vocab: &Value, tags: &[&str]) -> bool {
    vocab
        .get("clusters")
        .and_then(Value::as_array)
        .map(|clusters| {
            clusters.iter().any(|c| {
                let members: Vec<&str> = c
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                tags.iter().all(|t| members.contains(t))
            })
        })
        .unwrap_or(false)
}

/// Editing a MANIFEST to declare a tag alias must take effect immediately through
/// the single-engram index path (no full sync): a subsequent tag search folds the
/// old spelling onto the canonical class, the vocabulary lists the alias and the
/// cluster the alias explains stops being reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_alias_edit_folds_search_and_suppresses_the_cluster() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // Two engrams whose tags are a near-duplicate pair (a plural).
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Alpha", "content": "alpha body", "tags": ["colours"] }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Beta", "content": "beta body", "tags": ["colour"] }),
    )
    .await
    .unwrap();

    // Before any alias: colours and colour surface as a cluster, no aliases are
    // listed and a tag filter on `colours` finds only the colours-tagged engram.
    let vocab = call(peer, "vocabulary", json!({ "domain": "eng" }))
        .await
        .unwrap();
    assert!(
        cluster_contains(&vocab, &["colour", "colours"]),
        "colours and colour cluster before the alias: {vocab}"
    );
    assert!(vocab.get("aliases").is_none(), "no aliases yet: {vocab}");
    let before = call(
        peer,
        "search_engrams",
        json!({ "domains": ["eng"], "tags": ["colours"] }),
    )
    .await
    .unwrap();
    assert_eq!(
        before["total"], 1,
        "only the colours-tagged engram before the alias"
    );

    // Declare the alias by editing the MANIFEST: the index_markdown hook refreshes
    // the derived alias table in the same write, with no full sync.
    call(
        peer,
        "edit_engram",
        json!({
            "identifier": "manifest", "domain": "eng", "operation": "append",
            "content": "## Tag Aliases\n\n- colours -> colour",
        }),
    )
    .await
    .unwrap();

    // Now a tag filter on the old spelling folds through the alias and finds both.
    let after = call(
        peer,
        "search_engrams",
        json!({ "domains": ["eng"], "tags": ["colours"] }),
    )
    .await
    .unwrap();
    assert_eq!(
        after["total"], 2,
        "the old tag now folds onto the canonical class"
    );

    // The vocabulary lists the alias and no longer reports the explained cluster.
    let vocab2 = call(peer, "vocabulary", json!({ "domain": "eng" }))
        .await
        .unwrap();
    let aliases = vocab2["aliases"].as_array().expect("aliases present");
    assert_eq!(aliases.len(), 1);
    assert_eq!(aliases[0]["alias"], "colours");
    assert_eq!(aliases[0]["canonical"], "colour");
    assert!(
        !cluster_contains(&vocab2, &["colour", "colours"]),
        "the alias-explained cluster is suppressed: {vocab2}"
    );
}

/// The identifier grammar is strict: an identifier without the
/// crystalline:// scheme is domain-relative, always, so a domain-prefixed
/// composite never resolves - and when a domain is passed alongside, the
/// error teaches the bare form back so an agent recovers in one step.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_domain_prefixed_identifier_never_resolves_and_the_error_teaches_the_fix() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Guide", "content": "the guide body text" }),
    )
    .await
    .unwrap();

    // edit_engram with the composite identifier plus domain: the exact
    // failing call agents keep producing; the hint names the bare form.
    let err = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "eng/guide", "domain": "eng",
            "operation": "append", "content": "x",
        }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("retry with 'guide'"), "{err}");

    // read_engram with both earns the same hint.
    let err = call(
        peer,
        "read_engram",
        json!({ "identifier": "eng/guide", "domain": "eng" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("retry with 'guide'"), "{err}");

    // A plain miss keeps the plain message, no hint.
    let err = call(
        peer,
        "read_engram",
        json!({ "identifier": "nope", "domain": "eng" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("no engram"), "{err}");
    assert!(!err.contains("retry with"), "{err}");

    // Without a domain the composite still never resolves: scheme-less is
    // domain-relative, never a domain prefix.
    let err = call(peer, "read_engram", json!({ "identifier": "eng/guide" }))
        .await
        .unwrap_err();
    assert!(err.contains("no engram matches"), "{err}");

    // The one absolute, cross-domain form is the crystalline:// URL.
    let read = call(
        peer,
        "read_engram",
        json!({ "identifier": "crystalline://eng/guide" }),
    )
    .await
    .unwrap();
    assert_eq!(read["title"], json!("Guide"));
}

/// A domain-scoped identifier resolves by permalink and title only. A
/// reference copied from the file tree - the folder plus the file name, with
/// or without `.md`, in any case - is no identifier: it misses on reads, write
/// verbs and validate_engrams alike, and the miss names the permalink its
/// slug is, so the next call succeeds (#111).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_path_never_resolves_and_the_miss_names_the_permalink() {
    let h = Harness::new(&["eng"]).await;
    std::fs::create_dir_all(h.root.join("eng/guides")).unwrap();
    let file = h.root.join("eng/guides/Agent Workflow Guide.md");
    std::fs::write(
        &file,
        "---\ntype: guide\ntitle: Workflow\npermalink: guides/agent-workflow-guide\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-09-01\n---\n\n# Workflow\n\n- [convention] agents read before they write #eng\n- [fact] the guide lives under guides #eng\n",
    )
    .unwrap();
    h.engine.sync(None).await.unwrap();
    let before = std::fs::read_to_string(&file).unwrap();
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    for identifier in [
        "guides/Agent Workflow Guide",
        "guides/Agent Workflow Guide.md",
        "guides/agent workflow guide",
    ] {
        let err = call(
            peer,
            "read_engram",
            json!({ "identifier": identifier, "domain": "eng" }),
        )
        .await
        .expect_err(identifier);
        assert!(
            err.contains(&format!(
                "no engram '{identifier}' in domain 'eng'. Did you mean `guides/agent-workflow-guide`?"
            )),
            "{identifier}: {err}"
        );
    }

    // A write verb misses the same way and leaves the file alone.
    let err = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "guides/Agent Workflow Guide", "domain": "eng",
            "operation": "append", "content": "- [fact] edited by path #eng",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("Did you mean `guides/agent-workflow-guide`?"),
        "{err}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);

    // So does validate_engrams' identifier.
    let err = call(
        peer,
        "validate_engrams",
        json!({ "domain": "eng", "identifier": "guides/Agent Workflow Guide.md" }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("Did you mean `guides/agent-workflow-guide`?"),
        "{err}"
    );

    // The permalink the hint names resolves, and so does the title.
    for identifier in ["guides/agent-workflow-guide", "workflow"] {
        let read = call(
            peer,
            "read_engram",
            json!({ "identifier": identifier, "domain": "eng" }),
        )
        .await
        .unwrap_or_else(|e| panic!("{identifier}: {e}"));
        assert_eq!(
            read["permalink"],
            json!("guides/agent-workflow-guide"),
            "{identifier}"
        );
    }

    // The MANIFEST's filename is no identifier either, and the miss names
    // its permalink, as the routing skill says.
    let err = call(
        peer,
        "read_engram",
        json!({ "identifier": "MANIFEST.md", "domain": "eng" }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("no engram 'MANIFEST.md' in domain 'eng'. Did you mean `manifest`?"),
        "{err}"
    );

    // A plain miss that slugifies to itself carries no hint.
    let err = call(
        peer,
        "read_engram",
        json!({ "identifier": "nope", "domain": "eng" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("no engram 'nope' in domain 'eng'"), "{err}");
    assert!(!err.contains("Did you mean"), "{err}");
}

/// The hint only names a permalink the identifier's slug is. An engram with
/// a custom permalink is not found through its file path at all: the miss
/// stays plain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_custom_permalink_is_not_hinted_from_its_file_path() {
    let h = Harness::new(&["eng"]).await;
    std::fs::create_dir_all(h.root.join("eng/guides")).unwrap();
    std::fs::write(
        h.root.join("eng/guides/Agent Workflow Guide.md"),
        "---\ntype: guide\ntitle: Workflow\npermalink: agent-guide\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-09-01\n---\n\n# Workflow\n\n- [convention] agents read before they write #eng\n- [fact] this one carries a custom permalink #eng\n",
    )
    .unwrap();
    h.engine.sync(None).await.unwrap();
    let (client, _server) = h.connect().await;
    let err = call(
        client.peer(),
        "read_engram",
        json!({ "identifier": "guides/Agent Workflow Guide", "domain": "eng" }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("no engram 'guides/Agent Workflow Guide' in domain 'eng'"),
        "{err}"
    );
    assert!(!err.contains("Did you mean"), "{err}");
}

/// After an in-place rename the old permalink is only the file's path, and a
/// path is no identifier: a stale `alpha` misses on read, delete and move,
/// with or without `.md`, and nothing is deleted or moved (#111).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_permalink_misses_after_an_in_place_rename() {
    let h = Harness::new(&["eng"]).await;
    let file = h.root.join("eng/alpha.md");
    let text = |permalink: &str| {
        format!(
            "---\ntype: engram\ntitle: Renamed Page\npermalink: {permalink}\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-09-01\n---\n\n# Renamed Page\n\n- [fact] the file stays where it was #eng\n- [fact] only the permalink moves #eng\n"
        )
    };
    std::fs::write(&file, text("alpha")).unwrap();
    h.engine.sync(None).await.unwrap();
    std::fs::write(&file, text("beta")).unwrap();
    h.engine.sync(None).await.unwrap();
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    for identifier in ["alpha", "alpha.md"] {
        let miss = format!("no engram '{identifier}' in domain 'eng'");
        let err = call(
            peer,
            "read_engram",
            json!({ "identifier": identifier, "domain": "eng" }),
        )
        .await
        .unwrap_err();
        assert!(err.contains(&miss), "read {identifier}: {err}");
        let err = call(
            peer,
            "delete_engram",
            json!({ "identifier": identifier, "domain": "eng" }),
        )
        .await
        .unwrap_err();
        assert!(err.contains(&miss), "delete {identifier}: {err}");
        let err = call(
            peer,
            "move_engram",
            json!({ "identifier": identifier, "domain": "eng", "destination": "moved/alpha" }),
        )
        .await
        .unwrap_err();
        assert!(err.contains(&miss), "move {identifier}: {err}");
    }
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        text("beta"),
        "nothing was deleted or moved"
    );
    let read = call(
        peer,
        "read_engram",
        json!({ "identifier": "beta", "domain": "eng" }),
    )
    .await
    .unwrap();
    assert_eq!(read["path"], json!("alpha.md"));
}

/// The read_engram copy says a miss names the permalink it probably meant,
/// and no longer offers the file path as an identifier.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_the_miss_hint() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let read = tools
        .tools
        .iter()
        .find(|t| t.name == "read_engram")
        .expect("read_engram tool present");
    let description = read.description.as_deref().unwrap_or("");
    assert!(
        description.contains("a miss names the permalink it probably meant"),
        "read_engram teaches the miss hint: {description}"
    );
    assert!(
        !description.contains("file path inside the domain"),
        "read_engram no longer offers the file path: {description}"
    );
}

/// The file verbs are findable: each description carries the keywords an
/// agent searches for, and none still claims only a person adds files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_the_file_verbs() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let text = |name: &str| -> String {
        tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} present"))
            .description
            .as_deref()
            .unwrap_or("")
            .to_string()
    };
    let write = text("write_engram");
    for needle in ["upload", "attachment", "base64", "overwrite", "assets/"] {
        assert!(write.contains(needle), "write_engram lacks {needle}");
    }
    let read = text("read_engram");
    for needle in ["download", "assets/", "base64"] {
        assert!(read.contains(needle), "read_engram lacks {needle}");
    }
    let write_reflection = text("write_reflection");
    for needle in ["write_asset", "upload", "overwrite", "curate"] {
        assert!(
            write_reflection.contains(needle),
            "write_reflection lacks {needle}"
        );
    }
    assert!(
        !write_reflection.contains("which a person does"),
        "write_reflection still says only a person copies files"
    );
    let read_reflection = text("read_reflection");
    for needle in ["download", "assets/"] {
        assert!(
            read_reflection.contains(needle),
            "read_reflection lacks {needle}"
        );
    }
    let evolve = text("evolve_engrams");
    assert!(
        !evolve.contains("a file a human added"),
        "evolve_engrams still says only a human adds files"
    );
    assert!(
        evolve.contains("attachment"),
        "evolve keeps the orphan finding"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_filter_only_and_text_fallback() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Widget", "content": "a widget guide", "tags": ["hardware"] }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Gadget", "content": "a gadget guide", "tags": ["software"] }),
    )
    .await
    .unwrap();

    // hybrid requested but no embeddings -> falls back to text mode.
    let out = call(peer, "search_engrams", json!({ "query": "widget" }))
        .await
        .unwrap();
    assert_eq!(out["mode"], json!("text"), "hybrid falls back to text");
    assert!(out["total"].as_u64().unwrap() >= 1);
    let hits = out["hits"].as_array().unwrap();
    assert!(hits.iter().any(|h| h["permalink"] == json!("widget")));
    assert!(
        hits.iter().all(|h| h.get("domain").is_some()),
        "hits labelled with domain"
    );

    // Filter-only search (no query text), by tag.
    let out = call(peer, "search_engrams", json!({ "tags": ["software"] }))
        .await
        .unwrap();
    let hits = out["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["permalink"], json!("gadget"));
    // Every hit teaches the querying agent the engram's vocabulary.
    assert_eq!(hits[0]["tags"], json!(["software"]));
}

/// `metadata_filters` with `$contains` finds exactly the engrams whose
/// `sources` list cites an anchor, the call an ingesting agent makes when a
/// block of a note changed or went away, and `$contains_any` finds those
/// citing any of several.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_engrams_contains_finds_the_engrams_that_cite_an_anchor() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    for (title, sources) in [
        (
            "Page one",
            json!(["notedown://jordi/n1/p1#b1", "notedown://jordi/n1/p1#b2"]),
        ),
        ("Page two", json!(["notedown://jordi/n1/p1#b1"])),
        ("Page three", json!(["notedown://jordi/n2/p1#b1"])),
    ] {
        call(
            peer,
            "write_engram",
            json!({
                "domain": "eng",
                "title": title,
                "content": format!("{title} text"),
                "metadata": { "sources": sources },
            }),
        )
        .await
        .unwrap();
    }
    let titles = |out: &Value| -> Vec<String> {
        let mut t: Vec<String> = out["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["title"].as_str().unwrap().to_string())
            .collect();
        t.sort();
        t
    };

    let out = call(
        peer,
        "search_engrams",
        json!({ "metadata_filters": { "sources": { "$contains": "notedown://jordi/n1/p1#b1" } } }),
    )
    .await
    .unwrap();
    assert_eq!(out["total"], json!(2));
    assert_eq!(titles(&out), vec!["Page one", "Page two"]);

    let out = call(
        peer,
        "search_engrams",
        json!({ "metadata_filters": { "sources": { "$contains_any": [
            "notedown://jordi/n1/p1#b2",
            "notedown://jordi/n2/p1#b1",
        ] } } }),
    )
    .await
    .unwrap();
    assert_eq!(titles(&out), vec!["Page one", "Page three"]);

    let refused = match call(
        peer,
        "search_engrams",
        json!({ "metadata_filters": { "sources": { "$contains": ["a", "b"] } } }),
    )
    .await
    {
        Err(e) => e,
        Ok(v) => v.to_string(),
    };
    assert!(
        refused.contains("$contains on 'sources' takes one value; use $contains_any for several"),
        "{refused}"
    );
}

/// The two list operators reach an agent only through the tool copy: the
/// description and the `metadata_filters` parameter each name both, with an
/// example, and the salience sentence stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_engrams_teaches_contains_and_contains_any() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let search = tools
        .tools
        .iter()
        .find(|t| t.name == "search_engrams")
        .expect("search_engrams tool present");
    let description = search.description.as_deref().unwrap_or("");
    for needle in [
        "{\"sources\": {\"$contains\": \"https://example.com/a\"}}",
        "{\"sources\": {\"$contains_any\": [\"https://example.com/a\", \"https://example.com/b\"]}}",
        "salience",
        "A custom key longer than 256 bytes, or a value whose JSON is longer than 1024 bytes, is not indexed, so $contains never matches it.",
    ] {
        assert!(description.contains(needle), "{needle} in {description}");
    }
    let schema = serde_json::to_value(&search.input_schema).unwrap();
    let param = schema["properties"]["metadata_filters"]["description"]
        .as_str()
        .unwrap_or_default();
    for needle in [
        "{ sources: { $contains: \"https://example.com/a\" } }",
        "{ sources: { $contains_any: [\"https://example.com/a\", \"https://example.com/b\"] } }",
    ] {
        assert!(param.contains(needle), "{needle} in {param}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn move_same_domain_and_cross_domain_link_rewrite() {
    let h = Harness::new(&["eng", "ops"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // A target and a linker in the same domain.
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Target", "content": "the target" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Linker", "content": "see [[Target]] for details" }),
    )
    .await
    .unwrap();

    // Same-domain move (rename).
    let out = call(
        peer,
        "move_engram",
        json!({ "identifier": "target", "domain": "eng", "destination": "archive/target.md" }),
    )
    .await
    .unwrap();
    assert_eq!(out["cross_domain"], json!(false));
    assert!(h.root.join("eng/archive/target.md").exists());

    // Cross-domain move rewrites the inbound bare link to the prefixed form. The
    // same-domain move re-slugged the path-derived permalink to `archive/target`.
    let out = call(
        peer,
        "move_engram",
        json!({
            "identifier": "archive/target",
            "domain": "eng",
            "destination": "target.md",
            "destination_domain": "ops",
        }),
    )
    .await
    .unwrap();
    assert_eq!(out["cross_domain"], json!(true));
    assert_eq!(out["links_rewritten"], json!(1));
    let linker = std::fs::read_to_string(h.root.join("eng/linker.md")).unwrap();
    assert!(
        linker.contains("[[ops:Target]]"),
        "link rewritten: {linker}"
    );
    assert!(h.root.join("ops/target.md").exists());
}

/// **The write gate reads the destination domain exactly as the verb does.**
///
/// The gate used to trim `destination_domain` before checking it while the
/// engine read the field as sent. Trimming could only make the gate check a
/// name at least as restrictive as the one written to, so it was not a hole -
/// but the argument that says so has to be re-derived by whoever reads the two
/// lines next, and the day both sides trim, a padded destination silently moves
/// an engram into the trimmed domain. So the property is pinned instead: a
/// padded name is not a registered domain, the move is refused, and nothing
/// lands anywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_padded_destination_domain_names_no_domain_at_all() {
    let h = Harness::new(&["eng", "ops"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Target", "content": "the target" }),
    )
    .await
    .unwrap();

    let refused = call(
        peer,
        "move_engram",
        json!({
            "identifier": "target",
            "domain": "eng",
            "destination": "target.md",
            "destination_domain": " ops",
        }),
    )
    .await
    .expect_err("' ops' is not a registered domain");
    assert!(
        refused.to_string().contains("' ops' not registered"),
        "and the refusal names the string as sent: {refused}"
    );
    assert!(
        h.root.join("eng/target.md").exists(),
        "the engram stayed where it was"
    );
    assert!(
        !h.root.join("ops/target.md").exists(),
        "and nothing was written into the domain the padded name resembles"
    );
}

/// **A cross-domain move rewrites bare links and nothing else.**
///
/// A reference written with a prefix in its brackets - `[[open:Thing]]`, or a
/// colon title like `[[Log: Weekly Garden Notes]]`, which parses the same way
/// and resolves by title - carries a `to_target` that is only the text after
/// the colon. The needle the rewrite builds from it is therefore not what the
/// file holds, and when the same file also holds a genuinely bare link with
/// exactly that text, the replace is global: the wrong link gets prefixed and
/// the receipt counts it as a repair.
///
/// So the rewrite skips a reference that named a domain. The colon-titled link
/// dangles after the move, which is what a link the mover cannot rewrite
/// honestly does, and the bare link pointing somewhere else is left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cross_domain_move_never_rewrites_a_link_it_did_not_match() {
    let h = Harness::new(&["eng", "ops"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // The engram that moves, whose title's first word ends in a colon.
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Log: Weekly Garden Notes", "content": "what the garden did" }),
    )
    .await
    .unwrap();
    // One file linking twice: to the colon title, and to a bare `[[Weekly
    // Garden Notes]]` - an engram nobody has written yet, which is an ordinary
    // state and the sweep's business, not the mover's. No engram may carry that
    // exact title here: one would take the colon-titled link's resolution for
    // itself, which is a different case from the one this test is about.
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Linker",
            "content": "see [[Log: Weekly Garden Notes]] and also [[Weekly Garden Notes]]",
        }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "move_engram",
        json!({
            "identifier": "log-weekly-garden-notes",
            "domain": "eng",
            "destination": "log-weekly-garden-notes.md",
            "destination_domain": "ops",
        }),
    )
    .await
    .unwrap();
    assert_eq!(out["cross_domain"], json!(true));
    assert_eq!(
        out["links_rewritten"],
        json!(0),
        "no bare link pointed at the moved engram, so nothing was repaired: {out}"
    );

    let linker = std::fs::read_to_string(h.root.join("eng/linker.md")).unwrap();
    assert!(
        linker.contains("[[Weekly Garden Notes]]"),
        "the bare link to somebody else is untouched: {linker}"
    );
    assert!(
        !linker.contains("[[ops:Weekly Garden Notes]]"),
        "and was never rewritten in the moved engram's name: {linker}"
    );
    assert!(
        linker.contains("[[Log: Weekly Garden Notes]]"),
        "the colon-titled link is left as written: {linker}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_glob_and_relations() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Root", "content": "- relates_to [[Child]]", "folder": "notes" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Child", "content": "child body", "folder": "notes" }),
    )
    .await
    .unwrap();

    // Glob anchor over the notes prefix picks up both as seeds.
    let out = call(
        peer,
        "build_context",
        json!({ "anchor": "crystalline://eng/notes/*", "depth": 2 }),
    )
    .await
    .unwrap();
    let nodes = out["nodes"].as_array().unwrap();
    let perms: Vec<&str> = nodes
        .iter()
        .map(|n| n["permalink"].as_str().unwrap())
        .collect();
    assert!(perms.contains(&"notes/root"), "{perms:?}");
    assert!(perms.contains(&"notes/child"), "{perms:?}");
    // The relation edge is present.
    assert!(
        !out["edges"].as_array().unwrap().is_empty(),
        "relation edge present"
    );

    // Bad anchor is a tool error.
    let err = call(peer, "build_context", json!({ "anchor": "not-a-url" }))
        .await
        .unwrap_err();
    assert!(err.contains("crystalline://"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_follows_prose_wikilinks() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // A pair joined ONLY by a prose wikilink: no `- rel_type [[...]]` bullet
    // anywhere, so the sole edge between them is a resolved link.
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Target", "content": "the target body" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Linker", "content": "see [[Target]] for the details" }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "build_context",
        json!({ "anchor": "crystalline://eng/linker", "depth": 1 }),
    )
    .await
    .unwrap();
    let perms: Vec<&str> = out["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["permalink"].as_str().unwrap())
        .collect();
    assert!(
        perms.contains(&"target"),
        "prose link reaches Target: {perms:?}"
    );
    let edges = out["edges"].as_array().unwrap();
    assert!(
        edges
            .iter()
            .any(|e| e["kind"] == "link" && e["rel_type"] == "links_to"),
        "a links_to edge is present: {edges:?}"
    );
}

/// **Every build_context node carries its engram's `status` and `tags`**, so
/// an agent gathering context for a plan can tell a decided engram from a
/// tentative one without reading each. On both transports, in JSON and in
/// TOON, where the tags join into one cell.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_nodes_carry_status_and_tags() {
    for http in [false, true] {
        for pin_json in [true, false] {
            let h = Harness::build(&["eng"], false, pin_json).await;
            let (client, _server) = if http {
                h.connect_http().await
            } else {
                h.connect().await
            };
            let peer = client.peer();
            call(
                peer,
                "write_engram",
                json!({ "domain": "eng", "title": "Kafka Idea", "status": "proposed",
                        "tags": ["queue", "kafka"],
                        "content": "- [idea] move the queue to Kafka #queue" }),
            )
            .await
            .unwrap();
            call(
                peer,
                "write_engram",
                json!({ "domain": "eng", "title": "Deploy Queue", "tags": ["queue"],
                        "content": "- [decision] jobs go through Redis #queue\n- relates_to [[Kafka Idea]]" }),
            )
            .await
            .unwrap();

            let text = call_text(
                peer,
                "build_context",
                json!({ "anchor": "crystalline://eng/deploy-queue", "depth": 1 }),
            )
            .await
            .unwrap();
            let label = format!("http: {http}, json: {pin_json}");
            if pin_json {
                let out: Value = serde_json::from_str(&text).unwrap();
                let nodes = out["nodes"].as_array().unwrap();
                let node = |permalink: &str| {
                    nodes
                        .iter()
                        .find(|n| n["permalink"] == permalink)
                        .unwrap_or_else(|| panic!("{label}: no {permalink}: {out}"))
                        .clone()
                };
                let seed = node("deploy-queue");
                assert_eq!(seed["status"], json!("stable"), "{label}: {seed}");
                assert_eq!(seed["tags"], json!(["queue"]), "{label}: {seed}");
                let idea = node("kafka-idea");
                assert_eq!(idea["status"], json!("proposed"), "{label}: {idea}");
                assert_eq!(idea["tags"], json!(["kafka", "queue"]), "{label}: {idea}");
            } else {
                let header = text
                    .lines()
                    .find(|l| l.trim_start().starts_with("nodes["))
                    .unwrap_or_else(|| panic!("{label}: no nodes table: {text}"));
                assert!(
                    header.contains("status") && header.contains("tags"),
                    "{label}: {header}"
                );
                let row = text
                    .lines()
                    .find(|l| l.contains("kafka-idea"))
                    .unwrap_or_else(|| panic!("{label}: no kafka-idea row: {text}"));
                assert!(
                    row.contains("proposed") && row.contains("\"kafka,queue\""),
                    "{label}: {row}"
                );
            }
        }
    }
}

/// The neighbour ranking (seeded personalized PageRank, salience-lifted) picks
/// the truncation survivor by spread mass rather than by ascending engram id.
/// Far is written first so it lands the smallest id; under the old
/// ascending-id truncation it would be the one kept. Near sits one hop from
/// the seed and Far two, so ranked mass favors Near - the new behavior keeps
/// Near and drops Far.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_ranked_truncation_keeps_near_over_far() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // Write order fixes ascending ids: Far, then Near, then Seed.
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Far", "content": "far outpost ranking fixture" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Near", "content": "- relates_to [[Far]]" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Seed", "content": "- relates_to [[Near]]" }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "build_context",
        json!({ "anchor": "crystalline://eng/seed", "depth": 2, "max_related": 1 }),
    )
    .await
    .unwrap();
    let nodes = out["nodes"].as_array().unwrap();
    let perms: Vec<&str> = nodes
        .iter()
        .map(|n| n["permalink"].as_str().unwrap())
        .collect();
    assert_eq!(nodes.len(), 2, "seed plus exactly one related: {perms:?}");
    assert!(perms.contains(&"near"), "near kept over far: {perms:?}");
    assert!(!perms.contains(&"far"), "far dropped: {perms:?}");
    let seed_node = nodes.iter().find(|n| n["permalink"] == "seed").unwrap();
    assert_eq!(seed_node["seed"], json!(true));
}

/// A and B hang off Seed with the identical edge shape (one `relates_to` bullet
/// each), so pure spreading-activation mass ties them exactly. A is written
/// first (smaller id, plain) - the old ascending-id truncation, and a pure
/// mass tiebreak, would both keep A. Only the salience prior (B carries
/// `metadata.salience: 9`) breaks the tie, proving the store-to-engine
/// salience plumbing end to end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_salient_neighbor_outranks_plain() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "A", "content": "plain neighbor salience fixture" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "B",
            "content": "salient neighbor salience fixture",
            "metadata": { "salience": 9 },
        }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Seed",
            "content": "- relates_to [[A]]\n- relates_to [[B]]",
        }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "build_context",
        json!({ "anchor": "crystalline://eng/seed", "depth": 1, "max_related": 1 }),
    )
    .await
    .unwrap();
    let perms: Vec<&str> = out["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["permalink"].as_str().unwrap())
        .collect();
    assert!(perms.contains(&"b"), "salient B kept: {perms:?}");
    assert!(!perms.contains(&"a"), "plain A dropped: {perms:?}");
}

/// A and B hang off Seed with the identical edge shape (one `relates_to`
/// bullet each) and neither carries salience metadata, so pure
/// spreading-activation mass ties them exactly. A is written first (smaller
/// id) - the ascending-id tiebreak would keep A on a pure mass tie. Only the
/// retired-status fade (A is `superseded`, B is default `current`) can flip
/// the tiebreak to B, proving the store-to-engine retired-weight plumbing end
/// to end. The node objects must carry no `status` key - the wire shape is
/// unchanged even though `GraphNode.status` now feeds ranking internally.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_retired_neighbor_loses_to_equal_current() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "A",
            "content": "retired neighbor fixture",
            "status": "superseded",
        }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "B", "content": "current neighbor fixture" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Seed",
            "content": "- relates_to [[A]]\n- relates_to [[B]]",
        }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "build_context",
        json!({ "anchor": "crystalline://eng/seed", "depth": 1, "max_related": 1 }),
    )
    .await
    .unwrap();
    let nodes = out["nodes"].as_array().unwrap();
    let perms: Vec<&str> = nodes
        .iter()
        .map(|n| n["permalink"].as_str().unwrap())
        .collect();
    assert!(perms.contains(&"b"), "current B kept: {perms:?}");
    assert!(!perms.contains(&"a"), "retired A dropped: {perms:?}");
    // The status ranks and, since 0.35.0, is shown too, so a reader tells a
    // retired or tentative node apart without reading it.
    for node in nodes {
        assert!(
            node["status"].is_string(),
            "every node carries its status: {node:?}"
        );
    }
}

/// One engram file in `eng`, with `recorded_at` when one is given.
fn context_fixture(h: &Harness, slug: &str, recorded_at: Option<&str>, body: &str) {
    let recorded = recorded_at
        .map(|date| format!("recorded_at: {date}\n"))
        .unwrap_or_default();
    std::fs::write(
        h.root.join(format!("eng/{slug}.md")),
        format!(
            "---\ntype: engram\ntitle: {slug}\npermalink: {slug}\ntags:\n  - eng\nstatus: stable\n{recorded}---\n\n# {slug}\n\n{body}\n"
        ),
    )
    .unwrap();
}

/// `timeframe` keeps the related engrams recorded inside the window and drops
/// an older one and one with no date, while the anchor, recorded long ago,
/// stays; the older engram still bridges the ranking to a recent one behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_timeframe_keeps_recent_related_engrams() {
    let h = Harness::new(&["eng"]).await;
    let today = crystalline_core::time::today_utc().ymd();
    context_fixture(
        &h,
        "seed",
        Some("2020-01-01"),
        "- relates_to [[fresh]]\n- relates_to [[stale]]\n- relates_to [[undated]]",
    );
    context_fixture(&h, "fresh", Some(&today), "Fresh.");
    context_fixture(&h, "stale", Some("2020-01-01"), "- relates_to [[behind]]");
    context_fixture(&h, "undated", None, "Undated.");
    context_fixture(&h, "behind", Some(&today), "Behind the stale one.");
    h.engine.sync(None).await.unwrap();
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let perms = |out: &Value| -> Vec<String> {
        let mut perms: Vec<String> = out["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["permalink"].as_str().unwrap().to_string())
            .collect();
        perms.sort();
        perms
    };
    let all = call(
        peer,
        "build_context",
        json!({ "anchor": "crystalline://eng/seed", "depth": 2 }),
    )
    .await
    .unwrap();
    assert_eq!(
        perms(&all),
        ["behind", "fresh", "seed", "stale", "undated"],
        "without a timeframe the whole neighbourhood comes back"
    );
    let recent = call(
        peer,
        "build_context",
        json!({ "anchor": "crystalline://eng/seed", "depth": 2, "timeframe": "30d" }),
    )
    .await
    .unwrap();
    assert_eq!(
        perms(&recent),
        ["behind", "fresh", "seed"],
        "the window keeps the anchor and the recent engrams: {recent}"
    );
    assert_eq!(recent["timeframe"], json!("30d"));
}

/// `max_related` is clamped at 100 however many related engrams an anchor
/// has and however many are asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_max_related_is_clamped_at_100() {
    let h = Harness::new(&["eng"]).await;
    let links: Vec<String> = (0..105).map(|n| format!("- relates_to [[r{n}]]")).collect();
    context_fixture(&h, "hub", None, &links.join("\n"));
    for n in 0..105 {
        context_fixture(&h, &format!("r{n}"), None, "A spoke.");
    }
    h.engine.sync(None).await.unwrap();
    let (client, _server) = h.connect().await;
    let out = call(
        client.peer(),
        "build_context",
        json!({ "anchor": "crystalline://eng/hub", "max_related": 1000 }),
    )
    .await
    .unwrap();
    let nodes = out["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 101, "the anchor plus 100 related engrams");
}

/// The schema advertises what the engine clamps to, and the description
/// teaches the window, so an agent never learns a bound the server ignores.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_schema_states_its_bounds() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_all_tools().await.unwrap();
    let tool = tools
        .iter()
        .find(|t| t.name == "build_context")
        .expect("build_context tool present");
    let schema = serde_json::to_value(&tool.input_schema).unwrap();
    let props = &schema["properties"];
    assert_eq!(props["depth"]["minimum"], json!(1), "{schema}");
    assert_eq!(props["depth"]["maximum"], json!(3), "{schema}");
    assert_eq!(props["max_related"]["maximum"], json!(100), "{schema}");
    let timeframe = props["timeframe"]["description"].as_str().unwrap_or("");
    assert!(!timeframe.contains("advisory"), "{timeframe}");
    let description = tool.description.as_deref().unwrap_or("");
    for needle in ["timeframe", "at most 100", "depth is 1 to 3"] {
        assert!(description.contains(needle), "{needle} in {description}");
    }
}

/// A glob anchor over a shared permalink prefix seeds two engrams at once.
/// With `max_related: 0` the ranking has no truncation budget for anything
/// beyond the seeds, so both must still come back - seeds are never subject
/// to the related-node cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_seeds_always_kept() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Grove Alpha",
            "content": "grove alpha seed-cap fixture",
            "folder": "grove",
        }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Grove Beta",
            "content": "grove beta seed-cap fixture",
            "folder": "grove",
        }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "build_context",
        json!({ "anchor": "crystalline://eng/grove/*", "depth": 1, "max_related": 0 }),
    )
    .await
    .unwrap();
    let nodes = out["nodes"].as_array().unwrap();
    let perms: Vec<&str> = nodes
        .iter()
        .map(|n| n["permalink"].as_str().unwrap())
        .collect();
    assert_eq!(
        nodes.len(),
        2,
        "both seeds present, nothing else: {perms:?}"
    );
    assert!(perms.contains(&"grove/grove-alpha"), "{perms:?}");
    assert!(perms.contains(&"grove/grove-beta"), "{perms:?}");
    assert!(
        nodes.iter().all(|n| n["seed"] == json!(true)),
        "every node is a seed: {nodes:?}"
    );
}

/// The ranker is a pure function of the graph slice, and seeds are always
/// emitted before related nodes: two identical calls return byte-identical
/// `nodes` arrays, and no related node ever precedes a seed within one array.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_is_deterministic_and_seeds_first() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // Same chain shape as the truncation test (Origin -> Inner -> Outer), but
    // max_related is generous enough here to keep every node in view.
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Outer", "content": "outer determinism fixture" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Inner", "content": "- relates_to [[Outer]]" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Origin", "content": "- relates_to [[Inner]]" }),
    )
    .await
    .unwrap();

    let params = json!({ "anchor": "crystalline://eng/origin", "depth": 2, "max_related": 10 });
    let first = call(peer, "build_context", params.clone()).await.unwrap();
    let second = call(peer, "build_context", params).await.unwrap();
    assert_eq!(first["nodes"], second["nodes"], "identical across calls");

    let nodes = first["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 3, "seed plus both related nodes: {nodes:?}");
    let mut seen_non_seed = false;
    for node in nodes {
        let is_seed = node["seed"].as_bool().unwrap();
        if is_seed {
            assert!(!seen_non_seed, "seed after non-seed: {nodes:?}");
        } else {
            seen_non_seed = true;
        }
    }
}

/// An agent that guesses `permalink` (every hit and receipt carries that name)
/// still reaches the engram: `permalink` is an alias for `identifier`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_engram_accepts_permalink_as_an_alias_for_identifier() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Aliased", "content": "the aliased body" }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "permalink": "aliased" }),
    )
    .await
    .unwrap();
    assert!(out.to_string().contains("the aliased body"), "{out}");

    // Both spellings at once is a duplicate field, and the error names it.
    let err = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "aliased", "permalink": "aliased" }),
    )
    .await;
    // The refusal arrives as the call's own text, not as a protocol error.
    let err = match err {
        Ok(v) => v.to_string(),
        Err(e) => e,
    };
    assert!(err.contains("duplicate field"), "{err}");
    assert!(err.contains("identifier"), "{err}");
}

/// The alias reaches the write verbs too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_and_delete_engram_accept_permalink_as_an_alias() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Victim", "content": "first body" }),
    )
    .await
    .unwrap();

    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "permalink": "victim",
            "operation": "append",
            "content": "appended line",
        }),
    )
    .await
    .unwrap();
    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "victim" }),
    )
    .await
    .unwrap();
    assert!(out.to_string().contains("appended line"), "{out}");

    call(
        peer,
        "delete_engram",
        json!({ "domain": "eng", "permalink": "victim" }),
    )
    .await
    .unwrap();
    let gone = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "victim" }),
    )
    .await;
    assert!(
        gone.is_err() || gone.as_ref().unwrap().to_string().contains("not found"),
        "{gone:?}"
    );
}

/// The advertised schema is unchanged by the alias: `identifier` only, and
/// still required.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_alias_does_not_reach_the_advertised_schema() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_all_tools().await.unwrap();
    for name in [
        "read_engram",
        "edit_engram",
        "split_engram",
        "delete_engram",
    ] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        let schema = serde_json::to_value(&tool.input_schema).unwrap();
        let props = schema["properties"].as_object().unwrap();
        assert!(props.contains_key("identifier"), "{name}: {schema}");
        assert!(!props.contains_key("permalink"), "{name}: {schema}");
        let required = schema["required"].as_array().unwrap();
        assert!(required.contains(&json!("identifier")), "{name}: {schema}");
    }
}

/// read_engram enriches its response with per-reference resolution: relations
/// and prose links each carry a `resolved` flag, a resolving reference sets it
/// true and a dangling one false. A resolving outbound reference also earns the
/// build_context `related` hint.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_engram_reports_reference_resolution() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // A present target, then a source whose two relations and two prose links mix
    // resolving and dangling references, including a cross-domain link into a
    // domain that is not registered.
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Target", "content": "the target body" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Source",
            "content": "Prose mentions [[Target]] and [[other:Ghost]] here.\n\n- depends_on [[Target]]\n- blocks [[Missing]]",
        }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "read_engram",
        json!({ "identifier": "source", "domain": "eng" }),
    )
    .await
    .unwrap();

    // Nothing in this binary ever served HTTP, so there is no page to point a
    // person at: no address, and no note telling anybody to configure one.
    // The resolved outcomes live in `web_url.rs`, which records an intent.
    assert!(
        out.get("web_url").is_none() && out.get("web_url_note").is_none(),
        "no HTTP surface means neither key: {out}"
    );

    // Relations gained a resolved flag, keyed by relation type.
    let relations = out["relations"].as_array().unwrap();
    let depends = relations
        .iter()
        .find(|r| r["rel_type"] == json!("depends_on"))
        .expect("depends_on relation present");
    assert_eq!(
        depends["resolved"],
        json!(true),
        "resolving relation: {out}"
    );
    assert_eq!(depends["target"]["target"], json!("Target"));
    let blocks = relations
        .iter()
        .find(|r| r["rel_type"] == json!("blocks"))
        .expect("blocks relation present");
    assert_eq!(blocks["resolved"], json!(false), "dangling relation: {out}");

    // The new links array carries the same flag for prose wikilinks.
    let links = out["links"].as_array().unwrap();
    let to_target = links
        .iter()
        .find(|l| l["target"]["target"] == json!("Target"))
        .expect("prose link to Target present");
    assert_eq!(to_target["resolved"], json!(true), "resolving link: {out}");
    let cross = links
        .iter()
        .find(|l| l["target"]["target"] == json!("Ghost"))
        .expect("cross-domain prose link present");
    assert_eq!(cross["target"]["domain"], json!("other"));
    assert_eq!(
        cross["resolved"],
        json!(false),
        "dangling cross-domain link: {out}"
    );

    // Nothing points at Source, so no inbound summary is emitted.
    assert!(out.get("inbound").is_none(), "no inbound expected: {out}");
    assert!(
        out.get("local_change").is_none(),
        "a direct domain never carries the key: {out}"
    );
    // But resolving outbound references earn the build_context hint.
    let related = out["related"].as_str().expect("related hint present");
    assert!(
        related.contains("build_context"),
        "related names build_context: {related}"
    );
}

/// The inbound summary counts every reference pointing at an engram and samples
/// at most five of them, so a heavily linked engram stays compact.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_engram_inbound_summary_is_capped() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Hub", "content": "the hub body" }),
    )
    .await
    .unwrap();
    // Seven distinct engrams each point at Hub with a relation.
    for i in 0..7 {
        call(
            peer,
            "write_engram",
            json!({
                "domain": "eng",
                "title": format!("Linker {i}"),
                "content": "- cites [[Hub]]",
            }),
        )
        .await
        .unwrap();
    }

    let out = call(
        peer,
        "read_engram",
        json!({ "identifier": "hub", "domain": "eng" }),
    )
    .await
    .unwrap();
    let inbound = &out["inbound"];
    assert_eq!(
        inbound["count"],
        json!(7),
        "all seven linkers counted: {out}"
    );
    let refs = inbound["refs"].as_array().unwrap();
    assert_eq!(refs.len(), 5, "the sample is capped at five: {out}");
    for r in refs {
        assert_eq!(r["domain"], json!("eng"));
        assert!(r["path"].as_str().is_some(), "each ref names a path: {r}");
        assert_eq!(
            r["kind"],
            json!("relation"),
            "kind serializes lowercase: {r}"
        );
    }
}

/// read_engram on an isolated engram - nothing points in, and its one outbound
/// reference dangles - omits both the inbound summary and the related hint. The
/// related hint gates on resolved outbound references, not their mere presence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_engram_isolated_omits_inbound_and_related() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // A lone engram whose single relation points at a target that does not
    // exist: an unresolved outbound reference, and nothing links back.
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Lonely", "content": "- needs [[Nonexistent]]" }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "read_engram",
        json!({ "identifier": "lonely", "domain": "eng" }),
    )
    .await
    .unwrap();

    assert!(out.get("inbound").is_none(), "no inbound expected: {out}");
    assert!(
        out.get("related").is_none(),
        "no related hint without a resolved outbound reference: {out}"
    );
    // The dangling relation is still reported, flagged unresolved.
    assert_eq!(
        out["relations"][0]["resolved"],
        json!(false),
        "the dangling relation is unresolved: {out}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recent_list_browse_delete() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Fresh", "content": "fresh", "folder": "sub" }),
    )
    .await
    .unwrap();

    // recent_activity finds today's engram.
    let recent = call(peer, "recent_activity", json!({ "timeframe": "7d" }))
        .await
        .unwrap();
    assert!(recent["count"].as_u64().unwrap() >= 1);

    // list_domains with routing bullets from the MANIFEST.
    let domains = call(peer, "list_domains", json!({ "include_routing": true }))
        .await
        .unwrap();
    let d0 = &domains["domains"][0];
    assert_eq!(d0["name"], json!("eng"));
    let bullets = d0["when_to_use"].as_array().unwrap();
    assert!(
        bullets
            .iter()
            .any(|b| b.as_str().unwrap().contains("Route here"))
    );

    // browse_domain lists the sub folder and its engram.
    let browse = call(
        peer,
        "browse_domain",
        json!({ "domain": "eng", "path": "/", "depth": 2 }),
    )
    .await
    .unwrap();
    assert!(
        browse["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "sub")
    );
    // And the row carries the engram's status, so an agent browsing a domain
    // can tell a retired engram from a live one without reading it.
    let fresh = browse["engrams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["permalink"] == "sub/fresh")
        .unwrap_or_else(|| panic!("the browse lists the engram just written: {browse}"));
    assert_eq!(fresh["status"], "stable", "{fresh}");

    // delete removes the file and index row.
    let del = call(
        peer,
        "delete_engram",
        json!({ "identifier": "sub/fresh", "domain": "eng" }),
    )
    .await
    .unwrap();
    assert_eq!(del["deleted"], json!(true));
    assert!(!h.root.join("eng/sub/fresh.md").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_and_infer_schema() {
    let h = Harness::new(&["eng"]).await;

    // A schema engram requiring a `decision` observation on `note` engrams. It is
    // written to disk then indexed via a sync, mirroring a curated schema file.
    let schema_md = "---\ntype: schema\ntitle: Note Schema\npermalink: note-schema\ntags:\n  - schema\nstatus: current\nrecorded_at: 2026-01-01\nentity: note\nversion: 1\nschema:\n  decision: string\nsettings:\n  validation: warn\n---\n\n# Note Schema\n";
    std::fs::write(h.root.join("eng/note-schema.md"), schema_md).unwrap();
    h.engine.sync(None).await.unwrap();

    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // A conforming and a non-conforming note.
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Good", "type": "note", "content": "- [decision] do it" }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Bad", "type": "note", "content": "no observations here" }),
    )
    .await
    .unwrap();

    let out = call(
        peer,
        "validate_engrams",
        json!({ "domain": "eng", "type": "note" }),
    )
    .await
    .unwrap();
    assert!(out["schemas"].as_u64().unwrap() >= 1);
    let issues = out["issues"].as_array().unwrap();
    assert!(
        issues.iter().any(|i| i["permalink"] == json!("bad")),
        "the non-conforming note is flagged: {issues:?}"
    );

    let inferred = call(
        peer,
        "infer_schema",
        json!({ "domain": "eng", "type": "note" }),
    )
    .await
    .unwrap();
    assert_eq!(inferred["type"], json!("note"));
    assert!(inferred["count"].as_u64().unwrap() >= 2);
}

/// The opt-in `drift` flag reports observation categories and relation types
/// that drift from the schema: in use but undeclared, and declared but unused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_engrams_reports_schema_drift() {
    // `bare` has no schema engram: the zero-schema drift shape is checked there.
    let h = Harness::new(&["eng", "bare"]).await;

    // A schema for `note` engrams declaring two observation categories
    // (`decision`, `pattern`) and one relation type (`depends_on`).
    let schema_md = "---\ntype: schema\ntitle: Note Schema\npermalink: note-schema\ntags:\n  - schema\nstatus: current\nrecorded_at: 2026-01-01\nentity: note\nversion: 1\nschema:\n  decision: string\n  pattern: string\n  depends_on: Note\nsettings:\n  validation: warn\n---\n\n# Note Schema\n";
    std::fs::write(h.root.join("eng/note-schema.md"), schema_md).unwrap();
    h.engine.sync(None).await.unwrap();

    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // A note that uses `decision` (declared) and `insight` (undeclared), and
    // relates via `depends_on` (declared) and `relates_to` (undeclared). The
    // declared `pattern` category is left unused.
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Drifter",
            "type": "note",
            "content": "- [decision] chose it\n\n- [insight] noticed something\n\n- depends_on [[Foo]]\n\n- relates_to [[Bar]]",
        }),
    )
    .await
    .unwrap();

    // Flag on: the drift block reports each of the four lists precisely.
    let out = call(
        peer,
        "validate_engrams",
        json!({ "domain": "eng", "type": "note", "drift": true }),
    )
    .await
    .unwrap();
    let drift = out["drift"].as_array().unwrap();
    assert_eq!(
        drift.len(),
        1,
        "one entry per schema with a target: {drift:?}"
    );
    let entry = &drift[0];
    assert_eq!(entry["schema"], json!("note"));
    assert_eq!(entry["undeclared_observations"], json!(["insight"]));
    assert_eq!(entry["undeclared_relations"], json!(["relates_to"]));
    assert_eq!(entry["unused_observations"], json!(["pattern"]));
    assert_eq!(entry["unused_relations"], json!([]));

    // Flag off (the default): the drift key is absent, leaving existing callers
    // untouched.
    let off = call(
        peer,
        "validate_engrams",
        json!({ "domain": "eng", "type": "note" }),
    )
    .await
    .unwrap();
    assert!(
        off.get("drift").is_none(),
        "drift key absent when the flag is off: {off}"
    );

    // Flag on with no schema in the domain: `schemas` is zero and `drift` is an
    // honest empty array, not absent.
    call(
        peer,
        "write_engram",
        json!({ "domain": "bare", "title": "Loose", "type": "note", "content": "- [decision] whatever" }),
    )
    .await
    .unwrap();
    let bare = call(
        peer,
        "validate_engrams",
        json!({ "domain": "bare", "drift": true }),
    )
    .await
    .unwrap();
    assert_eq!(bare["schemas"], json!(0));
    assert_eq!(bare["drift"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vocabulary_lists_tags_categories_and_relation_types() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Alpha",
            // `legacy` is a frontmatter-only tag and `urgent` an observation-only
            // tag, so their engram and observation counts are unequal and a
            // swapped assignment in the backend would be caught below.
            "tags": ["database", "api", "legacy"],
            "content": "- [decision] chose postgres #database\n\n- [pattern] api uses rest #api #urgent\n\n- depends_on [[Beta]]",
        }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Beta",
            "tags": ["database"],
            "content": "- [decision] indexed the table #database",
        }),
    )
    .await
    .unwrap();

    // Scoped to the domain: the response echoes the domain and each tag carries
    // both its engram and its observation usage count.
    let vocab = call(peer, "vocabulary", json!({ "domain": "eng" }))
        .await
        .unwrap();
    assert_eq!(vocab["domain"], json!("eng"));
    let tags = vocab["tags"].as_array().unwrap();
    // `database` tags two engrams and two observations, so it leads the list.
    assert_eq!(
        tags[0]["name"],
        json!("database"),
        "most-used tag first: {vocab}"
    );
    assert_eq!(
        tags[0]["engrams"],
        json!(2),
        "database tags two engrams: {vocab}"
    );
    assert_eq!(
        tags[0]["observations"],
        json!(2),
        "database tags two observations: {vocab}"
    );
    // Unequal-count tags guard the engram-vs-observation aggregation against a
    // swap: `legacy` is frontmatter-only, `urgent` observation-only.
    let legacy = tags
        .iter()
        .find(|t| t["name"] == json!("legacy"))
        .expect("legacy tag present");
    assert_eq!(
        legacy["engrams"],
        json!(1),
        "legacy tags one engram: {vocab}"
    );
    assert_eq!(
        legacy["observations"],
        json!(0),
        "legacy is frontmatter-only: {vocab}"
    );
    let urgent = tags
        .iter()
        .find(|t| t["name"] == json!("urgent"))
        .expect("urgent tag present");
    assert_eq!(
        urgent["engrams"],
        json!(0),
        "urgent is observation-only: {vocab}"
    );
    assert_eq!(
        urgent["observations"],
        json!(1),
        "urgent tags one observation: {vocab}"
    );

    let categories: Vec<&str> = vocab["categories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["name"].as_str())
        .collect();
    assert!(
        categories.contains(&"decision") && categories.contains(&"pattern"),
        "observation categories are listed: {vocab}"
    );
    let rels: Vec<&str> = vocab["relation_types"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["name"].as_str())
        .collect();
    assert!(
        rels.contains(&"depends_on"),
        "relation types are listed: {vocab}"
    );

    // Omitting the domain is an all-domain sweep, which echoes a null domain.
    let all = call(peer, "vocabulary", json!({})).await.unwrap();
    assert_eq!(
        all["domain"],
        Value::Null,
        "an all-domain sweep reports a null domain: {all}"
    );
}

/// Models routinely double-encode nested tool arguments: a `metadata`
/// object arriving as a JSON string is accepted by parsing it first, so
/// temporal bounds set that way land in the frontmatter instead of
/// erroring. Anything that is not an object, before or after decoding,
/// still fails with the plain must-be-an-object error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_engram_accepts_metadata_as_a_json_encoded_string() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Bounded policy",
            "content": "A bounded rule.\n\n- [fact] bounded #eng\n- [fact] expires soon #eng",
            "tags": ["eng"],
            "metadata": "{\"valid_to\": \"2026-09-30\"}",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(h.root.join("eng/bounded-policy.md")).unwrap();
    assert!(text.contains("valid_to"), "valid_to missing: {text}");
    assert!(text.contains("2026-09-30"), "bound value missing: {text}");

    let err = call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Nope",
            "content": "x",
            "metadata": "not json at all",
        }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("must be an object"), "unexpected error: {err}");
}

/// The write path enforces the temporal contract: a date field carrying a
/// time-of-day component is rejected with the day-granular message and no file
/// is created. write_engram and the CLI write share this engine call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_engram_rejects_a_timestamp_in_a_date_field() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let err = call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Timestamped bound",
            "content": "A rule.",
            "metadata": { "valid_to": "2026-07-15T10:30:00Z" },
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("must be a plain ISO date (YYYY-MM-DD)"),
        "unexpected error: {err}"
    );
    assert!(
        !h.root.join("eng/timestamped-bound.md").exists(),
        "the engram file must not be created when the write is rejected"
    );
}

/// The collision check runs ahead of `build_markdown`: a create with
/// unbuildable content at a permalink that is already taken answers
/// "permalink already exists ... pass overwrite=true to replace", not the
/// content error `build_markdown` would otherwise raise first. The plainer
/// message is the more useful of the two, and the one this verb gave before
/// `build_markdown` was ever hoisted ahead of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_capture_at_a_taken_permalink_answers_the_collision_refusal() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Taken Title",
            "content": "The engram that already holds this permalink.",
        }),
    )
    .await
    .unwrap();

    let err = call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Taken Title",
            "content": "A second capture at the same title, with content that could not be built.",
            "metadata": { "valid_to": "2026-07-15T10:30:00Z" },
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("already exists") && err.contains("pass overwrite=true to replace"),
        "the collision refusal, not the malformed-content error: {err}"
    );
}

/// A sentinel far-future `valid_to` is dropped on write: open-ended validity is
/// expressed by absence, not by a distant date. The write succeeds and the
/// field never lands in the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_engram_drops_a_sentinel_valid_to() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Open ended",
            "content": "Valid forever.",
            "metadata": { "valid_to": "9999-12-30" },
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(h.root.join("eng/open-ended.md")).unwrap();
    assert!(
        !text.contains("valid_to"),
        "the sentinel valid_to must be dropped: {text}"
    );
}

/// A plain ISO `valid_from` is promoted into the typed frontmatter field, so
/// read_engram returns it as a date rather than an unparsed extra value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_engram_promotes_a_plain_valid_from() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Bounded start",
            "content": "Valid from a date.",
            "metadata": { "valid_from": "2026-01-01" },
        }),
    )
    .await
    .unwrap();
    let out = call(
        peer,
        "read_engram",
        json!({ "identifier": "bounded-start", "domain": "eng" }),
    )
    .await
    .unwrap();
    assert_eq!(
        out["frontmatter"]["valid_from"],
        json!("2026-01-01"),
        "valid_from must be a typed date: {out}"
    );
}

/// The edit path enforces the same contract: a find_replace that injects a
/// timestamped `valid_to` into the frontmatter is rejected and the file on disk
/// is left byte-for-byte unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_rejects_an_injected_timestamp_bound() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Editable", "content": "A rule." }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/editable.md");
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(
        before.contains("status: stable"),
        "the edit anchor is missing: {before}"
    );

    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "editable",
            "operation": "find_replace",
            "find_text": "status: stable",
            "content": "status: stable\nvalid_to: 2026-07-15T10:30:00Z",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("must be a plain ISO date (YYYY-MM-DD)"),
        "unexpected error: {err}"
    );
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        before, after,
        "the file must be unchanged after a rejected edit"
    );
}

/// An edit that injects a sentinel far-future `valid_to` succeeds, but the
/// bound is surgically dropped so absence keeps expressing open-ended validity.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_drops_an_injected_sentinel_bound() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Sentinel edit", "content": "A rule." }),
    )
    .await
    .unwrap();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "sentinel-edit",
            "operation": "find_replace",
            "find_text": "status: stable",
            "content": "status: stable\nvalid_to: 9999-12-30",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(h.root.join("eng/sentinel-edit.md")).unwrap();
    assert!(
        !text.contains("valid_to"),
        "the sentinel valid_to must be dropped: {text}"
    );
    assert!(
        !text.contains("9999-12-30"),
        "the sentinel value must be gone: {text}"
    );
}

/// recorded_at is the one temporal field a null cannot drop: it is required
/// (T001), so an edit that blanks it is rejected and the file on disk is left
/// byte-for-byte unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_rejects_a_nulled_recorded_at() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Recorded", "content": "A rule." }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/recorded.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let recorded_line = before
        .lines()
        .find(|l| l.starts_with("recorded_at: "))
        .unwrap_or_else(|| panic!("no recorded_at line: {before}"));

    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "recorded",
            "operation": "find_replace",
            "find_text": recorded_line,
            "content": "recorded_at:",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("recorded_at must be a plain ISO date"),
        "unexpected error: {err}"
    );
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        before, after,
        "the file must be unchanged after a rejected edit"
    );
}

/// Write an engram straight to disk and sync it, for the set_frontmatter tests
/// that need a specific legacy frontmatter shape rather than what a write
/// produces. `fields` are extra frontmatter lines.
async fn plant(h: &Harness, domain: &str, slug: &str, fields: &str) -> std::path::PathBuf {
    let md = format!(
        "---\ntype: engram\ntitle: {slug}\npermalink: {slug}\ntags:\n  - eng\nrecorded_at: 2026-01-01\n{fields}---\n\n# {slug}\n\nA rule.\n"
    );
    let path = h.root.join(domain).join(format!("{slug}.md"));
    std::fs::write(&path, md).unwrap();
    h.engine.sync(None).await.unwrap();
    path
}

/// The lines a line diff of `before` and `after` reports as removed and
/// added, with the `generated` line left out of both sides first: a real
/// edit restamps it, and that line moving is expected. Common leading and
/// trailing lines are dropped, which is exact for one block of change.
fn changed_lines(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let keep = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|l| !l.starts_with("generated:"))
            .map(str::to_string)
            .collect()
    };
    let (a, b) = (keep(before), keep(after));
    let mut start = 0;
    while start < a.len() && start < b.len() && a[start] == b[start] {
        start += 1;
    }
    let (mut ea, mut eb) = (a.len(), b.len());
    while ea > start && eb > start && a[ea - 1] == b[eb - 1] {
        ea -= 1;
        eb -= 1;
    }
    (a[start..ea].to_vec(), b[start..eb].to_vec())
}

/// The checksum a read hands out for an engram.
async fn checksum_of(peer: &Peer<RoleClient>, domain: &str, identifier: &str) -> String {
    let read = call(
        peer,
        "read_engram",
        json!({ "domain": domain, "identifier": identifier }),
    )
    .await
    .unwrap();
    read["checksum"].as_str().unwrap().to_string()
}

/// A list set_frontmatter writes is the list write_engram writes: one more
/// item right after a write adds exactly one line. Only the generated line
/// moves beside it, because a real edit is stamped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_frontmatter_after_a_write_changes_only_the_line_it_adds() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let sources = [
        "https://example.com/page#frag",
        "notedown://jordi/n1/p0#b1",
        "a: b",
        "#hash",
        "\"quoted\"",
        "Grüße",
    ];
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng", "title": "Listed", "content": "A rule.",
            "tags": ["alpha", "beta"],
            "metadata": { "sources": sources },
        }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/listed.md");

    let before = std::fs::read_to_string(&path).unwrap();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "listed", "operation": "set_frontmatter",
            "key": "tags", "values": ["alpha", "beta", "gamma"],
        }),
    )
    .await
    .unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        changed_lines(&before, &after),
        (vec![], vec!["- gamma".to_string()]),
        "{before}\n=====\n{after}"
    );

    let before = after;
    let mut more: Vec<&str> = sources.to_vec();
    more.push("https://example.com/new#x");
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "listed", "operation": "set_frontmatter",
            "key": "sources", "values": more,
        }),
    )
    .await
    .unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        changed_lines(&before, &after),
        (vec![], vec!["- https://example.com/new#x".to_string()]),
        "{before}\n=====\n{after}"
    );
    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "listed" }),
    )
    .await
    .unwrap();
    assert_eq!(out["frontmatter"]["extra"]["sources"], json!(more), "{out}");
}

/// A set_frontmatter that leaves the engram saying what it said writes
/// nothing: the file keeps its bytes, the checksum and the generated block
/// stay, and the receipt says unchanged: true. Compared as values, so tags
/// that fold to the stored ones and a 0.25.1-style indented list are equal,
/// while a new order is a change. A stale checksum is still refused first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_frontmatter_that_changes_nothing_writes_nothing() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng", "title": "Same", "content": "A rule.",
            "tags": ["alpha", "beta"],
            "metadata": { "sources": ["https://example.com/a", "https://example.com/b#c"] },
        }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/same.md");
    let stored = std::fs::read_to_string(&path).unwrap();
    let checksum = checksum_of(peer, "eng", "same").await;

    for (key, values) in [
        ("tags", json!(["alpha", "beta"])),
        // Folded, deduplicated and blank-dropped the way the write folds.
        ("tags", json!(["Alpha", " beta ", "alpha", ""])),
        (
            "sources",
            json!(["https://example.com/a", "https://example.com/b#c"]),
        ),
        (
            "sources",
            json!([
                " https://example.com/a",
                "https://example.com/b#c",
                "https://example.com/a",
                " "
            ]),
        ),
    ] {
        let receipt = call(
            peer,
            "edit_engram",
            json!({
                "domain": "eng", "identifier": "same", "operation": "set_frontmatter",
                "key": key, "values": values, "expected_checksum": checksum,
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            receipt["unchanged"],
            json!(true),
            "{key} {values}: {receipt}"
        );
        assert_eq!(receipt["permalink"], json!("same"), "{receipt}");
        assert_eq!(
            stored,
            std::fs::read_to_string(&path).unwrap(),
            "{key} {values}"
        );
        assert_eq!(checksum, checksum_of(peer, "eng", "same").await);
    }
    let receipt = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "same", "operation": "set_frontmatter",
            "key": "status", "value": "stable",
        }),
    )
    .await
    .unwrap();
    assert_eq!(receipt["unchanged"], json!(true), "{receipt}");
    assert_eq!(stored, std::fs::read_to_string(&path).unwrap());

    // A stale checksum is refused even when the edit would change nothing.
    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "same", "operation": "set_frontmatter",
            "key": "tags", "values": ["alpha", "beta"],
            "expected_checksum": "0".repeat(64),
        }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("stale edit"), "{err}");

    // A new order is a change: written, stamped and without the key.
    let receipt = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "same", "operation": "set_frontmatter",
            "key": "tags", "values": ["beta", "alpha"],
        }),
    )
    .await
    .unwrap();
    assert!(receipt.get("unchanged").is_none(), "{receipt}");
    assert_ne!(stored, std::fs::read_to_string(&path).unwrap());
    assert_ne!(checksum, checksum_of(peer, "eng", "same").await);

    // An older file in the indented 0.25.1 style with an equal list is left
    // alone too.
    let legacy = plant(&h, "eng", "legacy", "status: stable\n").await;
    let planted = std::fs::read_to_string(&legacy).unwrap();
    let receipt = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "legacy", "operation": "set_frontmatter",
            "key": "tags", "values": ["eng"],
        }),
    )
    .await
    .unwrap();
    assert_eq!(receipt["unchanged"], json!(true), "{receipt}");
    assert_eq!(planted, std::fs::read_to_string(&legacy).unwrap());
}

/// set_frontmatter flips a status by field assignment rather than text
/// substitution, so it lands whichever spelling the file carries: the current
/// `stable` a write produces and the legacy `current` an older file holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_set_frontmatter_flips_either_status_spelling() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Fresh", "content": "A rule." }),
    )
    .await
    .unwrap();
    let legacy = plant(&h, "eng", "legacy", "status: current\n").await;

    for slug in ["fresh", "legacy"] {
        call(
            peer,
            "edit_engram",
            json!({
                "domain": "eng",
                "identifier": slug,
                "operation": "set_frontmatter",
                "key": "status",
                "value": "superseded",
            }),
        )
        .await
        .unwrap();
    }

    let fresh_text = std::fs::read_to_string(h.root.join("eng/fresh.md")).unwrap();
    assert!(fresh_text.contains("status: superseded"), "{fresh_text}");
    assert!(!fresh_text.contains("status: stable"), "{fresh_text}");
    let legacy_text = std::fs::read_to_string(&legacy).unwrap();
    assert!(legacy_text.contains("status: superseded"), "{legacy_text}");
    assert!(!legacy_text.contains("status: current"), "{legacy_text}");
    // Exactly one status line either way: an assignment never appends a second.
    assert_eq!(legacy_text.matches("status:").count(), 1, "{legacy_text}");

    // The file still parses and the index carries the new status, so a read
    // (which resolves through the store) reports it.
    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "legacy" }),
    )
    .await
    .unwrap();
    assert_eq!(out["status"], json!("superseded"), "{out}");
    assert_eq!(
        out["frontmatter"]["status"],
        json!("superseded"),
        "the edited file must re-parse: {out}"
    );
}

/// A valid_to is set as a plain date and cleared by omitting the value, which
/// is how a bound that should never have been set is removed - absence is what
/// expresses valid forever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_set_frontmatter_sets_then_clears_a_valid_to() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Windowed", "content": "A rule." }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/windowed.md");

    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "windowed",
            "operation": "set_frontmatter",
            "key": "valid_to",
            "value": "2026-09-30",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("valid_to: 2026-09-30"), "{text}");
    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "windowed" }),
    )
    .await
    .unwrap();
    assert_eq!(out["frontmatter"]["valid_to"], json!("2026-09-30"), "{out}");

    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "windowed",
            "operation": "set_frontmatter",
            "key": "valid_to",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("valid_to"), "the bound must be gone: {text}");
    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "windowed" }),
    )
    .await
    .unwrap();
    assert_eq!(out["frontmatter"]["valid_to"], Value::Null, "{out}");
}

/// status is required (verify rule T001), so it is the one settable key a
/// missing value must not remove.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_set_frontmatter_refuses_to_remove_status() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Statused", "content": "A rule." }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/statused.md");
    let before = std::fs::read_to_string(&path).unwrap();

    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "statused",
            "operation": "set_frontmatter",
            "key": "status",
        }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("status cannot be removed"), "{err}");
    assert_eq!(
        before,
        std::fs::read_to_string(&path).unwrap(),
        "the file must be unchanged after a refused edit"
    );
}

/// tags is set as a whole list over MCP: the new tag lands in the file as a
/// block list, folded to the canonical spelling, and the reindex after the
/// write makes it searchable and lists it in the vocabulary. The edit is
/// guarded by expected_checksum like every other edit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_frontmatter_values_adds_a_tag_that_search_and_vocabulary_see() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Retry Rule", "tags": ["retries"], "content": "A rule." }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/retry-rule.md");
    let read = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "retry-rule" }),
    )
    .await
    .unwrap();
    let checksum = read["checksum"].as_str().unwrap().to_string();

    // A stale checksum is refused and the file stays as it was.
    let before = std::fs::read_to_string(&path).unwrap();
    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "retry-rule", "operation": "set_frontmatter",
            "key": "tags", "values": ["retries", "backoff"],
            "expected_checksum": "0".repeat(64),
        }),
    )
    .await
    .unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(before, std::fs::read_to_string(&path).unwrap());

    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "retry-rule", "operation": "set_frontmatter",
            "key": "tags", "values": ["retries", "Network Policy"],
            "expected_checksum": checksum,
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("tags:\n- retries\n- network-policy\n"),
        "{text}"
    );

    let hits = call(
        peer,
        "search_engrams",
        json!({ "domains": ["eng"], "tags": ["network-policy"] }),
    )
    .await
    .unwrap();
    assert_eq!(hits["total"], 1, "the new tag is searchable: {hits}");
    let vocab = call(peer, "vocabulary", json!({ "domain": "eng" }))
        .await
        .unwrap();
    assert!(
        vocab.to_string().contains("network-policy"),
        "the vocabulary lists the new tag: {vocab}"
    );

    // value on tags points at values and writes nothing.
    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "retry-rule", "operation": "set_frontmatter",
            "key": "tags", "value": "backoff",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("tags is a list: pass the whole new list as values"),
        "{err}"
    );
    assert_eq!(text, std::fs::read_to_string(&path).unwrap());
}

/// sources is set as a whole list over MCP, guarded by expected_checksum: a
/// location is added and another dropped, and $contains finds the engram by
/// the new location and no longer by the dropped one. An entry the index
/// cannot hold, a value instead of values and a bare string for values are
/// refused, and none of them writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_frontmatter_sources_adds_and_drops_a_location_that_contains_sees() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng", "title": "Page One", "content": "Page one text.",
            "metadata": { "sources": [
                "https://github.com/acme/api/blob/main/src/a.rs",
                "https://github.com/acme/api/blob/main/src/old.rs",
            ] },
        }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/page-one.md");
    let total = |filter: Value| {
        let peer = peer.clone();
        async move {
            let out = call(
                &peer,
                "search_engrams",
                json!({ "domains": ["eng"], "metadata_filters": { "sources": filter } }),
            )
            .await
            .unwrap();
            out["total"].clone()
        }
    };
    assert_eq!(
        total(json!({ "$contains": "https://github.com/acme/api/blob/main/src/old.rs" })).await,
        json!(1)
    );

    // A stale checksum is refused and the file stays as it was.
    let before = std::fs::read_to_string(&path).unwrap();
    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "page-one", "operation": "set_frontmatter",
            "key": "sources",
            "values": ["https://github.com/acme/api/blob/main/src/a.rs"],
            "expected_checksum": "0".repeat(64),
        }),
    )
    .await
    .unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(before, std::fs::read_to_string(&path).unwrap());

    let read = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "page-one" }),
    )
    .await
    .unwrap();
    let checksum = read["checksum"].as_str().unwrap().to_string();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "page-one", "operation": "set_frontmatter",
            "key": "sources",
            "values": [
                "https://github.com/acme/api/blob/main/src/a.rs",
                "  https://github.com/acme/api/blob/main/src/new.rs  ",
                "https://github.com/acme/api/blob/main/src/a.rs",
                "https://example.com/straße?a=1,2#x",
            ],
            "expected_checksum": checksum,
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(
            "sources:\n- https://github.com/acme/api/blob/main/src/a.rs\n- https://github.com/acme/api/blob/main/src/new.rs\n- https://example.com/straße?a=1,2#x\n"
        ),
        "{text}"
    );
    assert_eq!(
        total(json!({ "$contains": "https://example.com/straße?a=1,2#x" })).await,
        json!(1),
        "a location with a comma, a query, a fragment and non-ASCII text is found as spelled"
    );
    assert_eq!(
        total(json!({ "$contains": "https://github.com/acme/api/blob/main/src/new.rs" })).await,
        json!(1),
        "the new location is found"
    );
    assert_eq!(
        total(json!({ "$contains": "https://github.com/acme/api/blob/main/src/old.rs" })).await,
        json!(0),
        "the dropped location is not"
    );
    assert_eq!(
        total(json!({ "$contains_any": [
            "https://github.com/acme/api/blob/main/src/old.rs",
            "https://github.com/acme/api/blob/main/src/new.rs",
        ] }))
        .await,
        json!(1)
    );

    // An entry the index cannot hold is refused by its position; nothing
    // is written.
    let long = format!("https://example.com/{}", "a".repeat(1100));
    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "page-one", "operation": "set_frontmatter",
            "key": "sources", "values": ["https://example.com/ok", long],
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains(
            "sources element 2 is too long for the metadata index, so a $contains filter could not find it"
        ),
        "{err}"
    );
    assert_eq!(text, std::fs::read_to_string(&path).unwrap());

    // value on sources points at values and writes nothing.
    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "page-one", "operation": "set_frontmatter",
            "key": "sources", "value": "https://example.com/ok",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("sources is a list: pass the whole new list as values"),
        "{err}"
    );
    assert_eq!(text, std::fs::read_to_string(&path).unwrap());

    // values as one bare string is a parameter error, never a write. It
    // comes back as a tool-level refusal, not a protocol error.
    let refused = call_result(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "page-one", "operation": "set_frontmatter",
            "key": "sources", "values": "https://example.com/ok",
        }),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    let err = result_text(&refused);
    assert!(err.contains("expected a sequence"), "{err}");
    assert_eq!(text, std::fs::read_to_string(&path).unwrap());

    // An empty list removes the key, and the engram is found by nothing.
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "page-one", "operation": "set_frontmatter",
            "key": "sources", "values": [],
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("sources"), "{text}");
    assert_eq!(
        total(json!({ "$contains": "https://github.com/acme/api/blob/main/src/a.rs" })).await,
        json!(0)
    );
}

/// write_engram keeps taking sources in metadata, a long element included,
/// and validate keeps naming it as E011 by its position (spec C-1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_engram_keeps_a_long_sources_element_and_validate_names_it() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng", "title": "Long Source", "content": "Text.",
            "metadata": { "sources": [
                "https://example.com/ok",
                format!("https://example.com/{}", "a".repeat(1100)),
            ] },
        }),
    )
    .await
    .unwrap();
    let report = call(
        peer,
        "validate_engrams",
        json!({ "domain": "eng", "identifier": "long-source" }),
    )
    .await
    .unwrap();
    let e011: Vec<&Value> = report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "E011")
        .collect();
    assert_eq!(e011.len(), 1, "{report}");
    assert!(
        e011[0]["message"]
            .as_str()
            .unwrap()
            .contains("frontmatter key `sources` element 2 is over 1024 bytes"),
        "{report}"
    );
}

/// In a domain that reviews changes, set_frontmatter on sources becomes the
/// caller's draft: the folder keeps what the team reviewed, the caller's own
/// read shows the new list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_review_mode_set_frontmatter_sources_is_a_draft() {
    const PAGE: &str = "---\ntype: engram\ntitle: Page\npermalink: page\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-01-01\nsources:\n  - https://example.com/a\n---\n\n# Page\n\nBody.\n";
    let h = Harness::build_tweaked(&["eng"], false, true, |cfg, root| {
        cfg.domains.get_mut("eng").unwrap().review = Some(ReviewMode::Overlay);
        std::fs::write(root.join("eng/page.md"), PAGE).unwrap();
    })
    .await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    // A stale checksum is refused even when the edit would change nothing.
    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "page", "operation": "set_frontmatter",
            "key": "sources", "values": ["https://example.com/a"],
            "expected_checksum": "0".repeat(64),
        }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("stale edit"), "{err}");
    // The list the page already holds, spelled the 0.25.1 way on disk: no
    // draft is written, so the caller's read is still the reviewed page.
    let out = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "page", "operation": "set_frontmatter",
            "key": "sources", "values": ["https://example.com/a"],
        }),
    )
    .await
    .unwrap();
    assert_eq!(out["unchanged"], true, "{out}");
    let read = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "page" }),
    )
    .await
    .unwrap();
    assert_eq!(read["markdown"], PAGE, "no draft: {read}");
    let out = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng", "identifier": "page", "operation": "set_frontmatter",
            "key": "sources", "values": ["https://example.com/a", "https://example.com/b"],
        }),
    )
    .await
    .unwrap();
    assert_eq!(out["draft"], true, "{out}");
    assert!(out.get("unchanged").is_none(), "{out}");
    assert_eq!(
        std::fs::read_to_string(h.root.join("eng/page.md")).unwrap(),
        PAGE,
        "the folder does not move"
    );
    let read = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "page" }),
    )
    .await
    .unwrap();
    assert!(
        read["markdown"]
            .as_str()
            .unwrap()
            .contains("sources:\n- https://example.com/a\n- https://example.com/b\n"),
        "{read}"
    );
}

/// edit_engram's copy and its values parameter name sources as a list key
/// beside tags, so an ingesting agent finds the verb (spec C-1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_sources_as_a_list() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_all_tools().await.unwrap();
    let edit = tools
        .iter()
        .find(|t| t.name == "edit_engram")
        .expect("edit_engram listed");
    let description = edit.description.as_deref().unwrap_or("");
    for needle in [
        "sources takes values too",
        "(resource, source_version, sources)",
    ] {
        assert!(description.contains(needle), "{needle}: {description}");
    }
    let schema = serde_json::to_value(&edit.input_schema).unwrap();
    for field in ["key", "values"] {
        let doc = schema["properties"][field]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(doc.contains("sources"), "{field}: {doc}");
    }
}

/// The edit_engram schema advertises values as a list of strings, so a client
/// can send a tag list without guessing its shape.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_schema_exposes_values_as_a_string_list() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_all_tools().await.unwrap();
    let edit = tools
        .iter()
        .find(|t| t.name == "edit_engram")
        .expect("edit_engram listed");
    let schema = serde_json::to_value(&edit.input_schema).unwrap();
    let values = &schema["properties"]["values"];
    assert_eq!(values["type"], json!("array"), "{values}");
    assert_eq!(values["items"]["type"], json!("string"), "{values}");
    let doc = values["description"].as_str().unwrap_or_default();
    assert!(doc.contains("tags"), "{doc}");
    assert!(doc.contains("sources"), "{doc}");
}

/// The keyset is a safe list: identity and provenance keys are refused by
/// name, and the error states what is settable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_set_frontmatter_refuses_a_key_outside_the_safe_set() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Identity", "content": "A rule." }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/identity.md");
    let before = std::fs::read_to_string(&path).unwrap();

    for key in ["permalink", "title", "type", "recorded_at", "generated"] {
        let err = call(
            peer,
            "edit_engram",
            json!({
                "domain": "eng",
                "identifier": "identity",
                "operation": "set_frontmatter",
                "key": key,
                "value": "whatever",
            }),
        )
        .await
        .unwrap_err();
        assert!(
            err.contains(&format!("cannot set '{key}'")) && err.contains("status, valid_from"),
            "unexpected error for {key}: {err}"
        );
    }
    assert_eq!(
        before,
        std::fs::read_to_string(&path).unwrap(),
        "the file must be unchanged after a refused edit"
    );

    // A missing key names the same set rather than guessing one.
    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "identity",
            "operation": "set_frontmatter",
            "value": "stable",
        }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("set_frontmatter requires key"), "{err}");
}

/// Provenance is writable after the fact: a re-ingest moves an engram's
/// resource to the new commit and a record's source_version with it (#105).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_frontmatter_writes_and_clears_resource_and_source_version() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Retry Doc", "content": "- [fact] a\n- [fact] b\n- [fact] c" }),
    )
    .await
    .unwrap();

    let url = "https://github.com/acme/api/blob/0a1b2c3d/docs/retry: notes.md#L10";
    for (key, value) in [("resource", url), ("source_version", "0a1b2c3d")] {
        call(
            peer,
            "edit_engram",
            json!({ "domain": "eng", "identifier": "retry-doc", "operation": "set_frontmatter", "key": key, "value": value }),
        )
        .await
        .unwrap_or_else(|e| panic!("{key}: {e}"));
    }
    let read = call(
        peer,
        "read_engram",
        json!({ "identifier": "retry-doc", "domain": "eng" }),
    )
    .await
    .unwrap();
    assert_eq!(read["frontmatter"]["resource"], json!(url));
    let text = std::fs::read_to_string(h.root.join("eng/retry-doc.md")).unwrap();
    let parsed = crystalline_core::parse_engram(&text).unwrap();
    assert_eq!(parsed.frontmatter.resource.as_deref(), Some(url));
    assert_eq!(
        parsed
            .frontmatter
            .extra
            .get("source_version")
            .and_then(|v| v.as_str()),
        Some("0a1b2c3d")
    );

    // An omitted value removes the key, like the date keys.
    call(
        peer,
        "edit_engram",
        json!({ "domain": "eng", "identifier": "retry-doc", "operation": "set_frontmatter", "key": "resource" }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(h.root.join("eng/retry-doc.md")).unwrap();
    assert!(!text.contains("resource:"), "{text}");
}

/// edit_engram's copy names the provenance keys set_frontmatter accepts, so an
/// agent reconciling an ingested engram finds the verb.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_settable_provenance() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let edit = tools
        .tools
        .iter()
        .find(|t| t.name == "edit_engram")
        .expect("edit_engram tool present");
    let description = edit.description.as_deref().unwrap_or("");
    assert!(
        description.contains("source_date, resource, source_version, salience"),
        "edit_engram lists the provenance keys: {description}"
    );
}

/// evolve_engrams' copy names V111 and the verb that repairs it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_v111() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let evolve = tools
        .tools
        .iter()
        .find(|t| t.name == "evolve_engrams")
        .expect("evolve_engrams tool present");
    let description = evolve.description.as_deref().unwrap_or("");
    assert!(
        description.contains("V111"),
        "evolve_engrams names V111: {description}"
    );
    assert!(
        description.contains("set_frontmatter key resource"),
        "evolve_engrams names the repair: {description}"
    );
}

/// A date key goes through the temporal write contract, so a timestamp is
/// rejected with the standard message and a sentinel bound is dropped rather
/// than written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_set_frontmatter_enforces_the_date_contract() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Dated", "content": "A rule." }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/dated.md");
    let before = std::fs::read_to_string(&path).unwrap();

    let err = call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "dated",
            "operation": "set_frontmatter",
            "key": "valid_to",
            "value": "2026-07-15T10:30:00Z",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains(
            "valid_to must be a plain ISO date (YYYY-MM-DD), got '2026-07-15T10:30:00Z'; temporal fields are day-granular"
        ),
        "unexpected error: {err}"
    );
    assert_eq!(
        before,
        std::fs::read_to_string(&path).unwrap(),
        "the file must be unchanged after a rejected edit"
    );

    // A sentinel far-future bound is dropped, matching write_engram: absence is
    // how open-ended validity is expressed.
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "dated",
            "operation": "set_frontmatter",
            "key": "valid_to",
            "value": "9999-12-31",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("valid_to"), "{text}");
    assert!(!text.contains("9999"), "{text}");
}

/// Setting stale_after on a file that still carries the legacy `review_after`
/// spelling migrates that one line in place rather than leaving two bounds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_set_frontmatter_migrates_a_legacy_review_after() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let path = plant(
        &h,
        "eng",
        "reviewed",
        "status: current\nreview_after: 2026-08-01\n",
    )
    .await;

    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "reviewed",
            "operation": "set_frontmatter",
            "key": "stale_after",
            "value": "2027-01-15",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("stale_after: 2027-01-15"), "{text}");
    assert!(
        !text.contains("review_after"),
        "the legacy line must be migrated, not duplicated: {text}"
    );

    // Clearing the bound removes it whichever spelling the file used.
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "reviewed",
            "operation": "set_frontmatter",
            "key": "stale_after",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("stale_after"), "{text}");
}

/// verified stamps an OKF `{ by, at }` entry that re-parses: with no value it
/// names the caller, with a value it names the actor given, and a second stamp
/// by the same actor refreshes the entry instead of adding a line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_set_frontmatter_stamps_a_verification() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Checked", "content": "A rule." }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/checked.md");

    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "checked",
            "operation": "set_frontmatter",
            "key": "verified",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("verified: { by: "), "{text}");
    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "checked" }),
    )
    .await
    .unwrap();
    let entries = out["frontmatter"]["verified"].as_array().unwrap().clone();
    assert_eq!(entries.len(), 1, "{out}");
    // With no value the verifier is the same resolved identity the write path
    // records as the editor, and the instant is real.
    assert_eq!(
        entries[0]["by"], out["frontmatter"]["generated"]["by"],
        "the stamp must carry the caller's own identity: {out}"
    );
    assert!(entries[0]["at"].as_str().unwrap().contains('T'), "{out}");

    // A named actor is recorded as given, alongside the first.
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "checked",
            "operation": "set_frontmatter",
            "key": "verified",
            "value": "human:jordi",
        }),
    )
    .await
    .unwrap();
    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "checked" }),
    )
    .await
    .unwrap();
    let entries = out["frontmatter"]["verified"].as_array().unwrap().clone();
    assert_eq!(entries.len(), 2, "both actors are kept: {out}");
    assert_eq!(entries[1]["by"], json!("human:jordi"), "{out}");

    // The same actor again refreshes its own entry rather than appending one.
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "checked",
            "operation": "set_frontmatter",
            "key": "verified",
            "value": "human:jordi",
        }),
    )
    .await
    .unwrap();
    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "checked" }),
    )
    .await
    .unwrap();
    let entries = out["frontmatter"]["verified"].as_array().unwrap().clone();
    assert_eq!(entries.len(), 2, "{out}");
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("verified:").count(), 1, "{text}");
}

/// salience is a number from 0 to 10 in the metadata: the range is validated,
/// a non-numeric value is refused and the value lands as a YAML number.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_set_frontmatter_validates_the_salience_range() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Salient", "content": "A rule." }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/salient.md");

    for bad in ["high", "11", "-1"] {
        let err = call(
            peer,
            "edit_engram",
            json!({
                "domain": "eng",
                "identifier": "salient",
                "operation": "set_frontmatter",
                "key": "salience",
                "value": bad,
            }),
        )
        .await
        .unwrap_err();
        assert!(
            err.contains("salience must be a number from 0 to 10"),
            "unexpected error for {bad}: {err}"
        );
    }

    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "salient",
            "operation": "set_frontmatter",
            "key": "salience",
            "value": "8",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("salience: 8"),
        "salience must stay a number: {text}"
    );
    let out = call(
        peer,
        "read_engram",
        json!({ "domain": "eng", "identifier": "salient" }),
    )
    .await
    .unwrap();
    assert_eq!(out["frontmatter"]["extra"]["salience"], json!(8), "{out}");

    // Omitting the value clears it again.
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "salient",
            "operation": "set_frontmatter",
            "key": "salience",
        }),
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("salience"), "{text}");
}

/// The fix cell an evolve finding carries is a `key=value` pair, so a lifecycle
/// fix is one call with that pair split across key and value, and the edit
/// leaves a file that re-parses and an index that agrees with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_set_frontmatter_round_trips_into_the_index() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Old Pipeline", "content": "How deploys used to run." }),
    )
    .await
    .unwrap();

    // "set_frontmatter status=superseded", the way a queue row states it.
    let (key, value) = "status=superseded".split_once('=').unwrap();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "old-pipeline",
            "operation": "set_frontmatter",
            "key": key,
            "value": value,
        }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/old-pipeline.md")).unwrap();
    let engram = crystalline_core::parse_engram(&text).unwrap();
    assert_eq!(engram.frontmatter.status.as_deref(), Some("superseded"));
    // The provenance block is refreshed like any other edit.
    assert!(engram.frontmatter.generated.is_some(), "{text}");

    // The index agrees: a status-filtered search finds it under the new value.
    let out = call(
        peer,
        "search_engrams",
        json!({ "domains": ["eng"], "status": "superseded" }),
    )
    .await
    .unwrap();
    let hits = out["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{out}");
    assert_eq!(hits[0]["permalink"], json!("old-pipeline"), "{out}");
}

/// validate_engrams runs the temporal checks: a date field written straight to
/// disk with a time-of-day component is reported as a T003 issue.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_engrams_flags_a_malformed_date_as_t003() {
    let h = Harness::new(&["eng"]).await;
    let md = "---\ntype: note\ntitle: Bad Date\npermalink: bad-date\ntags:\n  - eng\nstatus: current\nrecorded_at: 2026-01-01\nvalid_from: 2026-07-15T10:30:00Z\n---\n\n# Bad Date\n";
    std::fs::write(h.root.join("eng/bad-date.md"), md).unwrap();
    h.engine.sync(None).await.unwrap();

    let (client, _server) = h.connect().await;
    let out = call(
        client.peer(),
        "validate_engrams",
        json!({ "domain": "eng" }),
    )
    .await
    .unwrap();
    let issues = out["issues"].as_array().unwrap();
    assert!(
        issues.iter().any(|i| i["kind"] == json!("T003")),
        "a T003 issue must be present: {issues:?}"
    );
}

/// The locked MCP tool annotation table: one row per tool, each a tuple of
/// (name, title, read_only_hint, destructive_hint, idempotent_hint,
/// open_world_hint). A hint of `None` means the attribute is deliberately
/// absent from the wire (destructive and idempotent are omitted on the read
/// tools, where they are meaningless per the MCP spec). This is the source of
/// truth the tests below lock the router against.
type AnnotationRow = (
    &'static str,
    &'static str,
    Option<bool>,
    Option<bool>,
    Option<bool>,
    Option<bool>,
);

const EXPECTED_ANNOTATIONS: [AnnotationRow; 27] = [
    (
        "write_engram",
        "Capture engram",
        Some(false),
        Some(false),
        Some(false),
        Some(false),
    ),
    (
        "read_engram",
        "Read engram",
        Some(true),
        None,
        None,
        Some(false),
    ),
    (
        "edit_engram",
        "Edit engram",
        Some(false),
        Some(true),
        Some(false),
        Some(false),
    ),
    (
        "move_engram",
        "Move engram",
        Some(false),
        Some(true),
        Some(false),
        Some(false),
    ),
    (
        "split_engram",
        "Split engram",
        Some(false),
        Some(true),
        Some(false),
        Some(false),
    ),
    (
        "delete_engram",
        "Delete engram",
        Some(false),
        Some(true),
        Some(true),
        Some(false),
    ),
    (
        "search_engrams",
        "Search engrams",
        Some(true),
        None,
        None,
        Some(false),
    ),
    (
        "build_context",
        "Build context",
        Some(true),
        None,
        None,
        Some(false),
    ),
    (
        "recent_activity",
        "Recent activity",
        Some(true),
        None,
        None,
        Some(false),
    ),
    (
        "list_domains",
        "List domains",
        Some(true),
        None,
        None,
        Some(false),
    ),
    (
        "browse_domain",
        "Browse domain",
        Some(true),
        None,
        None,
        Some(false),
    ),
    (
        "validate_engrams",
        "Validate engrams",
        Some(true),
        None,
        None,
        Some(false),
    ),
    (
        "infer_schema",
        "Infer schema",
        Some(true),
        None,
        None,
        Some(false),
    ),
    (
        "vocabulary",
        "Vocabulary in use",
        Some(true),
        None,
        None,
        Some(false),
    ),
    // The one read tool that states idempotent explicitly: a sweep over an
    // unchanged archive returns the same queue, which is what makes "re-run the
    // same scope to confirm it shrank" a meaningful instruction.
    (
        "evolve_engrams",
        "Evolve engrams",
        Some(true),
        None,
        Some(true),
        Some(false),
    ),
    (
        "reflect",
        "Reflect",
        Some(true),
        None,
        Some(true),
        Some(false),
    ),
    (
        "read_reflection",
        "Read reflection",
        Some(true),
        None,
        Some(true),
        Some(false),
    ),
    (
        "write_reflection",
        "Write reflection",
        Some(false),
        Some(true),
        Some(false),
        Some(false),
    ),
    (
        "discuss",
        "Discuss",
        Some(false),
        Some(false),
        Some(false),
        Some(false),
    ),
    (
        "configure",
        "Configure Crystalline",
        Some(false),
        Some(true),
        Some(false),
        Some(true),
    ),
    (
        "add_domain",
        "Add domain",
        Some(false),
        Some(false),
        Some(false),
        Some(true),
    ),
    // Destructive where `add_domain` is not: this ends a domain rather than
    // creating one. Idempotent, because a second call on a name that is already
    // gone is the ordinary unregistered-domain answer and changes nothing.
    // Closed-world: unregistering a team domain never touches its repository.
    (
        "remove_domain",
        "Remove domain",
        Some(false),
        Some(true),
        Some(true),
        Some(false),
    ),
    (
        "share_changes",
        "Share changes",
        Some(false),
        Some(false),
        Some(false),
        Some(true),
    ),
    (
        "update_domain",
        "Update domain",
        Some(false),
        Some(false),
        Some(true),
        Some(true),
    ),
    (
        "origin_status",
        "Origin status",
        Some(true),
        None,
        None,
        Some(true),
    ),
    (
        "resolve_conflict",
        "Resolve conflict",
        Some(false),
        Some(true),
        Some(false),
        Some(false),
    ),
    (
        "discard_changes",
        "Discard changes",
        Some(false),
        Some(true),
        Some(true),
        Some(false),
    ),
];

/// A GitHub-enabled server with no domains, built solely to inspect the tool
/// surface and its annotations. Read-write makes every tool visible through
/// `get_tool`; read-only narrows it to the read tools plus `update_domain` and
/// `origin_status`. The 27 rows below are every tool except `skills` and
/// `provision`, which carry their own dedicated tests.
async fn annotation_server(read_only: bool) -> McpServer {
    let cfg = GlobalConfig {
        github: Some(GitHubConfig {
            enabled: Some(true),
            ..GitHubConfig::default()
        }),
        ..GlobalConfig::default()
    };
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(
        Engine::new(Arc::new(StoreLock::new(store)), cfg, None, None).with_read_only(read_only),
    );
    McpServer::new(engine)
}

/// A headless run counts every tool outside `HEADLESS_READ_TOOLS` as a
/// write, so each tool in that list must really only read: it is a real
/// tool and advertises the read-only hint (`skills` serves the skill text
/// and carries no annotations).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_headless_read_tools_only_read() {
    use rmcp::ServerHandler;

    let server = annotation_server(false).await;
    for name in crystalline_core::automation::HEADLESS_READ_TOOLS {
        let tool = server
            .get_tool(name)
            .unwrap_or_else(|| panic!("{name} is a tool"));
        if *name == "skills" {
            continue;
        }
        let read_only = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
        assert_eq!(read_only, Some(true), "{name} only reads");
    }
}

/// Every tool advertises exactly the title and the four annotation hints from
/// the locked table, and never the annotation-level title (only the top-level
/// `Tool.title`). The engine is read-write, so every row is visible.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_annotations_match_the_locked_table() {
    use rmcp::ServerHandler;

    let server = annotation_server(false).await;
    for (name, title, read_only, destructive, idempotent, open_world) in EXPECTED_ANNOTATIONS {
        let tool = server
            .get_tool(name)
            .unwrap_or_else(|| panic!("tool {name} must be visible"));
        assert_eq!(tool.title.as_deref(), Some(title), "{name} title");
        let ann = tool
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("{name} must carry annotations"));
        assert_eq!(ann.read_only_hint, read_only, "{name} read_only_hint");
        assert_eq!(ann.destructive_hint, destructive, "{name} destructive_hint");
        assert_eq!(ann.idempotent_hint, idempotent, "{name} idempotent_hint");
        assert_eq!(ann.open_world_hint, open_world, "{name} open_world_hint");
        assert_eq!(ann.title, None, "{name} annotations.title must stay unset");
    }
}

/// Two invariants tie the advisory hints back to the runtime gating. First,
/// every write-gated tool advertises read_only_hint == Some(false). Second,
/// every tool still visible in read-only mode is a read tool (read_only_hint ==
/// Some(true)) or exactly `update_domain`, the documented derived-truth
/// exemption that a pull shares with sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn annotation_hints_line_up_with_the_gating() {
    use rmcp::ServerHandler;

    // The write-gated tools (the WRITE_TOOLS carrying a row here, plus the three
    // collaboration tools hidden in read-only mode) must each disclaim
    // read-only.
    let rw = annotation_server(false).await;
    for name in [
        "write_engram",
        "edit_engram",
        "move_engram",
        "split_engram",
        "delete_engram",
        "add_domain",
        "remove_domain",
        "configure",
        "share_changes",
        "resolve_conflict",
        // The two Reflection writers, hidden read-only beside `reflect`.
        "write_reflection",
        "discuss",
    ] {
        let tool = rw
            .get_tool(name)
            .unwrap_or_else(|| panic!("tool {name} must be visible"));
        let read_only_hint = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
        assert_eq!(
            read_only_hint,
            Some(false),
            "{name} is write-gated so it must not advertise read-only"
        );
    }

    // Everything still visible on a read-only server is a read tool or exactly
    // update_domain.
    let ro = annotation_server(true).await;
    for (name, ..) in EXPECTED_ANNOTATIONS {
        let Some(tool) = ro.get_tool(name) else {
            continue;
        };
        let read_only_hint = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
        assert!(
            read_only_hint == Some(true) || name == "update_domain",
            "{name} is visible read-only but is neither a read tool nor update_domain"
        );
    }
}

// --- provision: declaration gating -------------------------------------------

/// Overwrites `domain`'s MANIFEST.md under `root` (a `Harness`'s domain root)
/// so it declares a `## Provisioning` section - `Harness::build`'s own
/// template never does, so the gating tests below need this to flip a domain
/// from undeclared to declared.
fn declare_provisioning(root: &std::path::Path, domain: &str) {
    std::fs::write(
        root.join(domain).join("MANIFEST.md"),
        format!(
            "---\ntype: manifest\ntitle: {domain}\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n\
             # {domain}\n\n\
             ## Scope\n\n- Everything about {domain}\n\n\
             ## When to Use\n\n- Route here for {domain} questions\n\n\
             ## Provisioning\n\n- skills: skills\n"
        ),
    )
    .unwrap();
}

/// A domain with no `Provisioning` section still gets the tool listed - the
/// declaration can be created by `add_domain` or `update_domain` on this very
/// connection, so it cannot gate a listing (SEP-2567). It gates the mutating
/// actions instead, where the refusal can say what is missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_is_listed_when_no_domain_declares_and_refuses_the_mutations() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let tools = peer.list_tools(Default::default()).await.unwrap();
    assert!(
        tools.tools.iter().any(|t| t.name == "provision"),
        "provision is listed whether or not anything declares: {:?}",
        tools.tools.iter().map(|t| &t.name).collect::<Vec<_>>()
    );

    for (action, args) in [
        ("allow", json!({ "action": "allow", "domain": "eng" })),
        ("deny", json!({ "action": "deny", "domain": "eng" })),
        (
            "take",
            json!({ "action": "take", "domain": "eng", "artifacts": ["skills/tide-tables"] }),
        ),
        (
            "skip",
            json!({ "action": "skip", "domain": "eng", "artifacts": ["skills/tide-tables"] }),
        ),
        ("apply", json!({ "action": "apply" })),
    ] {
        let result = call_result(peer, "provision", args).await;
        assert_eq!(
            result.is_error,
            Some(true),
            "provision {action} must refuse while nothing declares"
        );
        let text = result_text(&result);
        assert!(
            text.contains("## Provisioning"),
            "provision {action}'s refusal must name what is missing: {text}"
        );
        // A stdio session is the machine owner, so the instance-admin gate the
        // three mutating actions carry over HTTP never fires here: whoever runs
        // this process already has the config file and the harnesses on disk.
        assert!(
            !text.contains("instance admin"),
            "provision {action} is never role gated over stdio: {text}"
        );
    }
}

/// `take` and `skip` name a domain and at least one artifact; without either
/// the call is an invalid-params error that says so, before anything else is
/// asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_take_and_skip_need_a_domain_and_artifacts() {
    let h = Harness::new(&["eng"]).await;
    declare_provisioning(&h.root, "eng");
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    for action in ["take", "skip"] {
        for args in [
            json!({ "action": action }),
            json!({ "action": action, "domain": "eng" }),
            json!({ "action": action, "domain": "eng", "artifacts": [] }),
            json!({ "action": action, "artifacts": ["skills/tide-tables"] }),
        ] {
            let err = call(peer, "provision", args.clone()).await.unwrap_err();
            assert!(
                err.contains(&format!("provision {action} requires domain and artifacts")),
                "{args}: {err}"
            );
        }
    }
    let err = call(peer, "provision", json!({ "action": "pick" }))
        .await
        .unwrap_err();
    assert!(
        err.contains("status, allow, deny, take, skip or apply"),
        "{err}"
    );
}

/// Once a domain's MANIFEST declares a `Provisioning` section, the tool shows
/// up in both `list_tools` and `get_tool`, the two enforcement points.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_tool_visible_once_a_domain_declares() {
    use rmcp::ServerHandler;

    let h = Harness::new(&["harbor"]).await;
    declare_provisioning(&h.root, "harbor");

    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    assert!(
        tools.tools.iter().any(|t| t.name == "provision"),
        "provision must be visible once harbor declares: {:?}",
        tools.tools.iter().map(|t| &t.name).collect::<Vec<_>>()
    );

    let server = McpServer::new(h.engine.clone());
    let tool = server
        .get_tool("provision")
        .expect("get_tool must agree with list_tools");

    // The annotations `EXPECTED_ANNOTATIONS` does not carry a row for:
    // destructive because
    // deny removes installed artifacts, idempotent because re-running any
    // action reconciles to the same state, closed-world because everything
    // happens on this machine.
    assert_eq!(tool.title.as_deref(), Some("Provision harness artifacts"));
    let ann = tool.annotations.as_ref().expect("annotations present");
    assert_eq!(ann.read_only_hint, Some(false));
    assert_eq!(ann.destructive_hint, Some(true));
    assert_eq!(ann.idempotent_hint, Some(true));
    assert_eq!(ann.open_world_hint, Some(false));
}

/// A declared domain still hides `provision` on a read-only instance, at both
/// enforcement points.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_tool_hidden_in_read_only() {
    use rmcp::ServerHandler;

    let h = Harness::new_read_only(&["harbor"]).await;
    declare_provisioning(&h.root, "harbor");

    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    assert!(
        !tools.tools.iter().any(|t| t.name == "provision"),
        "provision must be hidden read-only even though harbor declares: {:?}",
        tools.tools.iter().map(|t| &t.name).collect::<Vec<_>>()
    );

    let server = McpServer::new(h.engine.clone());
    assert!(
        server.get_tool("provision").is_none(),
        "get_tool must agree with list_tools"
    );
}

// --- base-directory redirection ---------------------------------------------
//
// Two families of test here resolve real per-machine paths and must not touch
// the developer's own:
//
// - `Engine::provision` always resolves `install_receipt_path`/`receipt_path`
//   (and a harness's artifact base) from `HOME`/`XDG_STATE_HOME`, even for a
//   bare `status` call - see `crates/service/tests/provision.rs`'s own note,
//   the engine-level sibling of the provision tests below (unix only);
// - the `evolve_engrams` tool records the sweep it just ran into the
//   maintenance state file under the state directory, on every platform.
//
// Both take the same guard, so the redirection one test installs is never
// observed by the other.

/// Serializes every base-directory-mutating test in this binary. A tokio
/// mutex, not `std::sync::Mutex`: the guard below is held across `.await`
/// points in the async tests, which clippy's `await_holding_lock` flags for a
/// std lock (the same reason `tests/provision.rs` uses one).
static SCRATCH_ENV_LOCK: Mutex<()> = Mutex::const_new(());

/// The variables both platform base-directory strategies read: the XDG pair on
/// unix and macOS, the Windows trio elsewhere (where there is no state
/// directory of its own, so `state_dir` falls back to `APPDATA`). Setting the
/// Windows names on unix is harmless, so one list covers both.
const SCRATCH_ENV_VARS: [&str; 5] = [
    "HOME",
    "XDG_STATE_HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
];

/// Points the base directories at scratch directories for the duration of one
/// test, restoring whatever the surrounding environment had on drop.
struct ScratchEnv {
    previous: Vec<(&'static str, Option<OsString>)>,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

impl ScratchEnv {
    async fn new(home: &Path, state_home: &Path) -> ScratchEnv {
        let guard = SCRATCH_ENV_LOCK.lock().await;
        let previous = SCRATCH_ENV_VARS
            .iter()
            .map(|v| (*v, std::env::var_os(v)))
            .collect();
        // SAFETY: guarded by SCRATCH_ENV_LOCK, restored on drop.
        unsafe {
            std::env::set_var("HOME", home);
            std::env::set_var("XDG_STATE_HOME", state_home);
            std::env::set_var("USERPROFILE", home);
            std::env::set_var("APPDATA", state_home);
            std::env::set_var("LOCALAPPDATA", state_home);
        }
        ScratchEnv {
            previous,
            _guard: guard,
        }
    }
}

impl Drop for ScratchEnv {
    fn drop(&mut self) {
        for (var, value) in &self.previous {
            // SAFETY: guarded by SCRATCH_ENV_LOCK, still held by this value.
            unsafe {
                match value {
                    Some(v) => std::env::set_var(var, v),
                    None => std::env::remove_var(var),
                }
            }
        }
    }
}

/// A harbor-shaped MANIFEST declaring one skill (no mcps - this suite never
/// wants a real harness CLI on `PATH`), mirroring `tests/provision.rs`'s own
/// `write_harbor` fixture.
#[cfg(unix)]
fn write_provision_harbor(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: harbor\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n\
         # harbor\n\n\
         ## Scope\n\n- Coastal navigation knowledge\n\n\
         ## When to Use\n\n- When docking\n\n\
         ## Provisioning\n\n- skills: skills\n",
    )
    .unwrap();
    let skill = dir.join("skills/tide-tables/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        skill,
        "---\nname: tide-tables\n---\n\nReads the harbor's tide tables.\n",
    )
    .unwrap();
}

/// Marks claude-code onboarded in the install receipt this test's isolated
/// `XDG_STATE_HOME` resolves to, so `Engine::provision` finds a harness to
/// reconcile into.
#[cfg(unix)]
fn write_provision_install_receipt(xdg_state_home: &Path) {
    let path = xdg_state_home.join("crystalline").join("installs.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&json!({
            "format": 1,
            "installs": [
                {
                    "harness": "claude-code",
                    "scope": "user",
                    "version": "0.0.0",
                    "parts": { "mcp": true, "hooks": true, "skills": true },
                    "skills": []
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
}

/// `allow` records the decision on the config file this engine owns and
/// reconciles a skill into the isolated `HOME`, then `status` reports the
/// decision back.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_allow_then_status_flow() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let _env = ScratchEnv::new(&home, &xdg_state_home).await;

    let harbor_dir = work.path().join("kb-harbor");
    write_provision_harbor(&harbor_dir);
    write_provision_install_receipt(&xdg_state_home);

    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("harbor".to_string(), DomainEntry::file(harbor_dir));
    // This test asserts on data semantics through the JSON-parsing `call`
    // helper, so pin json the same way `Harness::build` does; provision is a
    // list-shaped tool and defaults to TOON otherwise.
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    let config_path = work.path().join("config.yaml");
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        Some(config_path.clone()),
    ));
    assert!(engine.provisioning_offered(&Scope::Unrestricted).await);

    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let server_engine = engine.clone();
    let server_task =
        tokio::spawn(
            async move { rmcp::serve_server(McpServer::new(server_engine), server_io).await },
        );
    let client = rmcp::serve_client((), client_io).await.unwrap();
    let server = server_task.await.unwrap().unwrap();
    let peer = client.peer();

    let allow = call(
        peer,
        "provision",
        json!({"action": "allow", "domain": "harbor"}),
    )
    .await
    .unwrap();
    let harnesses = allow["harnesses"].as_array().unwrap();
    assert_eq!(harnesses.len(), 1, "{allow}");
    assert_eq!(harnesses[0]["harness"], "claude-code");
    let actions = harnesses[0]["actions"].as_array().unwrap();
    assert!(
        actions.iter().any(|a| a["status"] == "installed"),
        "{allow}"
    );

    // The decision landed on the config file this engine owns, not just in
    // memory.
    let saved: GlobalConfig = crystalline_core::config::load_yaml(&config_path).unwrap();
    assert_eq!(
        saved.domains["harbor"].provision,
        Some(crystalline_core::config::Provision::all())
    );

    // The files actually landed under the isolated HOME.
    assert!(home.join(".claude/skills/tide-tables/SKILL.md").exists());

    let status = call(peer, "provision", json!({"action": "status"}))
        .await
        .unwrap();
    let domains = status["domains"].as_array().unwrap();
    assert_eq!(domains.len(), 1, "{status}");
    assert_eq!(domains[0]["domain"], "harbor");
    assert_eq!(domains[0]["decision"], "allowed");
    assert!(
        status["pending"].as_array().unwrap().is_empty(),
        "harbor is decided, not pending: {status}"
    );

    drop(client);
    drop(server);
}

/// `skip` over MCP records the pick on the config file, removes the artifact
/// from the harness and `status` lists it as off.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_skip_over_mcp_reconciles_and_status_shows_the_artifact_off() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let _env = ScratchEnv::new(&home, &xdg_state_home).await;

    let harbor_dir = work.path().join("kb-harbor");
    write_provision_harbor(&harbor_dir);
    write_provision_install_receipt(&xdg_state_home);

    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("harbor".to_string(), DomainEntry::file(harbor_dir));
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    let config_path = work.path().join("config.yaml");
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        Some(config_path.clone()),
    ));

    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let server_engine = engine.clone();
    let server_task =
        tokio::spawn(
            async move { rmcp::serve_server(McpServer::new(server_engine), server_io).await },
        );
    let client = rmcp::serve_client((), client_io).await.unwrap();
    let server = server_task.await.unwrap().unwrap();
    let peer = client.peer();

    call(
        peer,
        "provision",
        json!({"action": "allow", "domain": "harbor"}),
    )
    .await
    .unwrap();
    assert!(home.join(".claude/skills/tide-tables/SKILL.md").exists());

    let skipped = call(
        peer,
        "provision",
        json!({"action": "skip", "domain": "harbor", "artifacts": ["skills/tide-tables"]}),
    )
    .await
    .unwrap();
    assert_eq!(skipped["decided"]["domain"], "harbor", "{skipped}");
    assert!(!home.join(".claude/skills/tide-tables").exists());

    let saved: GlobalConfig = crystalline_core::config::load_yaml(&config_path).unwrap();
    assert_eq!(
        saved.domains["harbor"].provision,
        Some(crystalline_core::config::Provision::All {
            except: vec!["skills/tide-tables".to_string()],
            also: Vec::new(),
        })
    );

    let status = call(peer, "provision", json!({"action": "status"}))
        .await
        .unwrap();
    let artifacts = status["domains"][0]["artifacts"].as_array().unwrap();
    let tide = artifacts
        .iter()
        .find(|a| a["key"] == "skills/tide-tables")
        .unwrap_or_else(|| panic!("{status}"));
    assert_eq!(tide["on"], json!(false), "{status}");

    drop(client);
    drop(server);
}

/// `provision status` reaches the engine whatever the gates say: with no
/// declaring domain it answers for real (an empty report) rather than
/// refusing, which is how a client learns there is nothing to decide. On a
/// read-only instance the tool is hidden from the listing and `allow` by name
/// still gets the read-only refusal rather than a bare not-found error.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_call_by_name_while_hidden_reaches_engine() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let _env = ScratchEnv::new(&home, &xdg_state_home).await;

    // No declaring domain at all: the tool is listed all the same, and
    // `status` reaches the engine.
    let h = Harness::new(&[]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let tools = peer.list_tools(Default::default()).await.unwrap();
    assert!(
        tools.tools.iter().any(|t| t.name == "provision"),
        "provision is listed with no declaring domain too"
    );

    let status = call(peer, "provision", json!({"action": "status"}))
        .await
        .unwrap();
    assert!(status["domains"].as_array().unwrap().is_empty(), "{status}");
    assert!(
        status["harnesses"].as_array().unwrap().is_empty(),
        "{status}"
    );
    assert!(status["pending"].as_array().unwrap().is_empty(), "{status}");

    // Read-only + allow by name: the read-only refusal, not "tool not found".
    // The domain declares provisioning here so the declaration guard is out of
    // the way and this really exercises the read-only one.
    let ro = Harness::new_read_only(&["eng"]).await;
    declare_provisioning(&ro.root, "eng");
    let (ro_client, _ro_server) = ro.connect().await;
    let ro_peer = ro_client.peer();
    let err = call(
        ro_peer,
        "provision",
        json!({"action": "allow", "domain": "eng"}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("read-only"), "{err}");
}

// --- provision: a declaration flip announces nothing --------------------------

/// A client handler that records whether it ever received
/// `notifications/tools/list_changed`, mirroring
/// `tests/collab/mcp_collab.rs`'s `NotifyClient` for the `configure` flip.
#[derive(Clone, Default)]
struct ProvisionNotifyClient {
    got_list_changed: Arc<tokio::sync::Notify>,
}

impl rmcp::ClientHandler for ProvisionNotifyClient {
    fn on_tool_list_changed(
        &self,
        _context: rmcp::service::NotificationContext<RoleClient>,
    ) -> impl std::future::Future<Output = ()> + Send + '_ {
        let notify = self.got_list_changed.clone();
        async move {
            notify.notify_one();
        }
    }
}

/// `add_domain` adopting a folder whose MANIFEST already declares a
/// `Provisioning` section flips `provisioning_offered` from false to true,
/// and that must announce **nothing**.
///
/// This test is the inversion of `add_domain_flip_notifies_tool_list_changed`,
/// which locked the push. The flip stopped moving the tool list when
/// `provision` became always-listed with its mutating actions refused at call
/// time, so the notification described a change that had not happened; and from
/// MCP 2026-07-28 an unsolicited notification has no channel at all
/// (`/basic/patterns/subscriptions`: a server "MUST NOT send notification types
/// the client has not explicitly requested"). `tests/mcp/mcp_subscriptions.rs`
/// carries the same inversion for `configure` and the subscription path that
/// replaces it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_domain_declaring_provisioning_announces_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    // A real tempdir config path, never the developer's actual global config:
    // `add_domain` persists a freshly registered domain through it.
    let config_path = tmp.path().join("config.yaml");
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(store)),
        GlobalConfig::default(),
        None,
        Some(config_path),
    ));
    assert!(!engine.provisioning_offered(&Scope::Unrestricted).await);

    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let server_engine = engine.clone();
    let server_task =
        tokio::spawn(
            async move { rmcp::serve_server(McpServer::new(server_engine), server_io).await },
        );
    let handler = ProvisionNotifyClient::default();
    let client = rmcp::serve_client(handler.clone(), client_io)
        .await
        .unwrap();
    let _server = server_task.await.unwrap().unwrap();
    let peer = client.peer();

    // A folder whose MANIFEST already declares a Provisioning section: adding
    // it as a domain adopts it in place and flips provisioning_offered.
    let dir = tmp.path().join("harbor");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: harbor\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n\
         # harbor\n\n\
         ## Scope\n\n- Coastal navigation knowledge\n\n\
         ## When to Use\n\n- When docking\n\n\
         ## Provisioning\n\n- skills: skills\n",
    )
    .unwrap();

    call(
        peer,
        "add_domain",
        json!({"domain": "harbor", "folder": dir.to_string_lossy()}),
    )
    .await
    .unwrap();

    assert!(engine.provisioning_offered(&Scope::Unrestricted).await);

    // The tool list is the same either side of the flip, so there is nothing to
    // announce and nothing may be sent. The wait is what proves the silence.
    let listed_after: Vec<String> = peer
        .list_tools(Default::default())
        .await
        .unwrap()
        .tools
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(listed_after.iter().any(|n| n == "provision"));
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(300),
            handler.got_list_changed.notified(),
        )
        .await
        .is_err(),
        "a declaration flip moves no list, so it must not be announced"
    );
}

/// `add_domain` validates a `repo` before anything reaches the engine's own
/// url building: the same check the JSON API's team-domain create and
/// domain-name peek use and the CLI's `domain add --origin` checks before
/// it dispatches (`crystalline_remote::validate_repo`,
/// crates/remote/src/github/mod.rs), so a malformed repo answers a
/// caller-fault refusal on this surface too rather than a request that
/// reaches `origin_add_with_progress` and a GitHub API path built from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_domain_refuses_a_malformed_repo_before_the_engine() {
    let h = Harness::new(&[]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let err = call(peer, "add_domain", json!({"repo": "acme/kb/../../secret"}))
        .await
        .unwrap_err();
    assert!(err.contains("not a valid repository"), "{err}");
}

// --- tool schema sanitizer: advertised-shape sweep ---------------------------

/// The JSON Schema `format` values these tools may advertise on purpose,
/// duplicated from `crate::tool_schema`'s own allowlist rather than imported
/// from it (the module is private and this check is meant to stand on its
/// own): a bug shared between the two lists would otherwise hide from both.
const CONSERVATIVE_FORMAT_ALLOWLIST: &[&str] = &[
    "date-time",
    "date",
    "time",
    "duration",
    "email",
    "idn-email",
    "hostname",
    "idn-hostname",
    "ipv4",
    "ipv6",
    "uri",
    "uri-reference",
    "iri",
    "iri-reference",
    "uuid",
    "uri-template",
    "json-pointer",
    "relative-json-pointer",
    "regex",
];

/// A naive whole-tree sweep over an advertised schema: it walks every object
/// and array value recursively rather than the fixed set of positions
/// `crate::tool_schema::sanitize_schema` recurses into, so it is a check on
/// what actually crossed the wire rather than a restatement of the
/// sanitizer's own recursion list. Asserts, everywhere in the tree: (a) an
/// array under a `"type"` key never contains the string `"null"`; (b) a
/// string value under a `"format"` key is in `CONSERVATIVE_FORMAT_ALLOWLIST`;
/// (c) whenever an object carries a `"properties"` key, every property value
/// has at least one of type/$ref/enum/const/anyOf/oneOf/allOf/not. `context`
/// is included in every assertion message so a failure names the tool and
/// server it came from.
fn assert_conservative(schema: &Value, context: &str) {
    match schema {
        Value::Object(map) => {
            if let Some(Value::Array(members)) = map.get("type") {
                assert!(
                    !members.iter().any(|v| v.as_str() == Some("null")),
                    "{context}: a type array must never contain null: {members:?}"
                );
            }
            if let Some(format) = map.get("format") {
                assert!(
                    format
                        .as_str()
                        .is_some_and(|f| CONSERVATIVE_FORMAT_ALLOWLIST.contains(&f)),
                    "{context}: format {format:?} is not in the conservative allowlist"
                );
            }
            if let Some(Value::Object(properties)) = map.get("properties") {
                for (property_name, property) in properties {
                    let Value::Object(property) = property else {
                        continue;
                    };
                    let has_type_bearing_key = [
                        "type", "$ref", "enum", "const", "anyOf", "oneOf", "allOf", "not",
                    ]
                    .iter()
                    .any(|k| property.contains_key(*k));
                    assert!(
                        has_type_bearing_key,
                        "{context}: property {property_name} has neither a type nor a combinator: {property:?}"
                    );
                }
            }
            for value in map.values() {
                assert_conservative(value, context);
            }
        }
        Value::Array(items) => {
            for item in items {
                assert_conservative(item, context);
            }
        }
        _ => {}
    }
}

/// Every one of the 27 tools in `EXPECTED_ANNOTATIONS` advertises an input
/// schema that passes the naive conservative-shape sweep, both on the
/// read-write server where all 27 are visible and on the read-only one where
/// only a subset resolves through `get_tool`. Also locks down the two
/// type-less `serde_json::Value` params in this codebase to their documented
/// object shape.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_advertised_tool_schema_is_client_conservative() {
    use rmcp::ServerHandler;

    let rw = annotation_server(false).await;
    for (name, ..) in EXPECTED_ANNOTATIONS {
        let tool = rw
            .get_tool(name)
            .unwrap_or_else(|| panic!("tool {name} must be visible on the read-write server"));
        let schema = serde_json::to_value(&tool.input_schema).unwrap();
        assert_conservative(&schema, &format!("{name} input schema (read-write)"));
    }

    // Read-only narrows visibility (see `annotation_hints_line_up_with_the_gating`),
    // so only the tools still resolving through `get_tool` are swept here.
    let ro = annotation_server(true).await;
    for (name, ..) in EXPECTED_ANNOTATIONS {
        let Some(tool) = ro.get_tool(name) else {
            continue;
        };
        let schema = serde_json::to_value(&tool.input_schema).unwrap();
        assert_conservative(&schema, &format!("{name} input schema (read-only)"));
    }

    let write_engram = rw.get_tool("write_engram").expect("write_engram visible");
    let write_schema = serde_json::to_value(&write_engram.input_schema).unwrap();
    assert_eq!(
        write_schema["properties"]["metadata"]["type"],
        json!("object"),
        "write_engram.metadata must advertise a plain object type"
    );

    let search_engrams = rw
        .get_tool("search_engrams")
        .expect("search_engrams visible");
    let search_schema = serde_json::to_value(&search_engrams.input_schema).unwrap();
    assert_eq!(
        search_schema["properties"]["metadata_filters"]["type"],
        json!("object"),
        "search_engrams.metadata_filters must advertise a plain object type"
    );
}

/// The same sweep, but driven through the real `tools/list` JSON-RPC wire
/// path (the duplex `Harness` from `configure_tool_schema_advertises_plain_object_and_array_types`)
/// rather than the in-process `get_tool` handler, so a regression in
/// serialization or in the rmcp router itself would also be caught. Also
/// spot-checks `search_engrams.limit` and `.min_similarity`, the `Option<usize>`
/// and `Option<f32>` fields whose schemars-generated `format` (`uint`, `float`)
/// must be gone while `limit`'s `minimum` keyword survives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wire_list_tools_carries_sanitized_schemas() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();

    for tool in &tools.tools {
        let schema = serde_json::to_value(&tool.input_schema).unwrap();
        assert_conservative(
            &schema,
            &format!("{} input schema over the wire", tool.name),
        );
    }

    let search_engrams = tools
        .tools
        .iter()
        .find(|t| t.name == "search_engrams")
        .expect("search_engrams tool present");
    let schema = serde_json::to_value(&search_engrams.input_schema).unwrap();
    assert_eq!(
        schema["properties"]["limit"]["type"],
        json!("integer"),
        "search_engrams.limit must advertise a bare integer type"
    );
    assert!(
        schema["properties"]["limit"].get("minimum").is_some(),
        "search_engrams.limit must keep its minimum keyword"
    );
    assert!(
        schema["properties"]["limit"].get("format").is_none(),
        "search_engrams.limit must not advertise a format"
    );
    assert_eq!(
        schema["properties"]["min_similarity"]["type"],
        json!("number"),
        "search_engrams.min_similarity must advertise a bare number type"
    );
    assert!(
        schema["properties"]["min_similarity"]
            .get("format")
            .is_none(),
        "search_engrams.min_similarity must not advertise a format"
    );
}

// --- write provenance (OKF v0.2 `generated`) ---------------------------------

/// A write records who asked for it. The actor comes from the MCP initialize
/// handshake, formatted as the OKF agent form `name/version`, so an engram
/// carries the identity of the client that captured it rather than a generic
/// server label.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_engram_records_the_connected_client_as_generated_by() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Provenance", "content": "Who wrote this." }),
    )
    .await
    .unwrap();

    let expected = CLIENT.join("/");
    let text = std::fs::read_to_string(h.root.join("eng/provenance.md")).unwrap();
    assert!(
        text.contains(&format!("generated: {{ by: {expected}, at: ")),
        "expected the handshake identity in generated.by: {text}"
    );
    assert!(
        !text.contains("timestamp:"),
        "a new engram must not carry the superseded v0.1 key: {text}"
    );
    // The recency the index reads comes from the provenance block.
    let engram = crystalline_core::parse_engram(&text).unwrap();
    assert!(engram.frontmatter.written_at().is_some());
}

/// The `identity.actor` setting wins over the client identity, so an operator
/// can pin who a shared instance records as the writer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identity_actor_setting_overrides_the_client_identity() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "configure",
        json!({ "set": { "identity.actor": "team-bot/1.0" } }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Pinned actor", "content": "Written by the bot." }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/pinned-actor.md")).unwrap();
    assert!(
        text.contains("generated: { by: team-bot/1.0, at: "),
        "the configured actor must win: {text}"
    );
}

/// An engram written before the migration carries the legacy `timestamp` key.
/// Its next edit swaps that single line for the `generated` block, leaving
/// every other byte in place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_migrates_a_legacy_timestamp_to_generated() {
    let h = Harness::new(&["eng"]).await;
    std::fs::write(
        h.root.join("eng/legacy.md"),
        "---\ntype: engram\ntitle: Legacy\npermalink: legacy\ntags:\n- old\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\nA fact recorded before the provenance migration landed.\n",
    )
    .unwrap();
    h.engine.sync(None).await.unwrap();

    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "edit_engram",
        json!({
            "identifier": "legacy",
            "domain": "eng",
            "operation": "append",
            "content": "And a line added later.",
        }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/legacy.md")).unwrap();
    assert!(
        !text.contains("timestamp:"),
        "the legacy key must be gone after the migrating edit: {text}"
    );
    assert!(text.contains("generated: { by: "), "{text}");
    assert!(
        text.contains("recorded_at: 2026-01-01\ngenerated: {"),
        "the provenance block must take the legacy key's place in the order: {text}"
    );
    let engram = crystalline_core::parse_engram(&text).unwrap();
    let generated = engram.frontmatter.generated.unwrap();
    assert!(generated.at.unwrap().rfc3339().as_str() > "2026-01-01T00:00:00+00:00");
}

/// The agent reports the model that produced the words, and it lands beside the
/// actor in the provenance block: the client says which harness wrote, the
/// model says with what, and a later reader weighs the page by both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_engram_records_the_reported_model() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "With a model",
            "content": "Who wrote this, and with what.",
            "model": "claude-opus-5",
        }),
    )
    .await
    .unwrap();

    let expected = CLIENT.join("/");
    let text = std::fs::read_to_string(h.root.join("eng/with-a-model.md")).unwrap();
    assert!(
        text.contains(&format!(
            "generated: {{ by: {expected}, model: claude-opus-5, at: "
        )),
        "expected the reported model beside the client: {text}"
    );
    let g = crystalline_core::parse_engram(&text)
        .unwrap()
        .frontmatter
        .generated
        .unwrap();
    assert_eq!(g.model.as_deref(), Some("claude-opus-5"));
}

/// An edit refreshes the provenance block, so the model of the agent that made
/// the change is what the refreshed block records - not the one the capture
/// was written with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_records_the_model_on_the_generated_block_it_touches() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Refreshed",
            "content": "A first pass.",
            "model": "claude-opus-5",
        }),
    )
    .await
    .unwrap();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "refreshed",
            "operation": "append",
            "content": "A sharper second pass.",
            "model": "claude-haiku-5",
        }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/refreshed.md")).unwrap();
    assert!(
        text.contains("model: claude-haiku-5"),
        "the editing agent's model must win: {text}"
    );
    assert!(
        !text.contains("claude-opus-5"),
        "exactly one provenance block, carrying one model: {text}"
    );
}

/// A verification records the model of the agent that checked the knowledge,
/// the same sibling key the `generated` block carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_verification_by_an_agent_records_its_model() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Checked", "content": "A fact worth re-checking." }),
    )
    .await
    .unwrap();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "checked",
            "operation": "set_frontmatter",
            "key": "verified",
            "model": "claude-opus-5",
        }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/checked.md")).unwrap();
    let entries = crystalline_core::parse_engram(&text)
        .unwrap()
        .frontmatter
        .verified;
    let [only] = entries.as_slice() else {
        panic!("one verification: {entries:?}");
    };
    assert_eq!(only.model.as_deref(), Some("claude-opus-5"));
    assert!(
        text.contains(&format!(
            "verified: {{ by: {}, model: claude-opus-5, at: ",
            only.by
        )),
        "the model belongs between the verifier and the instant: {text}"
    );
}

/// A write and an edit that report no model leave the two-key flow mapping and
/// put the key nowhere in the frontmatter.
///
/// The byte pin proper is the core test
/// (`a_generated_block_without_a_model_emits_the_two_key_form_unchanged`), which
/// compares a stamp against a fixture written before the key existed and asserts
/// every other byte is where it was. This one is the end-to-end half of that:
/// the whole MCP path, from the parameter nobody passed to the line on disk. The
/// scan is over the frontmatter block rather than the file, so it reads what it
/// is about and not the prose an author happened to write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_without_a_model_emits_the_two_key_provenance_block() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Silent", "content": "Nobody said which one wrote it." }),
    )
    .await
    .unwrap();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "silent",
            "operation": "append",
            "content": "And the edit says nothing about it either.",
        }),
    )
    .await
    .unwrap();

    let expected = CLIENT.join("/");
    let text = std::fs::read_to_string(h.root.join("eng/silent.md")).unwrap();
    assert!(
        text.contains(&format!("generated: {{ by: {expected}, at: ")),
        "the two-key form, unchanged: {text}"
    );
    let frontmatter = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---"))
        .map(|(block, _)| block)
        .unwrap_or_else(|| panic!("the engram carries a frontmatter block: {text}"));
    assert!(
        !frontmatter.contains("model"),
        "no model was reported: {frontmatter}"
    );
}

/// A person's write never carries a model, whoever reports one. The `human:`
/// prefix is what the trust tier and the sweep read as "a person wrote this",
/// and the actor is resolved inside the engine - an `identity.actor` of that
/// form is invisible to the caller that passed the parameter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_human_actor_never_carries_a_model() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "configure",
        json!({ "set": { "identity.actor": "human:jordi" } }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "By a person",
            "content": "Typed by somebody.",
            "model": "claude-opus-5",
        }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/by-a-person.md")).unwrap();
    assert!(
        text.contains("generated: { by: human:jordi, at: "),
        "a person's provenance block stays as it was: {text}"
    );
    assert!(
        !text.contains("model"),
        "a person writes with no model: {text}"
    );
}

/// A verification a caller attributes to a person never carries a model either.
/// The entry's own actor is what the rule reads, not the agent that made the
/// call: a record saying a model produced a check a person made is the shape the
/// trust tier is there to prevent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_human_verifier_never_carries_a_model() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Checked by a person", "content": "A fact somebody read." }),
    )
    .await
    .unwrap();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "checked-by-a-person",
            "operation": "set_frontmatter",
            "key": "verified",
            "value": "human:jordi",
            "model": "claude-opus-5",
        }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/checked-by-a-person.md")).unwrap();
    let entries = crystalline_core::parse_engram(&text)
        .unwrap()
        .frontmatter
        .verified;
    let [only] = entries.as_slice() else {
        panic!("one verification: {entries:?}");
    };
    assert_eq!(only.by, "human:jordi");
    assert_eq!(only.model, None, "a person checks with no model: {text}");
    assert!(
        text.contains("verified: { by: human:jordi, at: "),
        "the two-key entry form, unchanged: {text}"
    );
}

/// A verification attributed to another agent keeps the model, because the rule
/// is about the `human:` prefix and nothing else: an actor a caller names is
/// treated exactly as the one the server composes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_named_agent_verifier_still_carries_the_model() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Checked by a bot", "content": "A fact a bot read." }),
    )
    .await
    .unwrap();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "checked-by-a-bot",
            "operation": "set_frontmatter",
            "key": "verified",
            "value": "team-bot/1.0",
            "model": "claude-opus-5",
        }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/checked-by-a-bot.md")).unwrap();
    assert!(
        text.contains("verified: { by: team-bot/1.0, model: claude-opus-5, at: "),
        "a named agent verifier keeps its model: {text}"
    );
}

/// An instance pinned to a person still records an agent verifier's model. The
/// prefix rule reads the actor a record CLAIMS, and what a `verified` entry
/// claims is its own `by`: the acting identity decides the `generated` block it
/// stamps and nothing else, so an operator who pins `identity.actor` to a person
/// does not thereby strip the model off a check attributed to a bot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_human_instance_still_records_an_agent_verifiers_model() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "configure",
        json!({ "set": { "identity.actor": "human:jordi" } }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Pinned instance", "content": "A fact a bot read." }),
    )
    .await
    .unwrap();
    call(
        peer,
        "edit_engram",
        json!({
            "domain": "eng",
            "identifier": "pinned-instance",
            "operation": "set_frontmatter",
            "key": "verified",
            "value": "team-bot/1.0",
            "model": "claude-opus-5",
        }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/pinned-instance.md")).unwrap();
    assert!(
        text.contains("verified: { by: team-bot/1.0, model: claude-opus-5, at: "),
        "the entry's own actor is the only prefix test on this path: {text}"
    );
    assert!(
        text.contains("generated: { by: human:jordi, at: "),
        "and the block the person's instance stamps carries none: {text}"
    );
}

/// A `verified` entry that arrives through `write_engram`'s `metadata`
/// parameter, rather than through `edit_engram`'s dedicated `verified`
/// verb path, is held to the very same rule: a `human:` actor never carries a
/// model, whichever route the entry took in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_verified_entry_in_write_engrams_metadata_drops_a_humans_model() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Checked via metadata",
            "content": "A fact captured with its check already attached.",
            "metadata": {
                "verified": {
                    "by": "human:jordi",
                    "model": "claude-opus-5",
                    "at": "2026-09-16T10:00:00Z",
                },
            },
        }),
    )
    .await
    .unwrap();

    let text = std::fs::read_to_string(h.root.join("eng/checked-via-metadata.md")).unwrap();
    let entries = crystalline_core::parse_engram(&text)
        .unwrap()
        .frontmatter
        .verified;
    let [only] = entries.as_slice() else {
        panic!("one verification: {entries:?}");
    };
    assert_eq!(only.by, "human:jordi");
    assert_eq!(
        only.model, None,
        "the metadata path drops a human's model exactly as the verb path does: {text}"
    );
    assert!(
        text.contains("verified: { by: human:jordi, at: "),
        "the two-key entry form, unchanged: {text}"
    );
}

/// The two write verbs teach the parameter, because a parameter nobody is told
/// to fill is filled about never: an agent reports its own model id only if the
/// description it reads asks for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_the_reported_model() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();

    for name in ["write_engram", "edit_engram"] {
        let tool = tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} tool present"));
        let text = tool.description.as_deref().unwrap_or("");
        assert!(
            text.contains("model"),
            "{name} must teach the model parameter: {text}"
        );
        let schema = serde_json::to_string(&tool.input_schema).unwrap();
        assert!(
            schema.contains("\"model\""),
            "{name} must advertise the model parameter: {schema}"
        );
    }
}

// --- evolve_engrams: name, gating and the encoded queue -----------------------

/// The router advertises the sweep under exactly `EVOLVE_TOOL_NAME`.
///
/// The name is written three times - the `#[tool(name = ...)]` literal, the
/// `dispatch_engine` guard and the CLI verb - and only the literal is invisible
/// to the compiler. Asserting it from both directions (the constant resolves,
/// and the tool carrying the sweep's title carries that name) is what turns a
/// partial rename into a CI failure rather than a silently unrouted tool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_router_advertises_exactly_the_evolve_tool_name_constant() {
    use rmcp::ServerHandler;

    let server = annotation_server(false).await;
    assert!(
        server
            .get_tool(crystalline_service::EVOLVE_TOOL_NAME)
            .is_some(),
        "the router must advertise a tool named '{}'",
        crystalline_service::EVOLVE_TOOL_NAME
    );

    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client
        .peer()
        .list_tools(Default::default())
        .await
        .unwrap()
        .tools;
    let titled: Vec<&str> = tools
        .iter()
        .filter(|t| t.title.as_deref() == Some("Evolve engrams"))
        .map(|t| t.name.as_ref())
        .collect();
    assert_eq!(
        titled,
        vec![crystalline_service::EVOLVE_TOOL_NAME],
        "exactly one tool is the sweep and its name is the constant"
    );
}

/// `evolve_engrams` is hidden from a read-only surface - a queue whose every
/// finding prescribes a mutation is noise where mutation is impossible - while
/// its route stays registered, so a client that calls it by name still gets a
/// real sweep rather than "tool not found". Hidden, never disabled: the same
/// doctrine every other gated tool follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_hides_evolve_but_still_routes_it_by_name() {
    use rmcp::ServerHandler;

    // The call below reaches the run recorder, which stamps the maintenance
    // state file under the state directory: scratch, never the developer's.
    let work = tempfile::tempdir().unwrap();
    let _env = ScratchEnv::new(work.path(), &work.path().join("state")).await;

    let ro = annotation_server(true).await;
    assert!(
        ro.get_tool(crystalline_service::EVOLVE_TOOL_NAME).is_none(),
        "evolve_engrams must not resolve through get_tool read-only"
    );

    let h = Harness::new_read_only(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let names: Vec<String> = client
        .peer()
        .list_tools(Default::default())
        .await
        .unwrap()
        .tools
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(
        !names.contains(&crystalline_service::EVOLVE_TOOL_NAME.to_string()),
        "evolve_engrams must be absent from a read-only tools/list: {names:?}"
    );

    // The call by name reaches the engine and answers for real.
    let out = call(
        peer,
        crystalline_service::EVOLVE_TOOL_NAME,
        json!({ "domains": ["eng"], "today": "2026-08-02" }),
    )
    .await
    .unwrap();
    assert_eq!(out["scope"]["today"], json!("2026-08-02"), "{out}");
    assert!(out["queue"].is_array(), "{out}");
    assert_eq!(
        out["guidance"],
        json!(crystalline_service::engine::EVOLVE_GUIDANCE),
        "{out}"
    );
}

/// The encoded queue is one TOON tabular block: a `queue[N]{...}:` header
/// followed by exactly N single-line rows.
///
/// M3 could only assert the predicate over the JSON value, since `toon::render`
/// is crate-private and no tool reached it yet; this asserts the bytes a client
/// actually receives. The column order is alphabetical rather than the order
/// the engine writes the keys in, because a `serde_json::Map` is a `BTreeMap`
/// here: this repo bans the `preserve_order` dependency, so alphabetical is the
/// contract every TOON table in the surface follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evolve_engrams_renders_the_queue_as_one_toon_table() {
    // As above: the sweep records itself, so the state directory is scratch.
    let work = tempfile::tempdir().unwrap();
    let _env = ScratchEnv::new(work.path(), &work.path().join("state")).await;

    let h = Harness::new_toon(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    // Two findings from two rules: a retirement with no named successor (V004)
    // and a near-empty body (V106).
    call_text(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Old Pipeline",
            "content": "How deploys used to run.\n\nJenkins drove every release.\n\nThe tags triggered it.",
            "status": "superseded",
        }),
    )
    .await
    .unwrap();
    call_text(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Thin Note", "content": "One line." }),
    )
    .await
    .unwrap();

    let text = call_text(
        peer,
        crystalline_service::EVOLVE_TOOL_NAME,
        json!({ "domains": ["eng"], "today": "2026-08-02", "limit": 100 }),
    )
    .await
    .unwrap();

    assert!(
        !text.trim_start().starts_with('{'),
        "TOON expected, got JSON: {text}"
    );
    let lines: Vec<&str> = text.lines().collect();
    let header_at = lines
        .iter()
        .position(|l| l.trim_start().starts_with("queue["))
        .unwrap_or_else(|| panic!("no tabular queue header: {text}"));
    let header = lines[header_at].trim_start();

    // The full alphabetical column list, verbatim: the order M6 documents.
    let rows: usize = header
        .trim_start_matches("queue[")
        .split(']')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        rows >= 2,
        "fixture must plant at least two findings: {text}"
    );
    assert_eq!(
        header,
        format!(
            "queue[{rows}]{{class,domain,evidence,finding,fix,line,n,permalink,priority,rule,title}}:"
        ),
        "the queue header must be one alphabetical column list: {text}"
    );

    // Exactly `rows` row lines follow, each a single indented comma-separated
    // record rather than a nested `key: value` block.
    for i in 1..=rows {
        let row = lines
            .get(header_at + i)
            .unwrap_or_else(|| panic!("row {i} missing: {text}"));
        assert!(
            row.starts_with("  ") && !row.trim_start().contains(": "),
            "row {i} is not a flat table row: {row}"
        );
    }
    let after = lines.get(header_at + rows + 1).copied().unwrap_or("");
    assert!(
        !after.starts_with("  ") || after.trim_start().contains(": "),
        "the table must end after {rows} rows, got another row: {after}"
    );

    // The legend and the guidance ride the same response.
    assert!(text.contains("actions["), "{text}");
    assert!(text.contains("guidance:"), "{text}");
}

// --- remove_domain ----------------------------------------------------------

/// **A local domain is unregistered and its files stay on disk**, and a stdio
/// session may do it at all: the machine owner is `Scope::Unrestricted`, so the
/// removal gate that an HTTP caller meets resolves to `Own` here and never
/// stands between somebody and the files they already have.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_domain_unregisters_a_local_domain_and_keeps_its_files() {
    let h = Harness::new(&["eng", "keep"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Alpha", "content": "Alpha knowledge" }),
    )
    .await
    .unwrap();

    let report = call(peer, "remove_domain", json!({ "domain": "eng" }))
        .await
        .unwrap();
    assert_eq!(report["domain"], json!("eng"), "{report}");
    assert_eq!(report["unregistered"], json!(true), "{report}");
    assert_eq!(
        report["files_kept"],
        json!(true),
        "a file domain's files stay on disk: {report}"
    );

    assert!(
        h.root.join("eng").join("alpha.md").exists(),
        "the engram file was left exactly where it was"
    );
    let listed = call(peer, "list_domains", json!({})).await.unwrap();
    assert!(
        !listed.to_string().contains("\"eng\""),
        "the domain is gone from the listing: {listed}"
    );
    assert!(
        listed.to_string().contains("keep"),
        "and the other domain is untouched: {listed}"
    );
}

/// **A virtual domain's rows ARE its knowledge**, so the removal refuses until
/// the caller says `purge: true` - and the refusal is the tool's own text a
/// model can read, not an opaque protocol error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_domain_refuses_a_virtual_domain_without_purge() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    call(
        peer,
        "add_domain",
        json!({ "domain": "mind", "virtual": true }),
    )
    .await
    .unwrap();
    call(
        peer,
        "write_engram",
        json!({ "domain": "mind", "title": "Only Copy", "content": "Nowhere else" }),
    )
    .await
    .unwrap();

    let refused = call_result(peer, "remove_domain", json!({ "domain": "mind" })).await;
    assert_eq!(
        refused.is_error,
        Some(true),
        "the refusal is a tool error the model reads: {refused:?}"
    );
    let text = result_text(&refused);
    assert!(
        text.contains("purge"),
        "the refusal names the way through: {text}"
    );
    let listed = call(peer, "list_domains", json!({})).await.unwrap();
    assert!(
        listed.to_string().contains("mind"),
        "and nothing was removed: {listed}"
    );

    let report = call(
        peer,
        "remove_domain",
        json!({ "domain": "mind", "purge": true }),
    )
    .await
    .unwrap();
    assert_eq!(report["unregistered"], json!(true), "{report}");
    assert_eq!(
        report["files_kept"],
        json!(false),
        "a virtual domain has no files to keep: {report}"
    );

    // The whole justification for requiring `purge` is that the rows ARE the
    // knowledge, so the loss has to be a pinned fact rather than a claim the
    // refusal text makes. Re-registered under the same name, the domain is
    // empty: nothing survived the removal to be re-adopted, which is exactly
    // what a file domain would have done.
    call(
        peer,
        "add_domain",
        json!({ "domain": "mind", "virtual": true }),
    )
    .await
    .unwrap();
    let found = call(peer, "search_engrams", json!({ "query": "Nowhere else" }))
        .await
        .unwrap();
    assert!(
        !found.to_string().contains("Only Copy"),
        "the purged engrams are gone: {found}"
    );
}

/// A read-only instance hides `remove_domain` with the rest of the write-gated
/// tools, and a call by name still reaches the engine guard rather than a bare
/// "no such tool".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_domain_is_hidden_and_refused_on_a_read_only_instance() {
    let h = Harness::new_read_only(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let tools = peer.list_tools(Default::default()).await.unwrap();
    let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();
    assert!(
        !names.contains(&"remove_domain".to_string()),
        "remove_domain is hidden read-only: {names:?}"
    );

    let refused = call(peer, "remove_domain", json!({ "domain": "eng" }))
        .await
        .unwrap_err();
    assert!(
        refused.contains("read-only"),
        "the route stays registered and answers the read-only refusal: {refused}"
    );
    let listed = call(peer, "list_domains", json!({})).await.unwrap();
    assert!(
        listed.to_string().contains("eng"),
        "and nothing was unregistered: {listed}"
    );
}

// --- the neighbours advisory on a write receipt ------------------------------

const RETRY: &str = "The retry queue doubles its backoff on every failure.\nA dead-letter ttl bounds how long a retry waits.\nRaising the ttl fixed the stuck retries last time.";
const RETRY_AGAIN: &str = "Retries wait on a backoff that doubles each time.\nThe dead-letter ttl is the bound on a stuck retry.\nWe raised the ttl and the queue drained.";

#[tokio::test]
async fn write_and_content_edit_receipts_name_their_neighbours() {
    let h = Harness::new(&["eng"]).await;
    h.engine.set_provider(Arc::new(support::TopicEmbedder));
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let first = call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Retry queue gotcha", "content": RETRY, "tags": ["t"] }),
    )
    .await
    .unwrap();
    assert!(
        first.get("similar").is_none(),
        "nothing near the first capture: {first}"
    );
    h.engine.embed_pending().await.unwrap();

    let second = call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Retry backoff lesson",
            "content": RETRY_AGAIN,
            "tags": ["t"]
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        second["similar"][0]["permalink"], "retry-queue-gotcha",
        "{second}"
    );
    assert_eq!(second["similar"][0]["type"], "engram");
    assert_eq!(second["similar"][0]["status"], "stable");
    assert_eq!(second["guidance"], crystalline_service::SIMILAR_GUIDANCE);
    assert!(second["similar"].as_array().unwrap().len() <= 3);

    let appended = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "retry-backoff-lesson", "domain": "eng", "operation": "append",
            "content": "- [lesson] a retry storm needs a longer dead-letter ttl and a wider backoff on the queue #retry"
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        appended["similar"][0]["permalink"], "retry-queue-gotcha",
        "{appended}"
    );
    assert_eq!(appended["guidance"], crystalline_service::SIMILAR_GUIDANCE);

    let flipped = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "retry-backoff-lesson", "domain": "eng",
            "operation": "set_frontmatter", "key": "salience", "value": "7"
        }),
    )
    .await
    .unwrap();
    // `call` hands back a bare `Value::String` for a tool-level refusal, and
    // `.get` on a string is always `None`, so the receipt is pinned before the
    // absence is read: a refused edit must not read as a silent one.
    assert_eq!(
        flipped["operation"], "set_frontmatter",
        "the flip landed: {flipped}"
    );
    assert!(
        flipped.get("similar").is_none(),
        "set_frontmatter never probes: {flipped}"
    );
}

#[tokio::test]
async fn a_hidden_domains_engram_is_a_neighbour_only_to_a_caller_who_may_see_it() {
    // The one property this file can prove that the engine tests cannot: the
    // handler passes the CALLER's scope rather than a hard-coded
    // `Scope::Unrestricted`. `lab` is private, so it is a neighbour over stdio
    // (the machine owner) and invisible over the open HTTP tier.
    let h = Harness::new(&["eng", "lab"]).await;
    h.engine.set_provider(Arc::new(support::TopicEmbedder));
    h.engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "lab".to_string(),
            title: "Retry secrets".to_string(),
            content: Some(RETRY.to_string()),
            folder: None,
            engram_type: None,
            tags: vec!["t".to_string()],
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    h.engine.embed_pending().await.unwrap();

    let auth = Arc::new(
        crystalline_service::rest::AuthStore::open(&h.root.join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user(
        "keeper",
        "keeper",
        None,
        crystalline_service::rest::Role::Editor,
        "pw12345678",
    )
    .await
    .unwrap();
    auth.set_domain_visibility("lab", true, "keeper")
        .await
        .unwrap();
    h.engine
        .set_domain_access(Arc::new(crystalline_service::DomainAccess::new(auth)));

    // The open tier first, while `eng` still holds no retry engram of its own:
    // an empty advisory here means "nothing visible", not "nothing near".
    let (anon, _s1) = h.connect_http().await;
    let stranger = call(
        anon.peer(),
        "write_engram",
        json!({ "domain": "eng", "title": "Retry backoff lesson", "content": RETRY_AGAIN, "tags": ["t"] }),
    )
    .await
    .unwrap();
    // Same guard as above, and it carries more here: without it a write the
    // open tier REFUSED would read exactly like one that was scoped.
    assert_eq!(
        stranger["permalink"], "retry-backoff-lesson",
        "the open tier's write landed: {stranger}"
    );
    assert!(
        stranger.get("similar").is_none(),
        "a private domain's engram never reaches the open tier: {stranger}"
    );
    h.engine.embed_pending().await.unwrap();

    let (owner, _s2) = h.connect().await;
    let machine = call(
        owner.peer(),
        "write_engram",
        json!({ "domain": "eng", "title": "Retry ttl note", "content": RETRY_AGAIN, "tags": ["t"] }),
    )
    .await
    .unwrap();
    let names: Vec<&str> = machine["similar"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row["permalink"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        names.contains(&"retry-secrets"),
        "the machine owner sees the private domain's neighbour: {machine}"
    );
}

/// A harness over `local`, whose MANIFEST declares `domain_name: canonical`
/// and whose registration carries the machine-local `alias`, holding one
/// engram `runbook`.
async fn named_harness(
    local: &'static str,
    canonical: &'static str,
    alias: &'static str,
) -> Harness {
    Harness::build_tweaked(&[local], false, true, move |cfg, root| {
        let dir = root.join(local);
        std::fs::write(
            dir.join("MANIFEST.md"),
            crystalline_core::manifest_template(canonical, "2026-01-01"),
        )
        .unwrap();
        std::fs::write(
            dir.join("runbook.md"),
            "---\ntype: engram\ntitle: Runbook\npermalink: runbook\ntags:\n  - t\n\
             status: current\nrecorded_at: 2026-01-01\n---\n\n# Runbook\n\nthe rollback steps\n",
        )
        .unwrap();
        cfg.domains.get_mut(local).unwrap().aliases = vec![alias.to_string()];
    })
    .await
}

/// The text a tool answered with, whether it answered or refused.
async fn answer_text(peer: &Peer<RoleClient>, tool: &str, args: Value) -> String {
    match call_text(peer, tool, args).await {
        Ok(text) | Err(text) => text,
    }
}

/// Every tool that takes a domain takes the canonical name or an alias, and
/// works on the local name behind it.
#[tokio::test]
async fn tools_accept_a_canonical_name_or_an_alias_for_a_domain() {
    let h = named_harness("eng-knowledge", "eng", "old-eng").await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    for args in [
        json!({ "identifier": "crystalline://eng/runbook" }),
        json!({ "identifier": "crystalline://old-eng/runbook" }),
        json!({ "domain": "old-eng", "identifier": "runbook" }),
    ] {
        let read = call(peer, "read_engram", args.clone())
            .await
            .unwrap_or_else(|e| panic!("read_engram {args}: {e}"));
        assert_eq!(read["domain"], "eng-knowledge", "{args}: {read}");
    }

    let found = call(
        peer,
        "search_engrams",
        json!({ "query": "rollback", "domains": ["eng"], "search_type": "text" }),
    )
    .await
    .unwrap();
    assert!(
        !found["hits"].as_array().unwrap().is_empty(),
        "the canonical name filters a search: {found}"
    );
    let nobody = call(
        peer,
        "search_engrams",
        json!({ "query": "rollback", "domains": ["nobody"], "search_type": "text" }),
    )
    .await
    .expect("an unknown filter entry is no error");
    assert!(nobody["hits"].as_array().unwrap().is_empty(), "{nobody}");

    // The writability check runs in the handler, before the engine: it must
    // see the local name too.
    let written = call(
        peer,
        "write_engram",
        json!({ "domain": "old-eng", "title": "Canary", "content": "Roll out slowly.", "tags": ["t"] }),
    )
    .await
    .unwrap();
    assert_eq!(written["domain"], "eng-knowledge", "{written}");
    assert!(h.root.join("eng-knowledge/canary.md").is_file());

    let browsed = call(peer, "browse_domain", json!({ "domain": "eng" }))
        .await
        .unwrap();
    assert_eq!(browsed["domain"], "eng-knowledge", "{browsed}");
}

/// A caller who may not see a private domain gets, for its canonical name
/// and its alias, exactly what a name nobody registered gets: the same words
/// with their own spelling echoed, and never the local name. The machine
/// owner reaches it by both.
#[tokio::test]
async fn an_alias_of_a_hidden_domain_answers_like_an_unknown_name_over_mcp() {
    let h = named_harness("hush-lab", "team-secret", "old-secret").await;
    let auth = Arc::new(
        crystalline_service::rest::AuthStore::open(&h.root.join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user(
        "keeper",
        "keeper",
        None,
        crystalline_service::rest::Role::Editor,
        "pw12345678",
    )
    .await
    .unwrap();
    auth.set_domain_visibility("hush-lab", true, "keeper")
        .await
        .unwrap();
    h.engine
        .set_domain_access(Arc::new(crystalline_service::DomainAccess::new(auth)));

    let (anon, _s1) = h.connect_http().await;
    let masked = |text: String, typed: &str| text.replace(typed, "<typed>");
    fn browse(name: &str) -> Value {
        json!({ "domain": name })
    }
    fn read(name: &str) -> Value {
        json!({ "identifier": format!("crystalline://{name}/runbook") })
    }
    for (tool, arg) in [
        ("browse_domain", browse as fn(&str) -> Value),
        ("read_engram", read),
    ] {
        let unknown = answer_text(anon.peer(), tool, arg("never-registered")).await;
        for typed in ["team-secret", "old-secret"] {
            let text = answer_text(anon.peer(), tool, arg(typed)).await;
            for other in ["hush-lab", "team-secret", "old-secret"]
                .into_iter()
                .filter(|other| *other != typed)
            {
                assert!(
                    !text.contains(other),
                    "{tool} {typed} names {other}: {text}"
                );
            }
            assert_eq!(
                masked(text, typed),
                masked(unknown.clone(), "never-registered"),
                "{tool} answers {typed} like a name nobody registered"
            );
        }
    }

    let (owner, _s2) = h.connect().await;
    for typed in ["team-secret", "old-secret"] {
        let browsed = call(owner.peer(), "browse_domain", json!({ "domain": typed }))
            .await
            .unwrap();
        assert_eq!(browsed["domain"], "hush-lab", "{browsed}");
    }
}

/// Issue 112: the description says an overwrite keeps the file and where it
/// refuses, so an agent regenerating an engram knows what will happen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_that_an_overwrite_keeps_the_file() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let text = tools
        .tools
        .iter()
        .find(|t| t.name == "write_engram")
        .expect("write_engram tool present")
        .description
        .as_deref()
        .unwrap_or("")
        .to_string();
    assert!(
        text.contains("in its own file, whatever that file is called"),
        "{text}"
    );
    assert!(text.contains("move_engram it first"), "{text}");
}

/// Issue 113: origin_status says what a kept branch is, so an agent relays it
/// instead of skipping an unknown key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_kept_branches() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    // origin_status is one of the six collaboration tools withheld from
    // tools/list while github.enabled is off (as in
    // tool_descriptions_teach_review_mode).
    call(
        peer,
        "configure",
        json!({ "set": { "github.enabled": "true" } }),
    )
    .await
    .unwrap();
    let tools = peer.list_tools(Default::default()).await.unwrap();
    let text = tools
        .tools
        .iter()
        .find(|t| t.name == "origin_status")
        .expect("origin_status tool present")
        .description
        .as_deref()
        .unwrap_or("")
        .to_string();
    assert!(text.contains("kept_branches"), "{text}");
}

/// Over MCP a CRLF file reads back as LF, and the checksum the read hands out
/// guards an edit that then lands the whole file as LF. (`resources/read`
/// serves skills and attachments, never an engram's text, and an attachment
/// is bytes that are never converted.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crlf_engram_reads_as_lf_over_mcp_and_its_checksum_guards_an_edit() {
    let h = Harness::new(&["eng"]).await;
    let path = h.root.join("eng/windows.md");
    std::fs::write(
        &path,
        "---\r\ntype: engram\r\ntitle: Windows\r\npermalink: windows\r\ntags:\r\n  - eng\r\nstatus: stable\r\nrecorded_at: 2026-01-01\r\n---\r\n\r\n# Windows\r\n\r\nWritten on a windows machine.\r\n",
    )
    .unwrap();
    h.engine.sync(None).await.unwrap();
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let read = call(
        peer,
        "read_engram",
        json!({"identifier": "windows", "domain": "eng"}),
    )
    .await
    .unwrap();
    let content = read["markdown"].as_str().unwrap();
    assert!(!content.contains('\r'), "{content:?}");
    assert!(
        content.contains("Written on a windows machine.\n"),
        "{content:?}"
    );

    call(
        peer,
        "edit_engram",
        json!({
            "identifier": "windows",
            "domain": "eng",
            "operation": "append",
            "content": "Edited over MCP.",
            "expected_checksum": read["checksum"],
        }),
    )
    .await
    .unwrap();
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(!on_disk.contains('\r'), "{on_disk:?}");
    assert!(on_disk.contains("Edited over MCP."), "{on_disk:?}");
}

/// The settings page an agent sees names no operator key: not in a `key`
/// field, not in a doc line, not in the unknown-key error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_lists_no_operator_setting() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let operator: Vec<&str> = crystalline_service::settings::registry()
        .iter()
        .filter(|s| s.operator_only)
        .map(|s| s.key)
        .collect();
    assert_eq!(operator.len(), 37);

    let out = call(peer, "configure", json!({})).await.unwrap();
    let keys: Vec<&str> = out["settings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys.len(), 18, "{keys:?}");
    assert!(keys.contains(&"github.enabled") && keys.contains(&"search.salience_weight"));
    assert!(
        keys.contains(&"service.response_format"),
        "the one service key an agent keeps: {keys:?}"
    );
    let text = out.to_string();
    for key in &operator {
        assert!(!keys.contains(key), "{key} is listed");
        assert!(
            !text.contains(key),
            "{key} is named somewhere in the page: {text}"
        );
    }

    let unknown = call(peer, "configure", json!({ "set": { "zzz.bogus": "x" } }))
        .await
        .unwrap_err();
    assert!(unknown.contains("github.enabled"), "{unknown}");
    for key in &operator {
        assert!(!unknown.contains(key), "{key} leaked into {unknown}");
    }
}

/// A set or an unset of an operator key is refused with one sentence that
/// carries no value, and a call that mixes an operator key with an ordinary
/// one applies nothing at all. An ordinary key alone still sets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_refuses_an_operator_setting_and_applies_nothing() {
    let h = Harness::new(&["eng"]).await;
    let config_path = h.root.join("config.yaml");
    let before = std::fs::read_to_string(&config_path).unwrap();
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    for args in [
        json!({ "set": { "service.http": "0.0.0.0:7411" } }),
        json!({ "unset": ["auth.mcp"] }),
        json!({ "set": { "search.salience_weight": "0.25", "auth.oidc.client_secret": "mk-secret-4c1d" } }),
        json!({ "set": { "database.url": "postgres://mk-user-4c1d@mk-host-4c1d/db" }, "unset": ["recall.limit"] }),
        json!({ "set": { "automation.evolve_threshold": "1" } }),
        json!({ "unset": ["automation.evolve_threshold"] }),
        json!({ "set": { "github.api_url": "https://mk-ghes-4c1d.invalid/api/v3" }, "connect": "github" }),
    ] {
        let result = call_result(peer, "configure", args.clone()).await;
        assert_eq!(result.is_error, Some(true), "{args}");
        let text = result_text(&result);
        assert_eq!(
            text, "This setting is changed only with the crystalline CLI.",
            "{args}"
        );
        assert!(!text.contains("mk-") && !text.contains("0.25") && !text.contains("0.0.0.0"));
    }
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        before,
        "nothing was written"
    );

    let weight = |out: &Value| {
        out["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == "search.salience_weight")
            .unwrap()
            .clone()
    };
    let out = call(peer, "configure", json!({})).await.unwrap();
    assert_eq!(
        weight(&out)["source"],
        json!("default"),
        "the ordinary key in the mixed call did not land"
    );

    let out = call(
        peer,
        "configure",
        json!({ "set": { "search.salience_weight": "0.25" } }),
    )
    .await
    .unwrap();
    assert_eq!(weight(&out)["value"], json!("0.25"));
}

const MANIFEST_HINT: &str = "This is the domain's MANIFEST: configure with domain lists what each key and section does, and sets the policy keys and rule overrides.";

/// A MANIFEST read over MCP says where its keys are explained and changed;
/// no other engram does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_manifest_read_points_at_configure_and_another_engram_does_not() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let manifest = call(
        peer,
        "read_engram",
        json!({ "identifier": "manifest", "domain": "eng" }),
    )
    .await
    .unwrap();
    assert_eq!(manifest["configure"], MANIFEST_HINT, "{manifest}");
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Notes", "content": "Plain notes." }),
    )
    .await
    .unwrap();
    let other = call(
        peer,
        "read_engram",
        json!({ "identifier": "notes", "domain": "eng" }),
    )
    .await
    .unwrap();
    assert!(other.get("configure").is_none(), "{other}");
}

/// configure is not listed on a read-only instance, so nothing points at it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_instance_has_no_configure_hint() {
    let h = Harness::new_read_only(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let manifest = call(
        client.peer(),
        "read_engram",
        json!({ "identifier": "manifest", "domain": "eng" }),
    )
    .await
    .unwrap();
    assert!(manifest.get("configure").is_none(), "{manifest}");
}

/// configure's description carries the words an agent searches for when it
/// is asked to change how a domain behaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_configure_description_names_the_domain_triggers() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let description = tools
        .tools
        .iter()
        .find(|t| t.name == "configure")
        .unwrap()
        .description
        .as_deref()
        .unwrap_or_default()
        .to_string();
    for word in [
        "domain policies",
        "MANIFEST keys",
        "sharing",
        "direct",
        "proposal",
        "generated indexes",
        "rule overrides",
        ".crystalline.yaml",
        "severity",
        "read_only",
        "github.enabled",
        "the operator sets them with the crystalline CLI",
    ] {
        assert!(
            description.contains(word),
            "{word} missing from: {description}"
        );
    }
}

/// The read tools teach what a domain row's `read_only` means, and that it
/// is not the top-level `read_only` some answers carry for the instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_a_domain_rows_read_only() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    for name in ["list_domains", "browse_domain", "read_engram"] {
        let description = tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .unwrap()
            .description
            .as_deref()
            .unwrap_or_default()
            .to_string();
        assert!(
            description.contains("read_only: true"),
            "{name} names the mark: {description}"
        );
    }
}

/// The tool names `crystalline_core::desktop_extension::TOOLS` writes into
/// the Claude Desktop manifest's `"tools"` block, for both bundles. Only the
/// names are compared: the descriptions there are short hand-written
/// summaries.
fn desktop_manifest_tool_names() -> Vec<String> {
    crystalline_core::desktop_extension::TOOLS
        .iter()
        .map(|(name, _)| name.to_string())
        .collect()
}

/// `crystalline_core::desktop_extension::TOOLS`, the tools block of the
/// Claude Desktop manifest, names exactly the tools the binary lists. The
/// default configuration is what is compared: `github.enabled` is off, so the
/// six collaboration tools it gates are withheld here and are left out of
/// `TOOLS` too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_desktop_manifest_names_the_tools_a_default_install_lists() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let mut listed: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();
    listed.sort();
    let mut manifest = desktop_manifest_tool_names();
    manifest.sort();
    assert_eq!(
        manifest, listed,
        "crystalline_core::desktop_extension::TOOLS differs from the binary's tool list"
    );
}

// ---------------------------------------------------------------------------
// The close-folder hint on a write receipt
// ---------------------------------------------------------------------------

/// A `write_engram` call into `folder` of `eng`, returning the receipt.
async fn write_in(peer: &Peer<RoleClient>, folder: &str, title: &str) -> Value {
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "folder": folder, "title": title, "content": "A fact about the topic." }),
    )
    .await
    .unwrap()
}

fn assert_no_folder_hint(receipt: &Value) {
    assert!(receipt.get("close_folders").is_none(), "{receipt}");
    assert!(receipt.get("folder_guidance").is_none(), "{receipt}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_that_starts_a_folder_next_to_a_close_one_says_so() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let first = write_in(peer, "projects/atlas", "Roadmap").await;
    // The very first folder under `projects` has no sibling at all.
    assert_no_folder_hint(&first);
    write_in(peer, "projects/atlas", "Budget").await;
    let unrelated = write_in(peer, "projects/billing", "Invoices").await;
    assert_no_folder_hint(&unrelated);

    let started = write_in(peer, "projects/atlas-work", "Standup").await;
    assert_eq!(
        started["close_folders"],
        json!([{ "folder": "projects/atlas", "engrams": 2 }]),
        "{started}"
    );
    assert_eq!(
        started["folder_guidance"],
        "This write started a new folder next to existing folders with a close name. If it is the same topic, move the engram there with move_engram and keep one folder; if the topics differ, leave it."
    );

    // The second engram in the new folder does not start it.
    let second = write_in(peer, "projects/atlas-work", "Retro").await;
    assert_no_folder_hint(&second);
    // Nor does a write into a folder that already held engrams.
    let existing = write_in(peer, "projects/atlas", "Risks").await;
    assert_no_folder_hint(&existing);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_top_level_folder_is_compared_with_the_top_level_folders() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    write_in(peer, "meetings", "Kickoff").await;
    let started = write_in(peer, "meeting", "Weekly").await;
    assert_eq!(
        started["close_folders"],
        json!([{ "folder": "meetings", "engrams": 1 }]),
        "{started}"
    );
    // A deeper new level is compared at the first level the write created:
    // `meeting` exists now, so `meeting/notes/2026` creates `meeting/notes`,
    // which has no sibling.
    let deeper = write_in(peer, "meeting/notes/2026", "Planning").await;
    assert_no_folder_hint(&deeper);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_overwrite_never_carries_the_folder_hint() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    write_in(peer, "atlas", "Roadmap").await;
    write_in(peer, "atlas-work", "Standup").await;
    let replaced = call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "folder": "atlas-work",
            "title": "Standup",
            "content": "A new body.",
            "overwrite": true
        }),
    )
    .await
    .unwrap();
    assert_eq!(replaced["action"], "written", "{replaced}");
    assert_no_folder_hint(&replaced);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_review_mode_the_folder_hint_sees_the_callers_own_drafts() {
    let h = Harness::build_tweaked(&["eng"], false, true, |cfg, _| {
        cfg.domains.get_mut("eng").unwrap().review = Some(ReviewMode::Overlay);
    })
    .await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let first = write_in(peer, "atlas", "Roadmap").await;
    assert_eq!(first["draft"], true, "{first}");
    write_in(peer, "atlas", "Budget").await;
    assert!(
        !h.root.join("eng/atlas").exists(),
        "the drafts did not move the tree"
    );
    let started = write_in(peer, "atlas-work", "Standup").await;
    assert_eq!(
        started["close_folders"],
        json!([{ "folder": "atlas", "engrams": 2 }]),
        "{started}"
    );
    let second = write_in(peer, "atlas-work", "Retro").await;
    assert_no_folder_hint(&second);
}

/// write_engram's copy names the close_folders receipt key and the verb that
/// acts on it; evolve_engrams' copy names V112.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_descriptions_teach_close_folders_and_v112() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let description = |name: &str| {
        tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .and_then(|t| t.description.as_deref())
            .unwrap_or_default()
            .to_string()
    };
    let write = description("write_engram");
    assert!(
        write.contains("close_folders") && write.contains("move_engram"),
        "write_engram names the hint: {write}"
    );
    let evolve = description("evolve_engrams");
    assert!(
        evolve.contains("V112") && evolve.contains("close names"),
        "evolve_engrams names V112: {evolve}"
    );
}

/// Over MCP, `evolve_ack V112` on an engram that is not the row's anchor
/// records the pair its folder is in, and `remove V112` on the anchor (the
/// engram the queue row names) takes it back from there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v112_ack_off_the_anchor_is_recorded_for_its_pair_and_removed_from_the_anchor() {
    let h = Harness::new(&["eng"]).await;
    for path in ["meeting/kickoff", "meetings/a", "meetings/b", "meetings/c"] {
        let abs = h.root.join(format!("eng/{path}.md"));
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(
            abs,
            format!(
                "---\ntype: engram\ntitle: {path}\npermalink: {path}\ntags:\n  - work\nstatus: stable\nrecorded_at: 2026-07-25\n---\n\nWhat {path} holds.\n\n- [fact] one line\n- [fact] two lines\n"
            ),
        )
        .unwrap();
    }
    h.engine.sync(None).await.unwrap();
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let ack = |identifier: &str, value: &str| {
        json!({
            "domain": "eng",
            "identifier": identifier,
            "operation": "set_frontmatter",
            "key": "evolve_ack",
            "value": value,
        })
    };

    let recorded = call(
        peer,
        "edit_engram",
        ack("meetings/a", "V112 not the same topic"),
    )
    .await
    .unwrap();
    assert_eq!(
        recorded["evolve_ack"]["scope"], "meeting, meetings",
        "{recorded}"
    );
    let removed = call(peer, "edit_engram", ack("meeting/kickoff", "remove V112"))
        .await
        .unwrap();
    assert_eq!(removed["evolve_ack_removed"], "V112", "{removed}");
    assert_eq!(
        removed["evolve_ack_removed_from"],
        json!(["meetings/a"]),
        "{removed}"
    );
    let a = std::fs::read_to_string(h.root.join("eng/meetings/a.md")).unwrap();
    assert!(!a.contains("evolve_ack"), "{a}");
}

/// Turn `domain`'s Reflection on in a [`Harness`]: the MANIFEST gains
/// `reflection: on` and the engine reads it again.
async fn switch_reflection_on(h: &Harness, domain: &str) {
    let path = h.root.join(domain).join("MANIFEST.md");
    let manifest = std::fs::read_to_string(&path)
        .unwrap()
        .replace("status: current\n", "status: current\nreflection: on\n");
    std::fs::write(&path, manifest).unwrap();
    h.engine.sync(None).await.unwrap();
}

/// V1: the reflection tools are listed on every instance and refuse at call
/// time on a domain whose Reflection is off, naming the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_reflection_tools_refuse_while_reflection_is_off() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    for (tool, args) in [
        ("reflect", json!({ "domains": ["eng"] })),
        ("read_reflection", json!({ "domain": "eng" })),
        (
            "read_reflection",
            json!({ "domain": "eng", "query": "night" }),
        ),
        // The gate goes before the argument checks.
        ("read_reflection", json!({ "domain": "eng", "query": "" })),
        (
            "read_reflection",
            json!({ "domain": "eng", "query": "night", "search_type": "title" }),
        ),
        (
            "write_reflection",
            json!({ "domain": "eng", "path": "a.md", "markdown": "# A\n" }),
        ),
        (
            "discuss",
            json!({ "domain": "eng", "path": "a.md", "section": "x", "text": "hi" }),
        ),
    ] {
        // A call-time refusal (V1), not a protocol error.
        let result = serde_json::to_value(call_result(peer, tool, args).await).unwrap();
        assert_eq!(result["isError"], true, "{tool}: {result}");
        let text = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            text.contains("Reflection is off for 'eng'"),
            "{tool}: {text}"
        );
    }
}

/// The round trip an agent makes: write with sources, read back, the queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_writes_reads_and_works_the_reflection_over_mcp() {
    let h = Harness::new(&["eng"]).await;
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Deploy", "content": "- [fact] deploys run at night #eng" }),
    )
    .await
    .unwrap();
    let written = call(
        peer,
        "write_reflection",
        json!({
            "domain": "eng",
            "path": "guides/deploying.md",
            "markdown": "# Deploying\n\n## Night deploys\n\nDeploys run at night.\n",
            "sources": { "Night deploys": ["deploy"], "_top": [] },
        }),
    )
    .await
    .unwrap();
    assert_eq!(written["created"], true, "{written}");
    assert_eq!(written["curated"], true, "{written}");
    let tree = call_text(peer, "read_reflection", json!({ "domain": "eng" }))
        .await
        .unwrap();
    assert!(tree.contains("guides/deploying.md"), "{tree}");
    let queue = call_text(peer, "reflect", json!({ "domains": ["eng"] }))
        .await
        .unwrap();
    assert_eq!(queue_total(&queue), 0, "{queue}");
}

/// R57: read_reflection with a query answers section hits, never a score, and
/// refuses a call that names a path too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_reflection_with_a_query_answers_section_hits() {
    let h = Harness::new(&["eng"]).await;
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_reflection",
        json!({
            "domain": "eng",
            "path": "guides/deploying.md",
            "markdown": "# Deploying\n\n## Night deploys\n\nDeploys run at night.\n\n## Rollback\n\nRoll back with the script.\n",
        }),
    )
    .await
    .unwrap();
    let found = call_text(
        peer,
        "read_reflection",
        json!({ "domain": "eng", "query": "night", "search_type": "text" }),
    )
    .await
    .unwrap();
    assert!(
        found.contains(r#""mode":"text""#),
        "the mode that ran: {found}"
    );
    assert!(
        found.contains("Night deploys") && !found.contains("Rollback"),
        "{found}"
    );
    assert!(!found.contains("score"), "{found}");
    // An argument error is a protocol error, like write_reflection's.
    let both = call(
        peer,
        "read_reflection",
        json!({ "domain": "eng", "path": "guides/deploying.md", "query": "night" }),
    )
    .await
    .unwrap_err();
    assert!(both.contains("not both"), "{both}");
}

/// Open point 1 (approved): an agent changes one section of a reflection the
/// way it changes one section of an engram, and the section keeps its id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_edits_one_section_of_a_reflection_over_mcp() {
    let h = Harness::new(&["eng"]).await;
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_reflection",
        json!({ "domain": "eng", "path": "a.md", "markdown": "# A\n\n## One\n\nFirst.\n\n## Two\n\nSecond.\n" }),
    )
    .await
    .unwrap();
    let before = std::fs::read_to_string(h.root.join("eng/reflections/a.md")).unwrap();
    let id = crystalline_core::reflection::split_sections(&before)[2]
        .id
        .clone()
        .unwrap();
    let edited = call(
        peer,
        "write_reflection",
        json!({ "domain": "eng", "path": "a.md", "operation": "replace_section", "section": "## Two", "content": "Second, revised." }),
    )
    .await
    .unwrap();
    assert_eq!(edited["ids_assigned"], json!([]), "{edited}");
    let after = std::fs::read_to_string(h.root.join("eng/reflections/a.md")).unwrap();
    assert!(
        after.contains(&format!("## Two\n<!-- r:{id} -->\n\nSecond, revised.\n")),
        "{after}"
    );
    assert!(
        after.contains("## One\n<!-- r:") && after.contains("First."),
        "the other section is untouched: {after}"
    );
}

/// The refusal text a reflection tool call comes back with, asserting it is
/// a call-time refusal (`isError`), never a protocol error.
async fn reflection_refusal(peer: &Peer<RoleClient>, tool: &str, args: Value) -> String {
    let result = serde_json::to_value(call_result(peer, tool, args).await).unwrap();
    assert_eq!(result["isError"], true, "{tool}: {result}");
    result
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A domain with `read_only: on` keeps its Reflection readable, and a write
/// or a thread comes back as a call-time refusal naming the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_domain_refuses_reflection_writes_at_call_time() {
    let h = Harness::new(&["eng"]).await;
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_reflection",
        json!({ "domain": "eng", "path": "a.md", "markdown": "# A\n\n## One\n\nText.\n" }),
    )
    .await
    .unwrap();
    let path = h.root.join("eng/MANIFEST.md");
    let manifest = std::fs::read_to_string(&path)
        .unwrap()
        .replace("reflection: on\n", "reflection: on\nread_only: on\n");
    std::fs::write(&path, manifest).unwrap();
    h.engine.sync(None).await.unwrap();
    for (tool, args) in [
        (
            "write_reflection",
            json!({ "domain": "eng", "path": "a.md", "markdown": "# A\n\n## One\n\nOther.\n" }),
        ),
        (
            "discuss",
            json!({ "domain": "eng", "path": "a.md", "section": "One", "text": "question: still true?" }),
        ),
    ] {
        let text = reflection_refusal(peer, tool, args).await;
        assert!(
            text.contains("'eng' is read-only; its owner or a manager switches read_only off"),
            "{tool}: {text}"
        );
    }
    let page = call(
        peer,
        "read_reflection",
        json!({ "domain": "eng", "path": "a.md" }),
    )
    .await
    .unwrap();
    assert!(
        page["markdown"]
            .as_str()
            .is_some_and(|m| m.contains("Text.")),
        "{page}"
    );
}

/// Every state the Reflection gate refuses in reaches the agent as a
/// call-time refusal with its own sentence: an engram still waiting in
/// reflections/, a GitHub domain with no home, a home on another server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_reflection_gate_states_are_call_time_refusals() {
    // Pending: an engram lives in reflections/ when the switch goes on.
    let h = Harness::new(&["eng"]).await;
    std::fs::create_dir_all(h.root.join("eng/reflections")).unwrap();
    std::fs::write(
        h.root.join("eng/reflections/old.md"),
        "---\ntype: engram\ntitle: Old\npermalink: reflections/old\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Old\n\n- [fact] old\n",
    )
    .unwrap();
    // Indexed as an engram first, then the switch goes on.
    h.engine.sync(None).await.unwrap();
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let text =
        reflection_refusal(client.peer(), "read_reflection", json!({ "domain": "eng" })).await;
    assert!(
        text.contains("Reflection for 'eng' waits until these engrams leave reflections/"),
        "{text}"
    );

    // Homeless: a GitHub team domain whose Reflection has no home yet.
    let h = Harness::build_tweaked(&["eng"], false, true, |cfg, _| {
        cfg.domains.get_mut("eng").unwrap().origin = Some(crystalline_core::config::OriginConfig {
            repo: "acme/kb".into(),
            path: None,
            branch: None,
            poll_secs: None,
        });
    })
    .await;
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let text = reflection_refusal(client.peer(), "reflect", json!({ "domains": ["eng"] })).await;
    assert!(text.contains("its Reflection has no home yet"), "{text}");

    // Elsewhere: the MANIFEST names another server as the home.
    let h = Harness::new(&["eng"]).await;
    let path = h.root.join("eng/MANIFEST.md");
    let manifest = std::fs::read_to_string(&path).unwrap().replace(
        "status: current\n",
        "status: current\nreflection: on\nreflection_home: https://team.example.com\n",
    );
    std::fs::write(&path, manifest).unwrap();
    h.engine.sync(None).await.unwrap();
    let (client, _server) = h.connect().await;
    let text = reflection_refusal(
        client.peer(),
        "discuss",
        json!({ "domain": "eng", "path": "a.md", "section": "x", "text": "hi" }),
    )
    .await;
    assert!(
        text.contains("this domain's Reflection lives at https://team.example.com"),
        "{text}"
    );
}

/// `add_domain` refuses a name that differs from a registered domain only in
/// letter case, for a folder and for a virtual domain, and says why in the
/// error an agent reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_domain_refuses_a_name_that_differs_only_in_case() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    for args in [
        json!({ "domain": "ENG", "virtual": true }),
        json!({ "domain": "Eng" }),
    ] {
        let err = call(client.peer(), "add_domain", args.clone())
            .await
            .expect_err("a case twin is refused");
        assert!(err.contains("only in letter case"), "{args}: {err}");
    }
}

/// A filter-only search dates its hits for the web listing, but the tool's
/// rows keep one shape: no hit carries `recorded_at`, dated or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_filter_only_search_keeps_its_rows_undated_for_the_agent() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Alpha", "content": "Alpha knowledge" }),
    )
    .await
    .unwrap();
    let text = call_text(peer, "search_engrams", json!({ "domains": ["eng"] }))
        .await
        .unwrap();
    let page: serde_json::Value = serde_json::from_str(&text).unwrap();
    let hits = page["hits"].as_array().unwrap();
    assert!(!hits.is_empty(), "{page}");
    assert!(
        hits.iter().all(|hit| hit.get("recorded_at").is_none()),
        "{page}"
    );
}

/// reflect only reads the queue: a call that sends what write_reflection's
/// settle takes is refused with the arguments named and the tool that
/// settles, instead of answering the queue as if it had settled. A
/// `_`-prefixed protocol key passes, and the schema stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reflect_refuses_arguments_it_does_not_take() {
    let h = Harness::new(&["eng"]).await;
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    let err = reflection_refusal(
        peer,
        "reflect",
        json!({ "domains": ["eng"], "action": "settle", "sections": ["aaaa1111"], "outcome": "kept" }),
    )
    .await;
    assert!(
        err.contains("`action`, `outcome`, `sections`")
            && err.contains("write_reflection")
            && err.contains("action settle"),
        "{err}"
    );
    let taken = serde_json::to_value(
        call_result(
            peer,
            "reflect",
            json!({ "domains": ["eng"], "kinds": ["feedback"], "limit": 5, "page": 1, "_meta": {} }),
        )
        .await,
    )
    .unwrap();
    assert_ne!(
        taken["isError"], true,
        "every argument reflect takes, and a protocol key: {taken}"
    );
    let tools = peer.list_tools(Default::default()).await.unwrap();
    let reflect = tools.tools.iter().find(|t| t.name == "reflect").unwrap();
    let schema = serde_json::to_value(&*reflect.input_schema).unwrap();
    assert!(schema["properties"]["domains"].is_object(), "{schema}");
    assert!(schema.get("additionalProperties").is_none(), "{schema}");
}

/// The path is inside reflections/ already; a write that repeats the
/// folder is refused with the corrected path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_reflection_refuses_a_path_that_repeats_the_folder() {
    let h = Harness::new(&["eng"]).await;
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let err = call(
        client.peer(),
        "write_reflection",
        json!({ "domain": "eng", "path": "reflections/guides/a.md", "markdown": "# A\n" }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("drop the reflections/ prefix") && err.contains("'guides/a.md'"),
        "{err}"
    );
}

/// An agent's curated write over MCP owes no feedback on the intro it wrote
/// before the first `##`, with no `_top` source named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_curated_write_over_mcp_owes_no_feedback_on_its_intro() {
    let h = Harness::new(&["eng"]).await;
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({ "domain": "eng", "title": "Deploy", "content": "- [fact] deploys run at night #eng" }),
    )
    .await
    .unwrap();
    let written = call(
        peer,
        "write_reflection",
        json!({
            "domain": "eng",
            "path": "guides/deploying.md",
            "markdown": "# Deploying\n\nFor new people.\n\n## Night deploys\n\nDeploys run at night.\n",
            "sources": { "Night deploys": ["deploy"] },
        }),
    )
    .await
    .unwrap();
    assert_eq!(written["curated"], true, "{written}");
    let queue = call_text(peer, "reflect", json!({ "domains": ["eng"] }))
        .await
        .unwrap();
    assert_eq!(queue_total(&queue), 0, "{queue}");
}

/// The `total` of a reflect answer, TOON (the list encoding a session gets
/// by default) or JSON.
fn queue_total(answer: &str) -> i64 {
    if let Ok(value) = serde_json::from_str::<Value>(answer) {
        return value["total"].as_i64().expect("a total");
    }
    answer
        .lines()
        .find_map(|line| line.strip_prefix("total:"))
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("no total in {answer}"))
}

/// D3 and D4 over edit_engram: a heading holding `>` is found whole, a
/// same-level block lands after the target's body with the receipt saying so,
/// and a miss lists the headings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_engram_addresses_every_heading_and_keeps_a_body_with_its_heading() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_engram",
        json!({
            "domain": "eng",
            "title": "Dev notes",
            "content": "## Crystalline dev: schemars Option<Map>/Option<Vec>\n\nOld body.\n\n## Errors\n\nCodes.\n",
        }),
    )
    .await
    .unwrap();
    let edited = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "dev-notes",
            "domain": "eng",
            "operation": "insert_after_section",
            "section": "## Crystalline dev: schemars Option<Map>/Option<Vec>",
            "content": "## Limits\n\nTen per second.",
        }),
    )
    .await
    .unwrap();
    assert_eq!(edited["placed_after_section"], true, "{edited}");
    let text = std::fs::read_to_string(h.root.join("eng/dev-notes.md")).unwrap();
    assert!(
        text.contains("Old body.\n\n## Limits\n\nTen per second.\n\n## Errors"),
        "{text}"
    );
    let plain = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "dev-notes",
            "domain": "eng",
            "operation": "insert_after_section",
            "section": "## Errors",
            "content": "More codes.",
        }),
    )
    .await
    .unwrap();
    assert!(plain.get("placed_after_section").is_none(), "{plain}");
    let miss = call(
        peer,
        "edit_engram",
        json!({
            "identifier": "dev-notes",
            "domain": "eng",
            "operation": "replace_section",
            "section": "## Nowhere",
            "content": "x",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        miss.contains("## Errors") && miss.contains("## Limits"),
        "{miss}"
    );
}

/// D3 and D4 over write_reflection: a section id names the section, and a
/// same-level block lands after the target's body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_reflection_finds_a_section_by_id_and_keeps_a_body_with_its_heading() {
    let h = Harness::new(&["eng"]).await;
    switch_reflection_on(&h, "eng").await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    call(
        peer,
        "write_reflection",
        json!({ "domain": "eng", "path": "a.md", "markdown": "# A\n\n## One\n\nFirst.\n\n## Two\n\nSecond.\n" }),
    )
    .await
    .unwrap();
    let before = std::fs::read_to_string(h.root.join("eng/reflections/a.md")).unwrap();
    let id = crystalline_core::reflection::split_sections(&before)[1]
        .id
        .clone()
        .unwrap();
    let edited = call(
        peer,
        "write_reflection",
        json!({ "domain": "eng", "path": "a.md", "operation": "insert_after_section", "section": id, "content": "## Between\n\nNew." }),
    )
    .await
    .unwrap();
    assert_eq!(edited["placed_after_section"], true, "{edited}");
    let text = std::fs::read_to_string(h.root.join("eng/reflections/a.md")).unwrap();
    assert!(
        text.contains("First.\n\n## Between\n<!-- r:") && text.contains("\n\nNew.\n\n## Two\n"),
        "{text}"
    );
    let miss = call(
        peer,
        "write_reflection",
        json!({ "domain": "eng", "path": "a.md", "operation": "replace_section", "section": "## Nowhere", "content": "x" }),
    )
    .await
    .unwrap_err();
    assert!(miss.contains("## One") && miss.contains("## Two"), "{miss}");
}

/// `write_reflection` says in one sentence what `insert_after_section` does
/// with content that opens with a heading, as `edit_engram` does (spec D3).
#[tokio::test]
async fn the_write_reflection_description_names_placed_after_section() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let description = tools
        .tools
        .iter()
        .find(|t| t.name == "write_reflection")
        .and_then(|t| t.description.as_deref())
        .unwrap_or("");
    assert!(
        description.contains(
            "unless the content opens with a heading of the section's own level or a higher one: \
             then it goes after the whole section and the receipt says placed_after_section"
        ),
        "{description}"
    );
}

// --- no answer has a top-level `content` key (issue #237) -------------------

/// Hosted ChatGPT shows `{}` for a tool result whose JSON text has a
/// top-level `content` key (issue #237), so no tool answer may carry one:
/// `read_engram` names its text `markdown`, as `read_reflection` does.
///
/// **What this covers.** Every tool the server lists is called once with
/// representative arguments on both transports, and the text block is checked
/// for a top-level `content` key whether it is JSON or TOON. A tool the table
/// below does not name fails the test, so a tool added later has to be
/// looked at here before it ships. A tool the harness cannot answer in full
/// (it needs a team, a provisioning source or a connected account) is called
/// with arguments it refuses: the refusal text must hold no `content` key
/// either, and its success shape is pinned by the tool's own tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_tool_answer_has_a_top_level_content_key() {
    for http in [false, true] {
        for pin_json in [true, false] {
            let h = Harness::build(&["eng"], false, pin_json).await;
            let (client, _server) = if http {
                h.connect_http().await
            } else {
                h.connect().await
            };
            let peer = client.peer();
            for (title, body) in [
                (
                    "Alpha",
                    "- [decision] we chose alpha #core\n- [fact] it is fast #core\n- [lesson] measure first #core",
                ),
                (
                    "Beta",
                    "- [fact] beta exists #core\n- [fact] beta links alpha #core\n- [lesson] keep notes #core",
                ),
            ] {
                let receipt = call_text(
                    peer,
                    "write_engram",
                    json!({ "domain": "eng", "title": title, "content": body }),
                )
                .await
                .unwrap();
                assert!(!has_top_level_content(&receipt), "write_engram: {receipt}");
            }

            let tools = peer.list_tools(Default::default()).await.unwrap().tools;
            for tool in &tools {
                let name = tool.name.as_ref();
                let args = representative_args(name).unwrap_or_else(|| {
                    panic!(
                        "tool {name} has no representative arguments in \
                         no_tool_answer_has_a_top_level_content_key: add them, and keep its \
                         answer free of a top-level `content` key (issue #237)"
                    )
                });
                let mut params = CallToolRequestParams::new(name.to_string());
                if let Value::Object(map) = args {
                    params = params.with_arguments(map);
                }
                let Ok(result) = peer.call_tool(params).await else {
                    continue;
                };
                for block in serde_json::to_value(&result).unwrap()["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if let Some(text) = block["text"].as_str() {
                        assert!(
                            !has_top_level_content(text),
                            "{name} (http: {http}, json: {pin_json}) answered a top-level \
                             `content` key: {text}"
                        );
                    }
                }
            }
        }
    }
}

/// True when `text` is a JSON object with a `content` key, or a TOON object
/// with a `content` line at its top level.
fn has_top_level_content(text: &str) -> bool {
    match serde_json::from_str::<Value>(text.split_once("\n\n---\n").map_or(text, |(h, _)| h)) {
        Ok(Value::Object(map)) => map.contains_key("content"),
        Ok(_) => false,
        Err(_) => text
            .lines()
            .any(|line| line.starts_with("content:") || line.starts_with("content[")),
    }
}

/// Arguments that make each tool answer, or refuse, in a harness holding the
/// domain `eng` and the engrams `alpha` and `beta`. None for a tool this
/// table has not seen.
fn representative_args(tool: &str) -> Option<Value> {
    Some(match tool {
        "read_engram" => json!({ "identifier": "alpha", "domain": "eng" }),
        "search_engrams" => json!({ "query": "alpha" }),
        "build_context" => json!({ "url": "crystalline://eng/alpha" }),
        "recent_activity" => json!({}),
        "list_domains" => json!({ "include_routing": true }),
        "browse_domain" => json!({ "domain": "eng" }),
        "validate_engrams" => json!({ "domain": "eng" }),
        "infer_schema" => json!({ "domain": "eng" }),
        "vocabulary" => json!({ "domain": "eng" }),
        "evolve_engrams" => json!({ "domain": "eng" }),
        "skills" => json!({}),
        "configure" => json!({}),
        "reflect" => json!({ "domain": "eng", "action": "status" }),
        "read_reflection" => json!({ "domain": "eng" }),
        "discuss" => json!({ "domain": "eng", "action": "list" }),
        "edit_engram" => json!({
            "domain": "eng", "identifier": "beta", "operation": "append",
            "content": "- [fact] appended #core"
        }),
        "move_engram" => {
            json!({ "domain": "eng", "identifier": "beta", "destination": "notes/beta.md" })
        }
        "split_engram" => {
            json!({ "domain": "eng", "identifier": "alpha", "title": "Split Off", "observations": ["- [fact] it is fast #core"] })
        }
        "delete_engram" => json!({ "domain": "eng", "identifier": "gone" }),
        // Refused or minimal: each needs a team, a source or a connected
        // account this harness has none of.
        "write_engram" | "write_reflection" | "add_domain" | "remove_domain" | "update_domain"
        | "share_changes" | "origin_status" | "resolve_conflict" | "withdraw_proposal"
        | "discard_changes" | "provision" | "onboarding" | "connector" => json!({}),
        _ => return None,
    })
}

/// The Reflection tools teach pages that keep themselves current: the
/// descriptions are the tool-search corpus, so each new verb, item kind,
/// field and refusal is named where an agent looks for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_reflection_tools_teach_pages_that_keep_themselves_current() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let tools = client.peer().list_tools(Default::default()).await.unwrap();
    let tool = |name: &str| {
        tools
            .tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} is listed"))
            .clone()
    };
    let description = |name: &str| {
        tool(name)
            .description
            .as_deref()
            .unwrap_or_default()
            .to_string()
    };
    let schema = |name: &str| serde_json::to_string(&tool(name).input_schema).unwrap();

    let reflect = description("reflect");
    for needle in [
        "stale",
        "freshness",
        "changed_engrams",
        "owned_reconciled",
        "page_pact_changed",
        "pact_hash_changed",
        "owner_gone",
        "link_retired",
        "link_broken",
        "version",
        "action=reconciled",
    ] {
        assert!(
            reflect.contains(needle),
            "reflect lacks {needle}: {reflect}"
        );
    }
    let reflect_schema = schema("reflect");
    assert!(
        reflect_schema.contains("changed_engrams") && reflect_schema.contains("null"),
        "the stale parameter says when the count is unknown: {reflect_schema}"
    );

    let write = description("write_reflection");
    for needle in [
        "action reconciled",
        "outcome updated or unchanged",
        "version",
        "action retire",
        "action restore",
        "owner",
        "owned pages first and the owner last",
        "never deletes",
        "retire it instead",
        "owner: \"\"",
        "older period",
        "freshness",
        "follows",
        "does not write pact text",
        "does not change a page's freshness or follows",
        "answers in the thread",
    ] {
        assert!(
            write.contains(needle),
            "write_reflection lacks {needle}: {write}"
        );
    }
    assert!(
        reflect.contains("writes no pact text")
            && reflect.contains("a curator makes the change")
            && reflect.contains("an item on a pact file whose fix changes its text")
            && reflect.contains("moves no page that has its own page pact"),
        "reflect lacks the unattended run's pact rule: {reflect}"
    );
    let write_schema = schema("write_reflection");
    for needle in ["retire", "restore", "reconciled", "owner", "version"] {
        assert!(
            write_schema.contains(needle),
            "write_reflection's schema lacks {needle}"
        );
    }

    let read = description("read_reflection");
    for needle in [
        "freshness",
        "follows",
        "owner",
        "retired",
        "chain",
        "page pact",
    ] {
        assert!(
            read.contains(needle),
            "read_reflection lacks {needle}: {read}"
        );
    }
}

/// Every file under `dir`, with its text.
fn texts_under(dir: &Path) -> Vec<(std::path::PathBuf, String)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(texts_under(&path));
        } else if let Ok(text) = std::fs::read_to_string(&path) {
            out.push((path, text));
        }
    }
    out
}

/// A headless reflect run answers a person's thread through the MCP
/// `discuss` tool. Its entry is written as the agent's, read back from the
/// file as the agent's, and the thread then waits for people: the reflect
/// loop is not due for it any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_answer_over_mcp_is_the_agents_and_ends_the_loops_wait() {
    use crystalline_core::automation::Loop;
    use crystalline_service::params::{DiscussParams, WriteReflectionParams};
    use crystalline_service::{ReflectionCaller, Scope};

    let h = Harness::build_tweaked(&["eng"], false, true, |_, root| {
        std::fs::write(
            root.join("eng/MANIFEST.md"),
            "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\nreflection: on\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n",
        )
        .unwrap();
    })
    .await;
    h.engine
        .write_reflection(
            &WriteReflectionParams {
                domain: "eng".into(),
                path: "d.md".into(),
                markdown: Some("# D\n\n## Night deploys\n\nDeploys run at night.\n".into()),
                ..Default::default()
            },
            &ReflectionCaller::agent(Scope::Unrestricted, "claude-code", false),
        )
        .await
        .unwrap();
    let opened = h
        .engine
        .discuss(
            &DiscussParams {
                domain: "eng".into(),
                action: Some("open".into()),
                path: Some("d.md".into()),
                section: Some("Night deploys".into()),
                text: Some("Who decides this?".into()),
                ..Default::default()
            },
            &ReflectionCaller::person(Scope::Unrestricted, "jordi"),
        )
        .await
        .unwrap();
    let id = opened["id"].as_str().unwrap().to_string();
    let status = |engine: Arc<Engine>| async move {
        engine
            .automation_status(Loop::Reflect, &["eng".to_string()], &Scope::Unrestricted)
            .await
            .unwrap()["domains"][0]
            .clone()
    };
    let s = status(h.engine.clone()).await;
    assert_eq!(s["counts"]["waiting_for_the_agent"], 1, "{s}");
    assert_eq!(s["due"], true, "{s}");

    // The run's agent answers over MCP, as `crystalline reflect run` does.
    let (client, _server) = h.connect().await;
    let answered = call(
        client.peer(),
        "discuss",
        json!({
            "domain": "eng",
            "action": "answer",
            "path": "d.md",
            "thread": id,
            "text": "A person has to decide; I left it open for you."
        }),
    )
    .await
    .unwrap();
    assert_eq!(answered["waiting_on"], "people", "{answered}");

    // The flag survives the file: the entry reads back as the agent's.
    let entry = texts_under(&h.root.join("eng"))
        .into_iter()
        .flat_map(|(_, text)| text.lines().map(str::to_string).collect::<Vec<_>>())
        .find(|line| line.contains("I left it open for you."))
        .expect("the answer is in a file");
    assert!(entry.contains("(agent)"), "{entry}");
    h.engine.sync(None).await.unwrap();
    let s = status(h.engine.clone()).await;
    assert_eq!(s["counts"]["waiting_for_the_agent"], 0, "{s}");
    assert_eq!(s["due"], false, "{s}");
}
