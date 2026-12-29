//! Task 13: a shared domain on a connected server is shared, proposed,
//! updated and settled from this machine exactly as a local shared domain
//! is. The six collaboration tools and `configure` with a mounted domain go
//! to the server that holds it, which decides every right with the
//! connected account's scope.
//!
//! The server here has GitHub collaboration on and the team domain `common`
//! connected to `acme/common` on an in-memory forge
//! ([`Options::with_forge`]).

use std::time::{Duration, Instant};

use crystalline_service::Scope;
use crystalline_service::mcp::McpServer;
use rmcp::RoleClient;
use rmcp::RoleServer;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{Peer, RunningService};
use serde_json::{Value, json};

use crate::fixture::{Options, Play, RemoteServer};
use crate::local::LocalMachine;
use crate::parity::Wire;

async fn connect(
    server: McpServer,
) -> (
    RunningService<RoleClient, ()>,
    RunningService<RoleServer, McpServer>,
) {
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let task = tokio::spawn(async move { rmcp::serve_server(server, server_io).await });
    let client = rmcp::serve_client((), client_io).await.unwrap();
    (client, task.await.unwrap().unwrap())
}

/// One tool call: the whole first text block, or the error text.
async fn call_text(peer: &Peer<RoleClient>, tool: &str, args: Value) -> Result<String, String> {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Value::Object(map) = args {
        params = params.with_arguments(map);
    }
    let result = peer.call_tool(params).await.map_err(|e| e.to_string())?;
    let v = serde_json::to_value(&result).unwrap();
    let text = v
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if v["isError"] == true {
        return Err(text);
    }
    Ok(text)
}

/// [`call_text`], the receipt parsed as JSON and any trailer left off.
async fn call(peer: &Peer<RoleClient>, tool: &str, args: Value) -> Result<Value, String> {
    let text = call_text(peer, tool, args).await?;
    let payload = text
        .split_once("\n\n---\n")
        .map_or(text.as_str(), |(head, _)| head)
        .to_string();
    Ok(serde_json::from_str(&payload).unwrap_or(Value::String(payload)))
}

/// A server with `common` on its forge, and a machine connected to it as
/// `account` with every offered domain mounted.
async fn connected(account: &str) -> (RemoteServer, LocalMachine) {
    let server = RemoteServer::start(Options::TOKENS.with_forge()).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", account).await;
    machine.mount();
    (server, machine)
}

/// A new engram in `common`, written through the mount.
async fn write_added(peer: &Peer<RoleClient>) -> Value {
    call(
        peer,
        "write_engram",
        json!({
            "domain": "common",
            "title": "Added Note",
            "content": "- [fact] written on a connected machine",
        }),
    )
    .await
    .unwrap()
}

/// The ctl requests for `tool` the server received.
fn tool_requests(server: &RemoteServer, tool: &str) -> Vec<Value> {
    server
        .ctl_requests()
        .into_iter()
        .filter(|r| r["cmd"] == "tool" && r["tool"] == tool)
        .collect()
}

#[tokio::test]
async fn origin_status_on_a_mounted_domain_answers_the_servers_status() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    write_added(client.peer()).await;
    let status = call(
        client.peer(),
        "origin_status",
        json!({ "domain": "common", "detail": true }),
    )
    .await
    .unwrap();
    let text = status.to_string();
    assert!(text.contains("added-note.md"), "{text}");
    assert_eq!(status["domains"][0]["domain"], "common", "{status}");
    assert_eq!(tool_requests(&server, "origin_status").len(), 1);
}

#[tokio::test]
async fn share_changes_on_a_mounted_domain_proposes_on_the_server() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    write_added(client.peer()).await;
    let shared = call(
        client.peer(),
        "share_changes",
        json!({ "domain": "common", "title": "Share from a connected machine" }),
    )
    .await
    .unwrap();
    assert_eq!(shared["outcome"], "proposed", "{shared}");
    assert_eq!(shared["added"], json!(["added-note.md"]), "{shared}");
    let url = shared["url"].as_str().unwrap();
    let on_server = server
        .engine
        .origin_status(Some("common"), false, false, &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(
        on_server.to_string().contains(url),
        "the server holds the open proposal: {on_server}"
    );
    let request = &tool_requests(&server, "share_changes")[0];
    assert_eq!(request["args"]["domain"], "common", "{request}");
    assert!(
        machine.engine.config().domains.get("common").is_none(),
        "nothing was registered here"
    );
}

/// Final review (Task 13 deferred): under a name clash the server's
/// `common` is `common-acme` here, and a share and a status on it answer
/// with this machine's name, never the server's.
#[tokio::test]
async fn share_and_status_on_a_suffixed_mount_answer_with_the_local_name() {
    let server = RemoteServer::start(Options::TOKENS.with_forge()).await;
    let machine = LocalMachine::start_with_locals(&["common"]).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount();
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    call(
        client.peer(),
        "write_engram",
        json!({
            "domain": "common-acme",
            "title": "Added Note",
            "content": "- [fact] written on a connected machine",
        }),
    )
    .await
    .unwrap();

    let status = call(
        client.peer(),
        "origin_status",
        json!({ "domain": "common-acme", "detail": true }),
    )
    .await
    .unwrap();
    assert_eq!(status["domains"][0]["domain"], "common-acme", "{status}");
    assert!(status.to_string().contains("added-note.md"), "{status}");

    let shared = call(
        client.peer(),
        "share_changes",
        json!({ "domain": "common-acme", "title": "Share from a clashing machine" }),
    )
    .await
    .unwrap();
    assert_eq!(shared["outcome"], "proposed", "{shared}");
    let request = &tool_requests(&server, "share_changes")[0];
    assert_eq!(
        request["args"]["domain"], "common",
        "the server's name: {request}"
    );
    // The answers name this machine's domain, never the server's bare name.
    for answer in [&status, &shared] {
        let text = answer.to_string();
        assert!(
            !text.contains("\"common\"") && !text.contains("'common'"),
            "{text}"
        );
    }
}

/// A client that cannot put a question to its person is not asked on a
/// direct session either: the discard goes ahead, on the server.
#[tokio::test]
async fn discard_changes_on_a_mounted_domain_discards_on_the_server() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    write_added(client.peer()).await;
    assert!(server.file("common", "added-note.md").exists());
    let discarded = call(
        client.peer(),
        "discard_changes",
        json!({ "domain": "common", "paths": ["added-note.md"] }),
    )
    .await
    .unwrap();
    assert!(
        discarded.to_string().contains("added-note.md"),
        "{discarded}"
    );
    assert!(!server.file("common", "added-note.md").exists());
}

/// A `discard_changes` call from a 2026-07-28 peer that can ask its person.
fn modern_discard(id: u32, extra: Value) -> Value {
    let mut params = json!({
        "name": "discard_changes",
        "arguments": { "domain": "common", "paths": ["added-note.md"] },
    });
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": { "elicitation": { "form": {} } },
        "io.modelcontextprotocol/clientInfo": { "name": "collab-test", "version": "1.0.0" },
    });
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
}

/// As on a direct session, a peer that can ask is asked first, in the
/// server's words about the change; the box is checked, so Accept alone
/// discards, and nothing is discarded before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discard_changes_on_a_mounted_domain_asks_locally_first() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    write_added(client.peer()).await;
    let mut wire = Wire::over(McpServer::new(machine.engine.clone()));
    let first = wire.call(modern_discard(1, json!({}))).await;
    assert_eq!(
        first["result"]["resultType"],
        json!("input_required"),
        "{first}"
    );
    let question = &first["result"]["inputRequests"]["confirm"]["params"];
    let message = question["message"].as_str().unwrap();
    assert!(
        message.starts_with("On acme: Undo 1 unshared change in 'common'?"),
        "{message}"
    );
    assert!(message.contains("added-note.md"), "{message}");
    assert_eq!(
        question["requestedSchema"]["properties"]["confirm"]["default"],
        json!(true),
        "the box is checked, as on a direct session: {question}"
    );
    assert!(server.file("common", "added-note.md").exists());
    let state = first["result"]["requestState"]
        .as_str()
        .unwrap()
        .to_string();
    let done = wire
        .call(modern_discard(
            2,
            json!({
                "inputResponses": { "confirm": { "action": "accept", "content": {} } },
                "requestState": state,
            }),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    assert!(!server.file("common", "added-note.md").exists());
}

/// `configure` with a mounted domain is the server's, under its manager
/// rule: an admin there changes how the domain shares, a reader is refused
/// in the server's words.
#[tokio::test]
async fn configure_on_a_mounted_domain_changes_sharing_for_a_manager_and_refuses_a_reader() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let view = call(client.peer(), "configure", json!({ "domain": "common" }))
        .await
        .unwrap();
    assert_eq!(view["domain"], "common", "{view}");
    let changed = call(
        client.peer(),
        "configure",
        json!({ "domain": "common", "set": { "sharing": "direct" } }),
    )
    .await
    .unwrap();
    assert_eq!(changed["domain"], "common", "{changed}");
    let manifest = std::fs::read_to_string(server.file("common", "MANIFEST.md")).unwrap();
    assert!(manifest.contains("sharing: direct"), "{manifest}");

    let reader = LocalMachine::start(false).await;
    reader.connect(&server, "acme", "looker").await;
    reader.mount();
    let (looker, _l) = connect(McpServer::new(reader.engine.clone())).await;
    let refused = call(
        looker.peer(),
        "configure",
        json!({ "domain": "common", "set": { "sharing": "proposal" } }),
    )
    .await
    .unwrap_err();
    let token = server.token_for("looker").await;
    let (_, direct) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "tool", "tool": "configure",
                    "args": { "domain": "common", "set": { "sharing": "proposal" } } }),
        )
        .await;
    assert_eq!(json!(refused), direct["error"], "{direct}");
    let manifest = std::fs::read_to_string(server.file("common", "MANIFEST.md")).unwrap();
    assert!(
        manifest.contains("sharing: direct"),
        "unchanged: {manifest}"
    );
}

/// Task 15: a bare `configure` over remote ctl is the server's settings
/// page, a read open to any account as over a direct connection; a change
/// is the server's admin rule's to decide.
#[tokio::test]
async fn configure_over_remote_ctl_without_a_domain_reads_and_gates_a_change() {
    let server = RemoteServer::start(Options::TOKENS.with_forge()).await;
    let token = server.token_for("looker").await;
    let (_, read) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "tool", "tool": "configure", "args": {} }),
        )
        .await;
    assert_eq!(read["ok"], true, "{read}");
    assert!(read["data"]["settings"].is_array(), "{read}");
    let (_, change) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "tool", "tool": "configure",
                    "args": { "set": { "github.enabled": "false" } } }),
        )
        .await;
    assert_eq!(change["ok"], false, "{change}");
    assert!(server.engine.github_enabled(), "nothing changed");
}

/// An account that may only read the domain there is refused by the
/// server, in the very words a direct call gets.
#[tokio::test]
async fn a_collaboration_tool_the_account_may_not_use_is_refused_in_the_servers_words() {
    let (server, machine) = connected("looker").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let refused = call(
        client.peer(),
        "share_changes",
        json!({ "domain": "common" }),
    )
    .await
    .unwrap_err();
    let token = server.token_for("looker").await;
    let (_, direct) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "tool", "tool": "share_changes",
                    "args": { "domain": "common" } }),
        )
        .await;
    assert_eq!(direct["ok"], false, "{direct}");
    assert_eq!(json!(refused), direct["error"], "{direct}");
    assert!(
        !refused.contains("not available over a remote connection"),
        "the server decided the right itself: {refused}"
    );
    let on_server = server
        .engine
        .origin_status(Some("common"), false, false, &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(
        on_server["domains"][0]["proposals"]
            .as_array()
            .is_none_or(|p| p.is_empty()),
        "{on_server}"
    );
}

/// The global rule: a server that cannot be reached costs one sentence
/// that names it, at once.
#[tokio::test]
async fn share_changes_on_an_unreachable_server_answers_one_sentence() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.stop().await;
    let started = Instant::now();
    let failed = call(
        client.peer(),
        "share_changes",
        json!({ "domain": "common" }),
    )
    .await
    .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(failed.contains("acme cannot be reached"), "{failed}");
    assert!(failed.contains("'common'"), "{failed}");
}

/// A server older than 0.39.0 refuses the tool as off its allow-list; the
/// router says what that means and where to share meanwhile.
#[tokio::test]
async fn an_older_server_gets_the_update_hint() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.play(Play::Before039);
    let hint = call(
        client.peer(),
        "share_changes",
        json!({ "domain": "common" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        hint,
        format!(
            "'common' comes from acme, which runs an older Crystalline: share_changes on a connected domain needs 0.39.0 there. Until then, share it in acme's web UI: {}/d/common",
            server.origin()
        )
    );
    let configure = call(
        client.peer(),
        "configure",
        json!({ "domain": "common", "set": { "sharing": "direct" } }),
    )
    .await
    .unwrap_err();
    assert!(
        configure.starts_with(
            "'common' comes from acme, which runs an older Crystalline: configure on a connected domain needs 0.39.0 there."
        ),
        "{configure}"
    );
}

/// The six collaboration tools are listed on a machine that collaborates
/// through a connected server, even with its own GitHub collaboration off.
#[tokio::test]
async fn collaboration_tools_are_listed_with_a_connected_server_and_github_off() {
    let (_server, machine) = connected("keeper").await;
    assert!(!machine.engine.github_enabled());
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let tools = client.peer().list_all_tools().await.unwrap();
    for name in [
        "share_changes",
        "update_domain",
        "origin_status",
        "resolve_conflict",
        "withdraw_proposal",
        "discard_changes",
    ] {
        assert!(tools.iter().any(|t| t.name == name), "{name} is listed");
    }
    let bare = LocalMachine::start(false).await;
    let (alone, _a) = connect(McpServer::new(bare.engine.clone())).await;
    let tools = alone.peer().list_all_tools().await.unwrap();
    assert!(
        !tools.iter().any(|t| t.name == "share_changes"),
        "without a server and with GitHub off they stay withheld"
    );
}

/// A write to a mounted team domain that leaves the change unshared gets
/// the share ask a local write gets, by this machine's name for the domain.
#[tokio::test]
async fn a_forwarded_write_carries_the_share_trailer() {
    let (_server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let text = call_text(
        client.peer(),
        "write_engram",
        json!({
            "domain": "common",
            "title": "Added Note",
            "content": "- [fact] written on a connected machine",
        }),
    )
    .await
    .unwrap();
    let (receipt, trailer) = text.split_once("\n\n---\n").expect("a trailer");
    assert_eq!(
        trailer,
        crystalline_service::nudge::share_nudge_line(1, &["common".to_string()])
    );
    let receipt: Value = serde_json::from_str(receipt).unwrap();
    assert!(receipt.get("unshared").is_none(), "{receipt}");
}

/// One control socket command, answered as the daemon answers it.
async fn ctl(machine: &LocalMachine, request: Value) -> Value {
    crystalline_service::control::answer_for_test(machine.engine.clone(), &request).await
}

/// `crystalline origin status` on a mounted domain goes to the server as
/// `origin_status`, through the control socket's own dispatch, and says
/// whose GitHub connection it shows; a local domain stays local.
#[tokio::test]
async fn crystalline_origin_status_on_a_mounted_domain_forwards() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    write_added(client.peer()).await;
    let reply = ctl(
        &machine,
        json!({ "v": 1, "cmd": "origin_status", "domain": "common", "detail": true }),
    )
    .await;
    assert_eq!(reply["ok"], true, "{reply}");
    let status = &reply["data"];
    assert!(status.to_string().contains("added-note.md"), "{status}");
    assert_eq!(status["source"], "acme", "{status}");
    assert_eq!(status["domains"][0]["domain"], "common", "{status}");
    assert_eq!(tool_requests(&server, "origin_status").len(), 1);
    let local = ctl(
        &machine,
        json!({ "v": 1, "cmd": "origin_status", "domain": "notes" }),
    )
    .await;
    assert!(local["data"].get("source").is_none(), "{local}");
    assert_eq!(
        tool_requests(&server, "origin_status").len(),
        1,
        "a local domain stays local"
    );
}

/// `crystalline origin diff` on a mounted domain is the server's own
/// `origin_changes` command, in the server's names, with both sides.
#[tokio::test]
async fn crystalline_origin_diff_on_a_mounted_domain_forwards() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    write_added(client.peer()).await;
    let reply = ctl(
        &machine,
        json!({ "v": 1, "cmd": "origin_changes", "domain": "common", "sides": true }),
    )
    .await;
    assert_eq!(reply["ok"], true, "{reply}");
    let changes = reply["data"]["changes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        changes.iter().any(|c| c["path"] == "added-note.md"),
        "{reply}"
    );
    let asked: Vec<Value> = server
        .ctl_requests()
        .into_iter()
        .filter(|r| r["cmd"] == "origin_changes")
        .collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0]["domain"], "common");
    assert_eq!(asked[0]["sides"], true);
}

/// `crystalline origin discard` on a mounted domain discards on the server
/// as `discard_changes`: the server asks first, bound to what the preview
/// read, and only the CLI's yes (given before the command was sent) answers
/// it. A change since the preview is refused and nothing is discarded.
#[tokio::test]
async fn crystalline_origin_discard_on_a_mounted_domain_discards_on_the_server() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    write_added(client.peer()).await;
    let listed = ctl(
        &machine,
        json!({ "v": 1, "cmd": "origin_changes", "domain": "common" }),
    )
    .await;
    let sha = listed["data"]["changes"]
        .as_array()
        .and_then(|c| c.iter().find(|c| c["path"] == "added-note.md"))
        .and_then(|c| c["sha"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| panic!("the preview reads the change: {listed}"));
    let stale = ctl(
        &machine,
        json!({ "v": 1, "cmd": "origin_discard", "domain": "common",
                "targets": [{ "path": "added-note.md", "sha": "0".repeat(64) }] }),
    )
    .await;
    assert!(server.file("common", "added-note.md").exists(), "{stale}");
    let reply = ctl(
        &machine,
        json!({ "v": 1, "cmd": "origin_discard", "domain": "common",
                "targets": [{ "path": "added-note.md", "sha": sha }] }),
    )
    .await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(
        reply["data"].to_string().contains("added-note.md"),
        "{reply}"
    );
    assert!(!server.file("common", "added-note.md").exists());
    let sent = tool_requests(&server, "discard_changes");
    assert!(
        sent.iter().all(|r| r["args"]["domain"] == "common"),
        "{sent:?}"
    );
    let last_two = &sent[sent.len() - 2..];
    assert!(
        last_two[0].get("confirm").is_none(),
        "the first round asks: {sent:?}"
    );
    assert_eq!(
        last_two[1]["confirm"]["kind"], "discard",
        "the second round carries the yes: {sent:?}"
    );
}

/// The recall hook looks something up at every prompt, and nobody asked for
/// it. The daemon says so to the server, which counts nothing. The lookup of
/// an older machine comes without the mark and is known by its shape: a
/// person's `crystalline search` names every filter, set or not.
#[tokio::test]
async fn usage_leaves_out_the_lookups_of_the_recall_hook() {
    let (server, machine) = connected("keeper").await;
    let counted = crate::support::CountedUse::start(&server.engine, &server.auth);
    let lookup = json!({ "query": "vent", "search_type": "hybrid", "limit": 8 });
    let hook = json!({
        "v": 1, "cmd": "tool", "tool": "search_engrams", "args": lookup,
        "deadline_ms": 5000, "automatic": true,
    });
    let reply = ctl(&machine, hook.clone()).await;
    assert_eq!(reply["ok"], true, "{reply}");
    let sent = tool_requests(&server, "search_engrams");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["automatic"], true, "{sent:?}");

    let mut older = hook;
    older.as_object_mut().unwrap().remove("automatic");
    let reply = ctl(&machine, older).await;
    assert_eq!(reply["ok"], true, "{reply}");
    let sent = tool_requests(&server, "search_engrams");
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[1].get("automatic"), None, "{sent:?}");

    // `crystalline search vent --limit 8`.
    let typed = json!({
        "query": "vent", "domains": null, "type": null, "tags": null, "status": null,
        "after": null, "search_type": "hybrid", "min_similarity": null, "limit": 8,
        "page": null,
    });
    let person = json!({ "v": 1, "cmd": "tool", "tool": "search_engrams", "args": typed });
    let reply = ctl(&machine, person).await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(counted.actions().await, ["search crystalline"]);
}

/// The pictures of an engram are fetched one by one from the server, and
/// belong to the one read the person made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_counts_an_engram_with_its_pictures_as_one_read() {
    let server = RemoteServer::start(Options::TOKENS).await;
    server.with_files_in_open().await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount();
    let counted = crate::support::CountedUse::start(&server.engine, &server.auth);
    let mut wire = Wire::over(McpServer::new(machine.engine.clone()));
    let answer = wire
        .call(json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "read_engram",
                "arguments": {
                    "identifier": "shot-note", "domain": "open", "include_images": true,
                },
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/clientInfo": { "name": "codex-cli", "version": "1.4" },
                },
            },
        }))
        .await;
    let content = answer["result"]["content"].as_array().unwrap();
    assert!(content.iter().any(|b| b["type"] == "image"), "{answer}");
    let files = server.ctl_requests();
    assert!(files.iter().any(|r| r["cmd"] == "file"), "{files:?}");
    assert_eq!(counted.actions().await, ["read codex-cli"]);
}
