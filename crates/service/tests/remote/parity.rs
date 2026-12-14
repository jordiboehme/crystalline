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

/// Item 1: a server that took a long verb and answered too slowly even for
/// the long limit fails that one call, and its domains stay available: the
/// next call goes out. The long limit is 500 ms here. (A one-domain call on
/// a pooled connection that gets no answer cannot tell a slow server from a
/// dropped network, and reads as one that cannot be reached, as before.)
#[tokio::test]
async fn a_slow_answer_does_not_mark_the_source_down() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    let set = machine.mount_with_limits(Limits {
        long: Duration::from_millis(500),
        ..short()
    });
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.play(Play::SlowTool(Duration::from_millis(1200)));
    let slow = call(
        client.peer(),
        "validate_engrams",
        json!({ "domain": "open" }),
    )
    .await
    .unwrap_err();
    assert!(slow.contains("did not answer within 0.5 s"), "{slow}");
    assert!(!slow.contains("cannot be reached"), "{slow}");
    assert!(!slow.contains("answered with an error"), "{slow}");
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

// --- the confirmation round trip (item 2) -------------------------------

/// The sentence a refusal adds when nobody could be asked.
const NOBODY_ASKED: &str = "a person who may read that domain can share it on purpose";

/// The sentence a write that cites a narrower domain is refused with.
const TOO_WIDE: &str = "this source is in a domain fewer people may read than this page's domain";

/// A page of `open` (shared) built from `lab` (private to keeper): too wide
/// for the reach rule alone.
fn citing_lab() -> Value {
    json!({
        "domain": "open",
        "path": "guides/lab.md",
        "markdown": "# Lab\n\n## Findings\n\nWhat the lab found.\n",
        "sources": { "Findings": ["crystalline://lab/lab-note"] },
    })
}

/// A person behind a legacy client that can be asked: every question is
/// recorded and answered with a ticked box.
#[derive(Clone, Default)]
struct Person(Arc<std::sync::Mutex<Vec<String>>>);

impl ClientHandler for Person {
    fn get_info(&self) -> rmcp::model::ClientConfig {
        let mut info = serde_json::to_value(rmcp::model::ClientConfig::default()).unwrap();
        info["capabilities"]["elicitation"] = json!({ "form": {} });
        serde_json::from_value(info).unwrap()
    }

    fn create_elicitation(
        &self,
        request: rmcp::model::ElicitRequestParams,
        _context: rmcp::service::RequestContext<RoleClient>,
    ) -> impl Future<Output = Result<rmcp::model::ElicitResult, rmcp::ErrorData>> + Send + '_ {
        if let rmcp::model::ElicitRequestParams::FormElicitationParams { message, .. } = request {
            self.0.lock().unwrap().push(message);
        }
        std::future::ready(Ok(rmcp::model::ElicitResult::new(
            rmcp::model::ElicitationAction::Accept,
        )
        .with_content(json!({ "confirm": true }))))
    }
}

/// The `tool` requests the server received for `tool`.
fn tool_requests(server: &RemoteServer, tool: &str) -> Vec<Value> {
    server
        .ctl_requests()
        .into_iter()
        .filter(|r| r["cmd"] == "tool" && r["tool"] == tool)
        .collect()
}

/// Item 2: the server's reach question reaches the person behind the local
/// session, and their yes lands the write on the server. The yes travels as
/// a digest of what was asked, beside the arguments and never inside them.
#[tokio::test]
async fn write_reflection_reach_question_is_asked_locally_and_a_yes_completes_it() {
    let server = RemoteServer::start(Options::TOKENS).await;
    server.with_files_in_open().await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount();
    let person = Person::default();
    let (client, _s) = connect_with(McpServer::new(machine.engine.clone()), person.clone()).await;
    server.clear_ctl_log();

    let done = call(client.peer(), "write_reflection", citing_lab()).await;
    assert!(done.is_ok(), "{done:?}");
    let asked = person.0.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("lab"), "{}", asked[0]);
    assert!(
        server.file("open", "reflections/guides/lab.md").exists(),
        "the write landed on the server"
    );
    let sent = tool_requests(&server, "write_reflection");
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[0].get("confirm").is_none(), "{:?}", sent[0]);
    assert_eq!(sent[1]["confirm"]["kind"], "disclose", "{:?}", sent[1]);
    assert!(sent[1]["confirm"]["basis"].is_string(), "{:?}", sent[1]);
    assert!(sent[1]["args"].get("confirm").is_none());
    assert!(sent[1]["args"].get("disclosed").is_none());
}

/// Item 2, at the server's door: a confirmation counts only for the very
/// question the server would ask now. Another basis is asked again, the
/// basis the question carries lands the write, and a confirmation inside the
/// arguments counts for nothing.
#[tokio::test]
async fn a_confirmation_for_another_basis_is_asked_again() {
    let server = RemoteServer::start(Options::TOKENS).await;
    server.with_files_in_open().await;
    let token = server.token_for("keeper").await;
    let request = |confirm: Option<Value>| {
        let mut r =
            json!({ "v": 1, "cmd": "tool", "tool": "write_reflection", "args": citing_lab() });
        if let Some(confirm) = confirm {
            r["confirm"] = confirm;
        }
        r
    };

    let (_, first) = server.ctl(Some(&token), request(None)).await;
    assert_eq!(first["ok"], false, "{first}");
    // The refusal's own envelope, as an older machine reads it, with the
    // question beside it.
    assert_eq!(first["kind"], "invalid", "{first}");
    assert!(
        first["error"].as_str().unwrap().contains(TOO_WIDE),
        "{first}"
    );
    assert_eq!(first["confirm"]["kind"], "disclose", "{first}");
    assert!(
        first["confirm"]["question"]
            .as_str()
            .unwrap()
            .contains("lab"),
        "{first}"
    );
    let basis = first["confirm"]["basis"].as_str().unwrap().to_string();

    let (_, other) = server
        .ctl(
            Some(&token),
            request(Some(json!({ "kind": "disclose", "basis": "0".repeat(64) }))),
        )
        .await;
    assert!(other["confirm"].is_object(), "asked again: {other}");
    assert_eq!(other["confirm"]["basis"], json!(basis));

    let mut inside = request(None);
    inside["args"]["confirm"] = json!({ "kind": "disclose", "basis": basis });
    inside["args"]["disclosed"] = json!(basis);
    let (_, ignored) = server.ctl(Some(&token), inside).await;
    assert_ne!(ignored["ok"], true, "{ignored}");
    assert!(!server.file("open", "reflections/guides/lab.md").exists());

    let (_, wrong_kind) = server
        .ctl(
            Some(&token),
            request(Some(json!({ "kind": "discard", "basis": basis }))),
        )
        .await;
    assert!(wrong_kind["confirm"].is_object(), "{wrong_kind}");

    let (_, landed) = server
        .ctl(
            Some(&token),
            request(Some(json!({ "kind": "disclose", "basis": basis }))),
        )
        .await;
    assert_eq!(landed["ok"], true, "{landed}");
    assert!(server.file("open", "reflections/guides/lab.md").exists());
}

/// Item 2: a local client that cannot put a question to its person gets the
/// server's refusal with the note that says how they still can, and nothing
/// is sent a second time.
#[tokio::test]
async fn a_client_that_cannot_be_asked_gets_the_nobody_asked_note() {
    let server = RemoteServer::start(Options::TOKENS).await;
    server.with_files_in_open().await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount();
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.clear_ctl_log();

    let refused = call(client.peer(), "write_reflection", citing_lab())
        .await
        .unwrap_err();
    assert!(refused.contains(TOO_WIDE), "{refused}");
    assert!(refused.contains(NOBODY_ASKED), "{refused}");
    assert!(!server.file("open", "reflections/guides/lab.md").exists());
    assert_eq!(tool_requests(&server, "write_reflection").len(), 1);
}

/// One raw stdio wire to a server, for a 2026-07-28 peer whose rounds this
/// test writes by hand.
pub(crate) struct Wire {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    server: crate::support::mcp_session::ServedSession<McpServer>,
}

impl Wire {
    pub(crate) fn over(server: McpServer) -> Wire {
        use tokio::io::AsyncBufReadExt;
        let (client_io, server_io) = tokio::io::duplex(1 << 18);
        let server = crate::support::mcp_session::ServedSession::spawn(server, server_io);
        let (read, write) = tokio::io::split(client_io);
        Wire {
            write,
            lines: tokio::io::BufReader::new(read).lines(),
            server,
        }
    }

    pub(crate) async fn call(&mut self, message: Value) -> Value {
        use tokio::io::AsyncWriteExt;
        let chooses =
            !self.server.is_started() && crate::support::mcp_session::chooses_lifecycle(&message);
        self.write
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        self.write.flush().await.unwrap();
        let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if chooses {
            self.server.started().await;
        }
        serde_json::from_str(&line).unwrap()
    }
}

/// A `write_reflection` call from a 2026-07-28 peer that can ask its person.
fn modern_write(id: u32, extra: Value) -> Value {
    let mut params = json!({ "name": "write_reflection", "arguments": citing_lab() });
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": { "elicitation": { "form": {} } },
        "io.modelcontextprotocol/clientInfo": { "name": "parity-test", "version": "1.0.0" },
    });
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
}

/// Item 2 for a 2026-07-28 peer: the server's question comes back as
/// `input_required` bound to a state, a yes in the second round lands the
/// write, and a made-up state confirms nothing and asks nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_client_is_asked_with_input_required_and_a_yes_lands_the_write() {
    let server = RemoteServer::start(Options::TOKENS).await;
    server.with_files_in_open().await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount();
    let mut wire = Wire::over(McpServer::new(machine.engine.clone()));
    let yes = json!({ "confirm": { "action": "accept", "content": { "confirm": true } } });

    let forged = wire
        .call(modern_write(
            1,
            json!({ "inputResponses": yes, "requestState": "made-up" }),
        ))
        .await;
    // A state nobody handed out confirms nothing, and asks nothing either:
    // the write is refused, as on a direct session.
    assert_ne!(
        forged["result"]["resultType"],
        json!("input_required"),
        "{forged}"
    );
    assert!(forged.to_string().contains(TOO_WIDE), "{forged}");
    assert!(!server.file("open", "reflections/guides/lab.md").exists());
    assert!(
        tool_requests(&server, "write_reflection")
            .iter()
            .all(|r| r.get("confirm").is_none())
    );

    let first = wire.call(modern_write(2, json!({}))).await;
    assert_eq!(
        first["result"]["resultType"],
        json!("input_required"),
        "{first}"
    );
    let message = first["result"]["inputRequests"]["confirm"]["params"]["message"]
        .as_str()
        .unwrap();
    assert!(message.contains("lab"), "{message}");
    assert!(
        message.starts_with("On acme: "),
        "the question names the server it is about: {message}"
    );
    let state = first["result"]["requestState"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!server.file("open", "reflections/guides/lab.md").exists());

    let done = wire
        .call(modern_write(
            3,
            json!({ "inputResponses": yes, "requestState": state }),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    assert!(server.file("open", "reflections/guides/lab.md").exists());
}

/// Fix round 1: a person's no in the second round of a 2026-07-28 peer is
/// the server's refusal, as on a direct session: a decline and an unticked
/// box each end the call, and neither is asked again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_no_gets_the_refusal_and_is_not_asked_again() {
    let server = RemoteServer::start(Options::TOKENS).await;
    server.with_files_in_open().await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount();
    let mut wire = Wire::over(McpServer::new(machine.engine.clone()));
    for (n, no) in [
        json!({ "confirm": { "action": "decline" } }),
        json!({ "confirm": { "action": "accept", "content": { "confirm": false } } }),
    ]
    .into_iter()
    .enumerate()
    {
        let id = 10 * (n as u32 + 1);
        let first = wire.call(modern_write(id, json!({}))).await;
        assert_eq!(
            first["result"]["resultType"],
            json!("input_required"),
            "{first}"
        );
        let state = first["result"]["requestState"]
            .as_str()
            .unwrap()
            .to_string();
        let done = wire
            .call(modern_write(
                id + 1,
                json!({ "inputResponses": no, "requestState": state }),
            ))
            .await;
        assert_ne!(
            done["result"]["resultType"],
            json!("input_required"),
            "a no is not asked again: {done}"
        );
        assert!(done.to_string().contains(TOO_WIDE), "{done}");
        assert!(!server.file("open", "reflections/guides/lab.md").exists());
    }
    assert!(
        tool_requests(&server, "write_reflection")
            .iter()
            .all(|r| r.get("confirm").is_none()),
        "a no sends no confirmation"
    );
}

// --- per-session draft joins (item 3) -----------------------------------

/// keeper's draft `plan` in `team`, and a link that shares it with others.
async fn shared_plan(server: &RemoteServer) -> String {
    server
        .engine
        .write_engram_as(
            &serde_json::from_value(
                json!({ "domain": "team", "title": "Plan", "content": "- [fact] keeper drafted this" }),
            )
            .unwrap(),
            None,
            &crystalline_service::Scope::User {
                account: "keeper".into(),
                admin: false,
            },
        )
        .await
        .unwrap();
    server
        .auth
        .mint_overlay_grant("team", "plan.md", "keeper", None)
        .await
        .unwrap()
        .token
}

fn append(line: &str) -> Value {
    json!({ "identifier": "plan", "domain": "team", "operation": "append", "content": line })
}

/// How many joins the server holds open now. Ends them all.
fn open_joins(server: &RemoteServer) -> usize {
    // The registry answers how many joins an expiry ends; one a moment past
    // the idle limit ends every join still open, so count only as the last
    // thing a test does.
    server.engine.joins().expire_idle(
        Instant::now() + crystalline_service::join::IDLE_JOIN_LIMIT + Duration::from_secs(1),
    )
}

/// Item 3: a draft joined through one local session holds that session
/// only. Another session of the same account on the same machine is not
/// inside the draft, and what reaches the server names each session by a
/// salted digest, never by its own id.
#[tokio::test]
async fn a_draft_joined_in_one_session_does_not_hold_another_session_of_the_same_account() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let link = shared_plan(&server).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "out").await;
    machine.mount();
    let (one, _s1) = connect(McpServer::new(machine.engine.clone())).await;
    let (two, _s2) = connect(McpServer::new(machine.engine.clone())).await;
    server.clear_ctl_log();

    call(
        one.peer(),
        "read_engram",
        json!({ "identifier": "plan", "domain": "team", "share_link": link }),
    )
    .await
    .unwrap();
    call(one.peer(), "edit_engram", append("- [fact] one was here"))
        .await
        .unwrap();
    let refused = call(two.peer(), "edit_engram", append("- [fact] two was here"))
        .await
        .unwrap_err();
    assert!(
        refused.starts_with("'plan' is keeper's draft, shared with you to read"),
        "the other session is not inside the draft: {refused}"
    );
    let draft = server
        .engine
        .overlay_draft_at("team", "keeper", "plan.md")
        .await
        .unwrap()
        .unwrap();
    assert!(draft.content.contains("one was here"));
    assert!(!draft.content.contains("two was here"));

    let sessions: Vec<String> = tool_requests(&server, "edit_engram")
        .iter()
        .map(|r| r["session"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    assert_ne!(sessions[0], sessions[1]);
    for session in &sessions {
        assert_eq!(session.len(), 64, "{session}");
        assert!(session.chars().all(|c| c.is_ascii_hexdigit()), "{session}");
    }
}

/// Item 3: when the local session closes, the local daemon tells the server,
/// and the server ends that session's join at once instead of half an hour
/// later.
#[tokio::test]
async fn closing_the_local_session_releases_the_draft_join() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let link = shared_plan(&server).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "out").await;
    machine.mount();
    let (client, served) = connect(McpServer::new(machine.engine.clone())).await;
    call(
        client.peer(),
        "read_engram",
        json!({ "identifier": "plan", "domain": "team", "share_link": link }),
    )
    .await
    .unwrap();
    call(
        client.peer(),
        "edit_engram",
        append("- [fact] out was here"),
    )
    .await
    .unwrap();
    server.clear_ctl_log();

    client.cancel().await.unwrap();
    drop(served);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !server
        .ctl_requests()
        .iter()
        .any(|r| r["cmd"] == "session_end")
    {
        assert!(Instant::now() < deadline, "no release reached the server");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let released = server
        .ctl_requests()
        .into_iter()
        .find(|r| r["cmd"] == "session_end")
        .unwrap();
    assert_eq!(
        released["session"].as_str().unwrap().len(),
        64,
        "{released}"
    );
    // Give the server a moment to answer the release it just logged.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(open_joins(&server), 0, "the join ended with the session");
}
