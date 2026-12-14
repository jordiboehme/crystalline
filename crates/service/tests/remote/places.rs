//! Task 15: connected servers as places. This machine and each connected
//! server are where a person works. A call that names a domain already says
//! where it goes; `add_domain` and a bare `configure` take `server`, the name
//! `crystalline connect` gave the source, and `remove_domain` on a mounted
//! domain goes to its source. Every right is the server's to decide, with
//! the connected account's scope, and a call that fails changes nothing
//! here.

use std::time::{Duration, Instant};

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

/// One tool call: the first text block parsed as JSON (or kept as text), or
/// the error text.
async fn call(peer: &Peer<RoleClient>, tool: &str, args: Value) -> Result<Value, String> {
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
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// A server and a machine connected to it as `account` under the name
/// `acme`, with every offered domain mounted.
async fn connected_with(options: Options, account: &str) -> (RemoteServer, LocalMachine) {
    let server = RemoteServer::start(options).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", account).await;
    machine.mount();
    (server, machine)
}

async fn connected(account: &str) -> (RemoteServer, LocalMachine) {
    connected_with(Options::TOKENS, account).await
}

/// The ctl requests for `tool` the server received.
fn tool_requests(server: &RemoteServer, tool: &str) -> Vec<Value> {
    server
        .ctl_requests()
        .into_iter()
        .filter(|r| r["cmd"] == "tool" && r["tool"] == tool)
        .collect()
}

/// Whether the server has `domain` registered.
fn on_server(server: &RemoteServer, domain: &str) -> bool {
    server
        .engine
        .local_domains()
        .iter()
        .any(|d| d.name == domain)
}

/// The source that mounts `local` on this machine, as its table has it now.
fn mounted_from(machine: &LocalMachine, local: &str) -> Option<String> {
    machine
        .engine
        .sources()
        .unwrap()
        .routing_table()
        .source_of(local)
        .map(str::to_string)
}

/// The names `list_domains` shows this machine's person, with their source.
async fn listed(peer: &Peer<RoleClient>) -> Vec<(String, Option<String>)> {
    let list = call(peer, "list_domains", json!({})).await.unwrap();
    list["domains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["name"].as_str().unwrap().to_string(),
                d["source"].as_str().map(str::to_string),
            )
        })
        .collect()
}

#[tokio::test]
async fn add_domain_virtual_on_a_server_creates_it_there_and_mounts_it_here() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let added = call(
        client.peer(),
        "add_domain",
        json!({ "domain": "specs", "virtual": true, "server": "acme" }),
    )
    .await
    .unwrap();
    assert_eq!(added["domain"], "specs", "{added}");
    assert_eq!(added["source"], "acme", "{added}");
    assert!(on_server(&server, "specs"), "created on the server");
    assert!(
        !machine
            .engine
            .local_domains()
            .iter()
            .any(|d| d.name == "specs"),
        "never registered on this machine"
    );
    assert_eq!(mounted_from(&machine, "specs").as_deref(), Some("acme"));
    // The answer is enough: list_domains shows it at once, not after the
    // next poll.
    let names = listed(client.peer()).await;
    assert!(
        names.contains(&("specs".to_string(), Some("acme".to_string()))),
        "{names:?}"
    );
    let sent = tool_requests(&server, "add_domain");
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]["args"].get("server").is_none(),
        "server is never sent on: {}",
        sent[0]
    );
}

/// A server this machine takes only chosen domains from: the domain created
/// there from here is added to the list, so it is mounted at once.
#[tokio::test]
async fn add_domain_on_a_server_with_chosen_domains_takes_the_new_one_too() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start(false).await;
    machine
        .connect_choosing(
            &server,
            "acme",
            "boss",
            crystalline_remote::DomainChoice::Only(vec!["open".into()]),
        )
        .await;
    machine.mount();
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    assert_eq!(mounted_from(&machine, "lab"), None, "only open is chosen");
    let added = call(
        client.peer(),
        "add_domain",
        json!({ "domain": "specs", "virtual": true, "server": "acme" }),
    )
    .await
    .unwrap();
    assert_eq!(added["domain"], "specs", "{added}");
    assert_eq!(mounted_from(&machine, "specs").as_deref(), Some("acme"));
    assert_eq!(mounted_from(&machine, "lab"), None, "nothing else is taken");
}

#[tokio::test]
async fn add_domain_folder_with_a_server_is_refused() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    for args in [
        json!({ "domain": "desk", "server": "acme" }),
        json!({ "domain": "desk", "folder": "/tmp/desk", "server": "acme" }),
    ] {
        let refused = call(client.peer(), "add_domain", args).await.unwrap_err();
        assert_eq!(
            refused,
            "a folder domain lives on this machine's disk; leave out server, or create a virtual or team domain on acme"
        );
    }
    assert!(tool_requests(&server, "add_domain").is_empty());
    assert!(!on_server(&server, "desk"));
    // The server refuses one itself too: a connected machine never makes a
    // folder on the server's disk.
    let token = server.token_for("boss").await;
    let (_, direct) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "tool", "tool": "add_domain", "args": { "domain": "desk" } }),
        )
        .await;
    assert_eq!(direct["ok"], false, "{direct}");
    assert!(!on_server(&server, "desk"));
}

#[tokio::test]
async fn add_domain_on_a_server_whose_name_collides_gets_the_suffix() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let added = call(
        client.peer(),
        "add_domain",
        json!({ "domain": "notes", "virtual": true, "server": "acme" }),
    )
    .await
    .unwrap();
    assert!(on_server(&server, "notes"));
    let local = added["domain"].as_str().unwrap().to_string();
    assert_ne!(local, "notes", "the latecomer gets the suffix: {added}");
    let table = machine.engine.sources().unwrap().routing_table();
    let mount = table
        .mount(&local)
        .expect("mounted under the answered name");
    assert_eq!(mount.remote, "notes");
    assert_eq!(mount.source, "acme");
    assert!(
        table.source_of("notes").is_none(),
        "this machine's own notes stays its own"
    );
}

#[tokio::test]
async fn remove_domain_on_a_mounted_domain_removes_it_on_the_server_and_unmounts_it() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    assert_eq!(mounted_from(&machine, "open").as_deref(), Some("acme"));
    let removed = call(client.peer(), "remove_domain", json!({ "domain": "open" }))
        .await
        .unwrap();
    assert_eq!(removed["domain"], "open", "{removed}");
    assert!(!on_server(&server, "open"), "removed on the server");
    assert_eq!(mounted_from(&machine, "open"), None, "and unmounted here");
    let names = listed(client.peer()).await;
    assert!(!names.iter().any(|(name, _)| name == "open"), "{names:?}");
}

/// As on a direct session, a peer that can ask is asked first, in the
/// server's words about the domain; the box is checked, so Accept alone
/// removes, and nothing is removed before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_domain_on_a_mounted_domain_asks_locally_first() {
    let (server, machine) = connected("boss").await;
    let mut wire = Wire::over(McpServer::new(machine.engine.clone()));
    let modern = |id: u32, extra: Value| {
        let mut params = json!({ "name": "remove_domain", "arguments": { "domain": "open" } });
        for (key, value) in extra.as_object().unwrap() {
            params[key] = value.clone();
        }
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": { "elicitation": { "form": {} } },
            "io.modelcontextprotocol/clientInfo": { "name": "places-test", "version": "1.0.0" },
        });
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
    };
    let first = wire.call(modern(1, json!({}))).await;
    assert_eq!(
        first["result"]["resultType"],
        json!("input_required"),
        "{first}"
    );
    let question = &first["result"]["inputRequests"]["confirm"]["params"];
    let message = question["message"].as_str().unwrap();
    assert!(message.contains("'open'"), "{message}");
    assert_eq!(
        question["requestedSchema"]["properties"]["confirm"]["default"],
        json!(true),
        "the box is checked, as on a direct session: {question}"
    );
    assert!(on_server(&server, "open"), "nothing removed before the yes");
    let state = first["result"]["requestState"]
        .as_str()
        .unwrap()
        .to_string();
    let done = wire
        .call(modern(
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
    assert!(!on_server(&server, "open"));
    assert_eq!(mounted_from(&machine, "open"), None);
}

#[tokio::test]
async fn remove_domain_the_account_may_not_remove_is_refused_in_the_servers_words() {
    let (server, machine) = connected("looker").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let refused = call(client.peer(), "remove_domain", json!({ "domain": "open" }))
        .await
        .unwrap_err();
    let token = server.token_for("looker").await;
    let (_, direct) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "tool", "tool": "remove_domain",
                    "args": { "domain": "open" } }),
        )
        .await;
    assert_eq!(direct["ok"], false, "{direct}");
    assert_eq!(json!(refused), direct["error"], "{direct}");
    assert!(on_server(&server, "open"));
    assert_eq!(mounted_from(&machine, "open").as_deref(), Some("acme"));
}

#[tokio::test]
async fn remove_domain_on_an_unreachable_server_unmounts_nothing() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.stop().await;
    let started = Instant::now();
    let failed = call(client.peer(), "remove_domain", json!({ "domain": "open" }))
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(failed.contains("acme cannot be reached"), "{failed}");
    assert_eq!(
        mounted_from(&machine, "open").as_deref(),
        Some("acme"),
        "nothing changes here"
    );
}

/// Ruling 2: a removal the server took and never answered is not claimed
/// done; the domain stays mounted until a refresh shows otherwise.
#[tokio::test]
async fn remove_domain_on_a_server_that_does_not_answer_says_it_could_not_be_confirmed() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "boss").await;
    machine.mount_with_limits(crystalline_remote::Limits {
        one_domain: Duration::from_millis(400),
        long: Duration::from_millis(400),
        ..crystalline_remote::Limits::default()
    });
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.play(Play::SlowTool(Duration::from_secs(2)));
    let failed = call(client.peer(), "remove_domain", json!({ "domain": "open" }))
        .await
        .unwrap_err();
    assert!(failed.contains("could not be confirmed"), "{failed}");
    assert!(failed.contains("stays mounted"), "{failed}");
    assert!(!failed.contains("removed '"), "{failed}");
    assert_eq!(mounted_from(&machine, "open").as_deref(), Some("acme"));
}

#[tokio::test]
async fn configure_with_a_server_shows_its_instance_settings() {
    let (server, machine) = connected_with(Options::TOKENS.with_forge(), "keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let here = call(client.peer(), "configure", json!({})).await.unwrap();
    assert_eq!(here["github"]["github_enabled"], false, "{here}");
    let there = call(client.peer(), "configure", json!({ "server": "acme" }))
        .await
        .unwrap();
    assert!(there["settings"].is_array(), "{there}");
    assert_ne!(
        there["github"]["github_enabled"], false,
        "the server's settings, where GitHub is on: {there}"
    );
    assert_eq!(tool_requests(&server, "configure").len(), 1);
}

#[tokio::test]
async fn configure_with_a_server_refuses_a_change_by_a_non_admin() {
    let (server, machine) = connected("keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let args = json!({ "set": { "github.enabled": "true" } });
    let mut forwarded = args.clone();
    forwarded["server"] = json!("acme");
    let refused = call(client.peer(), "configure", forwarded)
        .await
        .unwrap_err();
    let token = server.token_for("keeper").await;
    let (_, direct) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "tool", "tool": "configure", "args": args }),
        )
        .await;
    assert_eq!(direct["ok"], false, "{direct}");
    assert_eq!(json!(refused), direct["error"], "{direct}");
    assert!(!server.engine.github_enabled(), "nothing changed there");
    assert!(!machine.engine.github_enabled(), "nor here");
}

#[tokio::test]
async fn configure_connect_with_a_server_answers_the_servers_link() {
    let (server, machine) = connected_with(Options::TOKENS.with_github_app(), "keeper").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let link = call(
        client.peer(),
        "configure",
        json!({ "server": "acme", "connect": "github" }),
    )
    .await
    .unwrap();
    let url = link["url"].as_str().unwrap_or_default();
    assert!(
        url.starts_with(&format!("{}/api/v1/github/link/go?n=", server.origin())),
        "{link}"
    );
    assert_eq!(link["single_use"], true, "{link}");
    assert_eq!(link["account"], "keeper", "{link}");
}

#[tokio::test]
async fn an_unknown_server_is_refused_with_the_hint() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let hint = "no connected server named 'pi'; crystalline connect lists them";
    for (tool, args) in [
        (
            "add_domain",
            json!({ "domain": "x", "virtual": true, "server": "pi" }),
        ),
        ("configure", json!({ "server": "pi" })),
    ] {
        assert_eq!(
            call(client.peer(), tool, args).await.unwrap_err(),
            hint,
            "{tool}"
        );
    }
    assert!(server.ctl_requests().iter().all(|r| r["cmd"] != "tool"));
    // A machine with no connected server knows no server by that name
    // either, and registers nothing.
    let alone = LocalMachine::start(false).await;
    let (bare, _b) = connect(McpServer::new(alone.engine.clone())).await;
    assert_eq!(
        call(
            bare.peer(),
            "add_domain",
            json!({ "domain": "x", "virtual": true, "server": "pi" })
        )
        .await
        .unwrap_err(),
        hint
    );
    assert!(!alone.engine.local_domains().iter().any(|d| d.name == "x"));
}

#[tokio::test]
async fn add_domain_on_an_unreachable_server_answers_one_sentence() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.stop().await;
    let before = machine.engine.local_domains().len();
    let started = Instant::now();
    let failed = call(
        client.peer(),
        "add_domain",
        json!({ "domain": "specs", "virtual": true, "server": "acme" }),
    )
    .await
    .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(failed.contains("acme cannot be reached"), "{failed}");
    assert_eq!(failed.matches(". ").count(), 0, "one sentence: {failed}");
    assert_eq!(machine.engine.local_domains().len(), before);
    assert_eq!(mounted_from(&machine, "specs"), None);
}

/// A server older than 0.39.0 does not take these from a connected machine:
/// the same update hint as the collaboration tools, with no web page to do
/// it in meanwhile, and nothing changes here.
#[tokio::test]
async fn an_older_server_gets_the_update_hint() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.play(Play::Before039);
    assert_eq!(
        call(
            client.peer(),
            "add_domain",
            json!({ "domain": "specs", "virtual": true, "server": "acme" })
        )
        .await
        .unwrap_err(),
        "acme runs an older Crystalline: add_domain on a connected server needs 0.39.0 there."
    );
    assert_eq!(
        call(client.peer(), "configure", json!({ "server": "acme" }))
            .await
            .unwrap_err(),
        "acme runs an older Crystalline: configure on a connected server needs 0.39.0 there."
    );
    assert_eq!(
        call(client.peer(), "remove_domain", json!({ "domain": "open" }))
            .await
            .unwrap_err(),
        "'open' comes from acme, which runs an older Crystalline: remove_domain on a connected domain needs 0.39.0 there."
    );
    assert!(on_server(&server, "open"));
    assert_eq!(mounted_from(&machine, "open").as_deref(), Some("acme"));
}

/// An HTTP session never routes, so `server` there is refused in one
/// sentence and nothing is created anywhere.
#[tokio::test]
async fn server_over_http_mcp_is_refused() {
    let (server, machine) = connected("boss").await;
    let (client, _s) = connect(McpServer::new_http(machine.engine.clone())).await;
    for (tool, args) in [
        (
            "add_domain",
            json!({ "domain": "specs", "virtual": true, "server": "acme" }),
        ),
        ("configure", json!({ "server": "acme" })),
    ] {
        let refused = call(client.peer(), tool, args).await.unwrap_err();
        assert_eq!(
            refused,
            crystalline_service::mcp::SERVER_NOT_ROUTED,
            "{tool}"
        );
    }
    assert!(server.ctl_requests().iter().all(|r| r["cmd"] != "tool"));
    assert!(
        !machine
            .engine
            .local_domains()
            .iter()
            .any(|d| d.name == "specs")
    );
}

/// One control socket command, answered as the daemon answers it.
async fn ctl(machine: &LocalMachine, request: Value) -> Value {
    crystalline_service::control::answer_for_test(machine.engine.clone(), &request).await
}

/// `crystalline domain add --server acme --virtual specs` sends the
/// `add_domain` tool through the control socket, where it routes as an MCP
/// call does.
#[tokio::test]
async fn crystalline_domain_add_with_server_forwards() {
    let (server, machine) = connected("boss").await;
    let reply = ctl(
        &machine,
        json!({ "v": 1, "cmd": "tool", "tool": "add_domain",
                "args": { "domain": "specs", "virtual": true, "server": "acme" } }),
    )
    .await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["data"]["domain"], "specs", "{reply}");
    assert!(on_server(&server, "specs"));
    assert_eq!(mounted_from(&machine, "specs").as_deref(), Some("acme"));
}

/// `crystalline config show --server acme` is the `configure` tool with
/// `server`, through the control socket.
#[tokio::test]
async fn crystalline_configure_with_server_forwards() {
    let (server, machine) = connected_with(Options::TOKENS.with_forge(), "keeper").await;
    let reply = ctl(
        &machine,
        json!({ "v": 1, "cmd": "tool", "tool": "configure", "args": { "server": "acme" } }),
    )
    .await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_ne!(reply["data"]["github"]["github_enabled"], false, "{reply}");
    assert_eq!(tool_requests(&server, "configure").len(), 1);
}

/// `crystalline domain remove open` on a mounted domain goes to its server:
/// the command is the person's yes, as `origin discard` is.
#[tokio::test]
async fn crystalline_domain_remove_on_a_mounted_domain_forwards() {
    let (server, machine) = connected("boss").await;
    let reply = ctl(
        &machine,
        json!({ "v": 1, "cmd": "domain_remove", "domain": "open" }),
    )
    .await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(!on_server(&server, "open"));
    assert_eq!(mounted_from(&machine, "open"), None);
}
