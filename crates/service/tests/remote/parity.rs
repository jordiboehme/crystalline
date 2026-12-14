//! Task 16: a call forwarded through a local stdio session behaves as the
//! same call made directly to the server over MCP: the limits a slow server
//! gets, the down window, progress while it waits, the pictures of a read,
//! the confirmation a write needs and the draft a share link opens.
//!
//! No test here waits ten seconds: the source set gets short limits
//! (`SourceSet::with_limits`) and the server's front delays its answers
//! (`Play::SlowTool`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use crystalline_remote::{Health, Limits};
use crystalline_service::mcp::McpServer;
use rmcp::model::{CallToolRequestParams, ProgressNotificationParam};
use rmcp::service::{NotificationContext, Peer, RunningService};
use rmcp::{ClientHandler, RoleClient, RoleServer};
use serde_json::{Value, json};

use crate::fixture::{Options, Play, RemoteServer};
use crate::local::LocalMachine;

/// The limits these tests run with: a call for one domain waits 300 ms, a
/// long one 5 s, progress every 200 ms.
fn short() -> Limits {
    Limits {
        one_domain: Duration::from_millis(300),
        long: Duration::from_secs(5),
        connect: Duration::from_secs(3),
        progress: Duration::from_millis(200),
    }
}

/// A client handler that records every progress notification it receives.
#[derive(Clone, Default)]
struct ProgressSink(Arc<std::sync::Mutex<Vec<ProgressNotificationParam>>>);

impl ClientHandler for ProgressSink {
    fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        self.0.lock().unwrap().push(params);
        std::future::ready(())
    }
}

async fn connect_with<C: ClientHandler>(
    server: McpServer,
    client: C,
) -> (
    RunningService<RoleClient, C>,
    RunningService<RoleServer, McpServer>,
) {
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let task = tokio::spawn(async move { rmcp::serve_server(server, server_io).await });
    let client = rmcp::serve_client(client, client_io).await.unwrap();
    (client, task.await.unwrap().unwrap())
}

async fn connect(
    server: McpServer,
) -> (
    RunningService<RoleClient, ()>,
    RunningService<RoleServer, McpServer>,
) {
    connect_with(server, ()).await
}

/// One tool call: the first text block, parsed as JSON when it is, or the
/// error text.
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
    let payload = text
        .split_once("\n\n---\n")
        .map_or(text.as_str(), |(head, _)| head)
        .to_string();
    Ok(serde_json::from_str(&payload).unwrap_or(Value::String(payload)))
}

/// The down mark this process keeps for the source `name`.
fn down(set: &crystalline_remote::SourceSet, name: &str) -> Option<String> {
    let key = set.record(name).unwrap().key();
    Health::shared().down(&key).map(|f| f.to_string())
}

/// Item 1: a long verb gets the long limit, so a server that takes longer
/// than a one-domain call waits still finishes the move.
#[tokio::test]
async fn a_slow_move_on_a_server_finishes_past_ten_seconds() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount_with_limits(short());
    server.play(Play::SlowTool(Duration::from_millis(800)));
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let moved = call(
        client.peer(),
        "move_engram",
        json!({ "identifier": "open-note", "domain": "open", "destination": "moved/open-note" }),
    )
    .await;
    assert!(moved.is_ok(), "{moved:?}");
}

/// Item 1: a server that took the call and answered too slowly fails that
/// one call, and its domains stay available: the next call goes out.
#[tokio::test]
async fn a_slow_answer_does_not_mark_the_source_down() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    let set = machine.mount_with_limits(short());
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.play(Play::SlowTool(Duration::from_millis(800)));
    let slow = call(
        client.peer(),
        "read_engram",
        json!({ "identifier": "open-note", "domain": "open" }),
    )
    .await
    .unwrap_err();
    assert!(slow.contains("did not answer within 0.3 s"), "{slow}");
    assert!(!slow.contains("cannot be reached"), "{slow}");
    assert_eq!(down(&set, "acme"), None, "the source stays up");

    server.play(Play::Honest);
    let read = call(
        client.peer(),
        "read_engram",
        json!({ "identifier": "open-note", "domain": "open" }),
    )
    .await;
    assert!(read.is_ok(), "the next call goes out: {read:?}");
}

/// Item 1 and the global rule: a server that cannot be reached still fails
/// at once, within `remote.deadline_ms`, also for a verb with the long
/// limit, and opens the down window.
#[tokio::test]
async fn an_unreachable_server_still_fails_fast_and_marks_it_down() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    let set = machine.mount_with_limits(short());
    server.stop().await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let started = Instant::now();
    let failed = call(
        client.peer(),
        "move_engram",
        json!({ "identifier": "open-note", "domain": "open", "destination": "moved/open-note" }),
    )
    .await
    .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(failed.contains("cannot be reached"), "{failed}");
    assert!(down(&set, "acme").is_some(), "the source is marked down");
}

/// Item 1: the server's part of a sweep over all domains waits the long
/// limit, as the sweep of one source does, not the fan-out deadline.
#[tokio::test]
async fn evolve_fan_out_waits_for_the_servers_sweep() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start_with_deadline(300).await;
    machine.connect(&server, "acme", "keeper").await;
    let set = machine.mount_with_limits(short());
    server.play(Play::SlowTool(Duration::from_millis(800)));
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let swept = call(client.peer(), "evolve_engrams", json!({}))
        .await
        .unwrap();
    let text = swept.to_string();
    assert!(
        !text.contains("missing from these results"),
        "the server's part is there: {text}"
    );
    assert!(
        swept["queue"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["source"] == "acme"),
        "{text}"
    );
    assert_eq!(down(&set, "acme"), None);
}

/// Item 6: a forwarded call that still waits tells the client so, with the
/// progress token its request carried, every `progress` interval, so a
/// client with a strict timeout keeps waiting.
#[tokio::test]
async fn a_long_forwarded_call_sends_progress() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount_with_limits(short());
    server.play(Play::SlowTool(Duration::from_millis(900)));
    let sink = ProgressSink::default();
    let (client, _s) = connect_with(McpServer::new(machine.engine.clone()), sink.clone()).await;
    // rmcp's client attaches a progress token to every request.
    let moved = call(
        client.peer(),
        "move_engram",
        json!({ "identifier": "open-note", "domain": "open", "destination": "moved/open-note" }),
    )
    .await;
    assert!(moved.is_ok(), "{moved:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let seen = sink.0.lock().unwrap().clone();
    assert!(seen.len() >= 2, "{seen:?}");
    let token = seen[0].progress_token.clone();
    assert!(seen.iter().all(|p| p.progress_token == token));
    assert!(
        seen.iter()
            .all(|p| p.message.as_deref().is_some_and(|m| m.contains("acme"))),
        "{seen:?}"
    );

    // A quick call sends none.
    server.play(Play::Honest);
    sink.0.lock().unwrap().clear();
    call(
        client.peer(),
        "read_engram",
        json!({ "identifier": "moved/open-note", "domain": "open" }),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(sink.0.lock().unwrap().is_empty());
}

/// The content blocks of one tool call, as JSON.
async fn blocks(peer: &Peer<RoleClient>, tool: &str, args: Value) -> Vec<Value> {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Value::Object(map) = args {
        params = params.with_arguments(map);
    }
    let result = peer.call_tool(params).await.unwrap();
    let v = serde_json::to_value(&result).unwrap();
    assert_ne!(v["isError"], true, "{v}");
    v["content"].as_array().unwrap().clone()
}

/// Item 4: `include_images: true` on a mounted engram returns the pictures it
/// links to as image blocks, after its resource links, as a local read does;
/// without it the read carries the links only.
#[tokio::test]
async fn include_images_on_a_mounted_engram_returns_image_blocks() {
    use base64::Engine as _;
    let server = RemoteServer::start(Options::TOKENS).await;
    server.with_files_in_open().await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount();
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let with = blocks(
        client.peer(),
        "read_engram",
        json!({ "identifier": "shot-note", "domain": "open", "include_images": true }),
    )
    .await;
    let images: Vec<&Value> = with.iter().filter(|b| b["type"] == "image").collect();
    assert_eq!(images.len(), 1, "{with:?}");
    assert_eq!(images[0]["mimeType"], "image/png");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(images[0]["data"].as_str().unwrap())
            .unwrap(),
        crate::fixture::SHOT
    );
    assert!(
        with.iter()
            .any(|b| b["type"] == "resource_link"
                && b["uri"] == "crystalline://open/assets/shot.png"),
        "{with:?}"
    );

    let without = blocks(
        client.peer(),
        "read_engram",
        json!({ "identifier": "shot-note", "domain": "open" }),
    )
    .await;
    assert!(without.iter().all(|b| b["type"] != "image"), "{without:?}");
}
