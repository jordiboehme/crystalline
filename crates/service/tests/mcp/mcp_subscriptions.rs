//! The 2026-07-28 notification channel: `subscriptions/listen`, and the
//! unsolicited pushes it replaces.
//!
//! From that revision on there is no unsolicited channel left. `/basic/patterns/
//! subscriptions` says the server "MUST NOT send notification types the client
//! has not explicitly requested", the HTTP GET stream is gone, and per-request
//! SSE notifications must relate to the originating request. So a list-changed
//! notification either rides a subscription stream the client opened or it does
//! not exist.
//!
//! **Why these tests could run before the era was advertised**, which is why
//! they drive stdio and a discover opener rather than the advertised revision.
//! rmcp refuses
//! `subscriptions/listen` with `method_not_found` while `legacy_request` is true
//! (rmcp 3.1.2 `handler/server.rs:147-150`), and `uses_legacy_lifecycle`
//! (`service.rs:196-202`) is `!requires_request_metadata && version <
//! 2026-07-28`. A client's first complete modern request (one whose `_meta`
//! carries both required keys) arms the server peer's one-way metadata latch
//! (`service/server.rs`, the only call site in the crate), which makes
//! `requires_request_metadata` true for every later request on that
//! connection. So the modern dispatch is reachable over stdio at any advertised
//! revision, and every test here drives it that way. The `server/discover`
//! these clients open with arms nothing since rmcp 3.5.1 (#1248); it is
//! answered from rmcp's start-up loop, which keeps waiting for either
//! lifecycle, so the server half is waited on only after that first modern
//! request (`support::mcp_session`).
//!
//! The HTTP transport arms nothing, so before 2026-07-28 was advertised the
//! same request was classified legacy there and refused `method not found`.
//! That gap is closed: a `subscriptions/listen` POST declaring the era in its
//! own `_meta` reaches this handler, and
//! `tests/mcp/mcp_modern_era.rs::the_http_subscription_stream_acknowledges_first_and_stays_silent`
//! drives it.
//!
//! **What this file pins that is not ours.** The two server MUSTs on a
//! subscription - the acknowledgment is the first message on the stream, and it
//! carries the subscription id in `_meta` - are implemented inside
//! `SubscriptionContext::establish` (`service/server.rs:337-375`) and inherited
//! rather than written by us. `the_acknowledgment_is_the_first_message_and_names_the_subscription`
//! reads them off the wire, so an upstream change that stopped honouring either
//! fails here instead of in a client's log.
//!
//! **What actually travels on the stream.** One setting moves a list:
//! `github.enabled`, which decides whether the six GitHub collaboration tools
//! are listed at all. A client flips it with `configure`, and so do two
//! callers with no MCP connection of their own - `crystalline config set` over
//! the control socket and Fluid's Connect button through the REST API - which
//! is why the announcement lives on `Engine::configure` and why one test here
//! drives that seam directly. So a subscriber gets
//! `notifications/tools/list_changed` on the flip whoever made it, a peer that
//! opened no stream gets nothing whichever era it speaks, and the prompts
//! category is accepted and then stays quiet, because the settings behind that
//! list are frozen at engine construction. The resources category carries a
//! moved skill list: a skill change sends
//! `notifications/resources/list_changed` to each subscriber whose own skill
//! list moved, and to nobody else.

use std::sync::Arc;

use crate::support::mcp_session::ServedSession;
use crate::support::write_provisioned_skill;
use crystalline_core::config::{
    DomainEntry, GlobalConfig, Provision, ResponseFormat, ServiceConfig,
};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::Engine;
use crystalline_service::engine::ConfigureAction;
use crystalline_service::mcp::McpServer;
use rmcp::model::{
    CallToolRequestParams, ClientConfig, ProtocolVersion, ServerNotification, SubscriptionFilter,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RunningService, Subscription};
use rmcp::{ClientHandler, RoleClient, RoleServer};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

/// A client that records the notifications rmcp delivers outside any
/// subscription stream, which is where an unsolicited server push lands.
#[derive(Clone, Default)]
struct Recorder {
    unsolicited: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Recorder {
    fn seen(&self) -> Vec<String> {
        self.unsolicited.lock().unwrap().clone()
    }
}

impl ClientHandler for Recorder {
    async fn on_tool_list_changed(&self, _context: rmcp::service::NotificationContext<RoleClient>) {
        self.unsolicited
            .lock()
            .unwrap()
            .push("notifications/tools/list_changed".to_string());
    }

    async fn on_prompt_list_changed(
        &self,
        _context: rmcp::service::NotificationContext<RoleClient>,
    ) {
        self.unsolicited
            .lock()
            .unwrap()
            .push("notifications/prompts/list_changed".to_string());
    }

    async fn on_resource_list_changed(
        &self,
        _context: rmcp::service::NotificationContext<RoleClient>,
    ) {
        self.unsolicited
            .lock()
            .unwrap()
            .push("notifications/resources/list_changed".to_string());
    }
}

struct Harness {
    _tmp: tempfile::TempDir,
    engine: Arc<Engine>,
}

impl Harness {
    async fn new() -> Harness {
        Harness::with_domains(&["eng"]).await
    }

    /// A harness whose file domains are `names`, each decided "serve
    /// everything", so a skill written into one later is served at once.
    async fn with_domains(names: &[&str]) -> Harness {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let mut cfg = GlobalConfig::default();
        for name in names {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("MANIFEST.md"),
                format!("---\ntype: manifest\ntitle: {name}\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {name}\n\n## Scope\n\n- Everything about {name}\n\n## When to Use\n\n- Route here for {name} questions\n"),
            )
            .unwrap();
            let mut entry = DomainEntry::file(dir);
            entry.provision = Some(Provision::all());
            cfg.domains.insert(name.to_string(), entry);
        }
        cfg.service = Some(ServiceConfig {
            response_format: Some(ResponseFormat::Json),
            ..ServiceConfig::default()
        });
        let config_path = root.join("config.yaml");
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
        // `configure` reads the GitHub credential once the setting is on;
        // nothing here may reach the developer's real OS keychain.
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
            .with_state_dir(root.join("state")),
        );
        engine.sync(None).await.unwrap();
        Harness { _tmp: tmp, engine }
    }

    /// [`Harness::new`] with a second domain `lab`, decided "serve
    /// everything" like `eng` and private to the account `keeper`, so an
    /// unattended session's read limit hides it.
    async fn with_private_lab() -> Harness {
        let h = Harness::with_domains(&["eng", "lab"]).await;
        let auth = Arc::new(
            crystalline_service::rest::AuthStore::open(&h.root().join("web-auth.db"))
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
        h
    }

    /// The folder the domains of this harness live in.
    fn root(&self) -> &std::path::Path {
        self._tmp.path()
    }

    /// A connection on the modern lifecycle: the client opens with
    /// `server/discover`, which since rmcp 3.5.1 chooses no lifecycle, and its
    /// first complete modern request then arms rmcp's per-request-metadata
    /// latch and puts every later request on the modern dispatch (see the
    /// module doc). The server half comes back unwaited.
    async fn connect_modern(
        &self,
    ) -> (
        RunningService<RoleClient, Recorder>,
        ServedSession<McpServer>,
        Recorder,
    ) {
        self.connect_modern_to(McpServer::new(self.engine.clone()))
            .await
    }

    /// [`Harness::connect_modern`] to `server`, a server this harness's
    /// engine was given with settings of its own.
    async fn connect_modern_to(
        &self,
        server: McpServer,
    ) -> (
        RunningService<RoleClient, Recorder>,
        ServedSession<McpServer>,
        Recorder,
    ) {
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let server = ServedSession::spawn(server, server_io);
        let recorder = Recorder::default();
        let client = recorder
            .clone()
            .serve_with_lifecycle(
                client_io,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![newest_served()],
                },
            )
            .await
            .expect("the server answers server/discover");
        // The discover chose no lifecycle (rmcp 3.5.1), so the server half is
        // handed back unwaited: the client's first modern request chooses it.
        (client, server, recorder)
    }

    /// A connection on the legacy `initialize` handshake, which is what every
    /// client we serve today uses.
    async fn connect_legacy(
        &self,
    ) -> (
        RunningService<RoleClient, Recorder>,
        RunningService<RoleServer, McpServer>,
        Recorder,
    ) {
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let engine = self.engine.clone();
        let server_task =
            tokio::spawn(
                async move { rmcp::serve_server(McpServer::new(engine), server_io).await },
            );
        let recorder = Recorder::default();
        let client = rmcp::serve_client(recorder.clone(), client_io)
            .await
            .unwrap();
        let server = server_task.await.unwrap().unwrap();
        (client, server, recorder)
    }
}

/// The newest revision this server advertises. Every modern-lifecycle test
/// drives that one, so the file follows the advertised set rather than pinning
/// a revision of its own.
fn newest_served() -> ProtocolVersion {
    crystalline_service::mcp::SERVED_PROTOCOL_VERSIONS
        .last()
        .unwrap()
        .clone()
}

/// Set `github.enabled` through the tool, and prove the write landed.
///
/// This is the call that used to push an unsolicited
/// `notifications/tools/list_changed`. Asserting the snapshot matters: in rmcp
/// 3.1.2 a parameter-deserialization failure comes back as a **tool-level**
/// error, so a malformed `configure` call answers `Ok` with `is_error` set and
/// changes nothing - a silence test would then pass for the wrong reason.
async fn set_github_enabled(peer: &rmcp::service::Peer<RoleClient>, want: bool) {
    let result = peer
        .call_tool(
            CallToolRequestParams::new("configure".to_string()).with_arguments(
                json!({ "set": { "github.enabled": want.to_string() } })
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .expect("configure answers rather than failing at the protocol level");
    let body = serde_json::to_value(&result).unwrap();
    let text = body
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let snapshot: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    assert_ne!(
        snapshot["github"]["github_enabled"],
        json!(!want),
        "the setting must actually read {want}, or the silence below proves nothing: {body}"
    );
}

/// Turn `github.enabled` on through the tool, the direction every test here
/// starts from.
async fn flip_github_enabled(peer: &rmcp::service::Peer<RoleClient>) {
    set_github_enabled(peer, true).await;
}

async fn tool_names(peer: &rmcp::service::Peer<RoleClient>) -> Vec<String> {
    peer.list_tools(Default::default())
        .await
        .unwrap()
        .tools
        .iter()
        .map(|t| t.name.to_string())
        .collect()
}

/// Wait briefly for a notification on a subscription stream, returning `None`
/// when the stream stays silent. Silence is the expected answer everywhere in
/// this file, so the wait is short on purpose.
async fn next_within(subscription: &mut Subscription) -> Option<ServerNotification> {
    match tokio::time::timeout(std::time::Duration::from_millis(300), subscription.next()).await {
        Ok(Ok(notification)) => notification,
        Ok(Err(e)) => panic!("the subscription stream failed: {e}"),
        Err(_) => None,
    }
}

// --- the two inherited MUSTs, read off the wire -----------------------------

/// A raw JSON-RPC conversation over the same duplex transport the stdio bridge
/// uses, so the bytes are asserted rather than an rmcp client's interpretation
/// of them.
struct Wire {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
}

impl Wire {
    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.write.write_all(line.as_bytes()).await.unwrap();
        self.write.flush().await.unwrap();
    }

    /// The next message the server sends, or `None` if it stays silent.
    async fn recv(&mut self) -> Option<Value> {
        match tokio::time::timeout(
            std::time::Duration::from_millis(500),
            self.lines.next_line(),
        )
        .await
        {
            Ok(Ok(Some(line))) => Some(serde_json::from_str(&line).unwrap()),
            _ => None,
        }
    }
}

/// The `_meta` every request must carry once the metadata latch is armed
/// (`handler/server.rs:76-99`): the two `DRAFT_REQUIRED_KEYS`
/// (`model/meta.rs:400-403`), at an advertised version.
fn required_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": newest_served().as_str(),
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// **The two server MUSTs, asserted rather than assumed.**
///
/// `/basic/patterns/subscriptions` requires the acknowledgment
/// (`notifications/subscriptions/acknowledged`) to be the first message on the
/// subscription and to carry the subscription id in `_meta`. Both are
/// implemented by `SubscriptionContext::establish` (rmcp 3.1.2
/// `service/server.rs:337-375`: it builds the sink, attaches a
/// `NotificationMetaObject` with `set_subscription_id(request.id)` at `:353-355`
/// and sends the acknowledgment before returning the context our `listen` is
/// handed). We inherit both; this test is what turns "inherited" into
/// "verified", and it reads the wire because that is where the obligation is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_acknowledgment_is_the_first_message_and_names_the_subscription() {
    let h = Harness::new().await;
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let mut server = ServedSession::spawn(McpServer::new(h.engine.clone()), server_io);

    let (read, write) = tokio::io::split(client_io);
    let mut wire = Wire {
        write,
        lines: tokio::io::BufReader::new(read).lines(),
    };

    // Discover first, as a modern client does. It chooses no lifecycle; the
    // `subscriptions/listen` below is the first complete modern request, and
    // that one arms the latch (see the module doc).
    wire.send(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "server/discover",
        "params": { "_meta": required_meta() },
    }))
    .await;
    let discovered = wire.recv().await.expect("server/discover is answered");
    assert_eq!(discovered["id"], json!(1));
    assert!(
        discovered["result"]["instructions"]
            .as_str()
            .is_some_and(|s| s.starts_with("CRYSTALLINE KNOWLEDGE ROUTING")),
        "the discover answer is the modern onboarding path: {discovered}"
    );

    wire.send(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "subscriptions/listen",
        "params": {
            "_meta": required_meta(),
            "notifications": { "toolsListChanged": true },
        },
    }))
    .await;

    let first = wire
        .recv()
        .await
        .expect("a subscription is acknowledged rather than refused");
    server.started().await;
    assert_eq!(
        first["method"], "notifications/subscriptions/acknowledged",
        "the acknowledgment MUST be the first message on the stream: {first}"
    );
    assert_eq!(
        first["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
        json!(2),
        "and it MUST carry the subscription id in _meta: {first}"
    );
    assert_eq!(
        first["params"]["notifications"]["toolsListChanged"],
        json!(true),
        "the accepted filter names what this stream will carry: {first}"
    );

    // The acknowledgment goes out before `listen` runs, so the flip waits
    // until the stream is registered.
    wait_for_subscribers(&h, 1, "the stream").await;
    // What follows it is the announcement, and it names this subscription in
    // the same `_meta` slot the acknowledgment used - `SubscriptionSink::send`
    // re-attaches the id to everything it carries (`:184-257`).
    wire.send(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "_meta": required_meta(),
            "name": "configure",
            "arguments": { "set": { "github.enabled": "true" } },
        },
    }))
    .await;

    let mut seen = Vec::new();
    while let Some(message) = wire.recv().await {
        let done = message["id"] == json!(3);
        seen.push(message);
        if done {
            break;
        }
    }
    let answered = seen.iter().any(|m| m["id"] == json!(3));
    assert!(answered, "the configure call was answered: {seen:?}");
    let pushed: Vec<&Value> = seen
        .iter()
        .filter(|m| m["method"] == "notifications/tools/list_changed")
        .collect();
    assert_eq!(
        pushed.len(),
        1,
        "the moved list is announced exactly once: {seen:?}"
    );
    assert_eq!(
        pushed[0]["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
        json!(2),
        "and it names the subscription it rode in on: {}",
        pushed[0]
    );

    drop(wire);
    drop(server);
}

// --- the subscription path itself -------------------------------------------

/// A modern client can open a subscription, and the acknowledgment names
/// exactly the categories it asked for out of the ones we can deliver.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_client_opens_a_subscription_for_the_categories_it_asks_for() {
    let h = Harness::new().await;
    let (client, _server, _recorder) = h.connect_modern().await;

    let subscription = client
        .peer()
        .listen(SubscriptionFilter::builder().tools_list_changed().build())
        .await
        .expect("subscriptions/listen is served on the modern lifecycle");

    assert_eq!(subscription.acknowledged().tools_list_changed, Some(true));
    assert_eq!(
        subscription.acknowledged().prompts_list_changed,
        None,
        "a category the client did not ask for is never accepted for it"
    );
    assert_eq!(subscription.acknowledged().resources_list_changed, None);
}

/// A filter naming something this server cannot deliver is narrowed to what it
/// can. Resource subscriptions (`notifications/resources/updated`) are the
/// case: the shipped skills are static for a binary's lifetime, so `get_info`
/// deliberately does not enable `resources.subscribe`, and both our own
/// accepted filter and rmcp's intersection against the advertised capabilities
/// (`handler/server.rs:157-160`) drop it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_category_this_server_cannot_deliver_is_narrowed_away() {
    let h = Harness::new().await;
    let (client, _server, _recorder) = h.connect_modern().await;

    let mut requested = SubscriptionFilter::builder()
        .tools_list_changed()
        .prompts_list_changed()
        .resources_list_changed()
        .build();
    requested.resource_subscriptions = Some(vec!["skill://crystalline/SKILL.md".to_string()]);

    let subscription = client
        .peer()
        .listen(requested)
        .await
        .expect("subscriptions/listen is served on the modern lifecycle");

    assert_eq!(subscription.acknowledged().tools_list_changed, Some(true));
    assert_eq!(subscription.acknowledged().prompts_list_changed, Some(true));
    assert_eq!(
        subscription.acknowledged().resources_list_changed,
        Some(true)
    );
    assert_eq!(
        subscription.acknowledged().resource_subscriptions,
        None,
        "a resource subscription is not something this server can deliver"
    );
}

/// **A subscriber is told when the tool list moves, and told only on the
/// stream.**
///
/// `github.enabled` gates the listing of the six collaboration tools, so
/// flipping it is the one thing a client can ask this server to do that
/// changes what `tools/list` returns. The notification rides the subscription
/// - `Recorder` watches the off-stream channel and must stay empty, since from
/// 2026-07-28 an unsolicited push has no channel at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscribed_client_is_told_when_the_tool_list_moves() {
    let h = Harness::new().await;
    let (client, _server, recorder) = h.connect_modern().await;

    let mut subscription = client
        .peer()
        .listen(
            SubscriptionFilter::builder()
                .tools_list_changed()
                .prompts_list_changed()
                .resources_list_changed()
                .build(),
        )
        .await
        .expect("subscriptions/listen is served on the modern lifecycle");

    let before = tool_names(client.peer()).await;
    flip_github_enabled(client.peer()).await;
    let after = tool_names(client.peer()).await;
    assert_eq!(
        after.len(),
        before.len() + 6,
        "the six collaboration tools arrived: {before:?} -> {after:?}"
    );

    let announced = next_within(&mut subscription)
        .await
        .expect("a moved list is announced on the stream");
    assert!(
        matches!(
            &announced,
            ServerNotification::ToolListChangedNotification(_)
        ),
        "and what is announced is the tool list: {announced:?}"
    );
    assert!(
        next_within(&mut subscription).await.is_none(),
        "one flip, one notification: the resources and prompts lists did not move"
    );

    // A configure call that writes the value the setting already had moves no
    // list, so it announces nothing. This is why the gate is read either side
    // of the write rather than parsed out of the request.
    set_github_enabled(client.peer(), true).await;
    assert!(
        next_within(&mut subscription).await.is_none(),
        "a configure call that changed no effective setting announced nothing"
    );

    // And the gate closing is a moved list exactly as the gate opening was.
    set_github_enabled(client.peer(), false).await;
    assert!(
        matches!(
            next_within(&mut subscription).await,
            Some(ServerNotification::ToolListChangedNotification(_))
        ),
        "the off direction is announced too: the six tools left the list"
    );

    assert!(
        recorder.seen().is_empty(),
        "nothing arrives off the stream: an unsolicited push has no channel in this era: {:?}",
        recorder.seen()
    );
}

/// **A flip that never touches the MCP server still reaches its subscribers.**
///
/// `github.enabled` is one shared setting on one shared engine, and three
/// callers write it: the `configure` tool, `crystalline config set` over the
/// control socket (`control.rs`, which calls exactly the engine method below)
/// and Fluid's Connect button through the REST API (`rest::github_settings::
/// ensure_enabled`, which calls it too). All three move every connected peer's
/// tool list, so the announcement lives on `Engine::configure` rather than on
/// the MCP handler - this test drives that seam with no MCP `configure` call
/// anywhere in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flip_from_outside_the_mcp_server_still_reaches_a_subscriber() {
    let h = Harness::new().await;
    let (client, _server, recorder) = h.connect_modern().await;

    let mut subscription = client
        .peer()
        .listen(SubscriptionFilter::builder().tools_list_changed().build())
        .await
        .expect("subscriptions/listen is served on the modern lifecycle");

    let before = tool_names(client.peer()).await;
    h.engine
        .configure(&ConfigureAction::Set {
            key: "github.enabled".to_string(),
            value: "true".to_string(),
        })
        .await
        .expect("the control and REST paths write the setting through this method");
    let after = tool_names(client.peer()).await;
    assert_eq!(
        after.len(),
        before.len() + 6,
        "the list moved for this peer: {before:?} -> {after:?}"
    );

    let announced = next_within(&mut subscription)
        .await
        .expect("a list moved by the control or REST path is announced too");
    assert!(
        matches!(
            &announced,
            ServerNotification::ToolListChangedNotification(_)
        ),
        "and what is announced is the tool list: {announced:?}"
    );
    assert!(
        recorder.seen().is_empty(),
        "still only on the stream: {:?}",
        recorder.seen()
    );
}

/// The other half of the same rule: a modern peer that opened no subscription
/// is told nothing, even though its list moved exactly as the subscriber's
/// did. Being on the modern lifecycle is not consent; opening the stream is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_client_that_never_subscribed_is_told_nothing() {
    let h = Harness::new().await;
    let (client, _server, recorder) = h.connect_modern().await;

    let before = tool_names(client.peer()).await;
    flip_github_enabled(client.peer()).await;
    let after = tool_names(client.peer()).await;
    assert_eq!(
        after.len(),
        before.len() + 6,
        "the list really did move for this peer too: {before:?} -> {after:?}"
    );

    // The send is fire-and-forget, so give it a moment to be wrong in.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        recorder.seen().is_empty(),
        "a peer that opened no stream has nowhere to be notified: {:?}",
        recorder.seen()
    );
}

/// Polls the registry until it holds exactly `expected` sinks, failing with
/// `what` after 5s. Both edges of a subscription's life are asynchronous with
/// the client's view of them (the acknowledgment precedes registration, and
/// cancellation is a notification), so the tests wait for the state instead
/// of trusting a window.
async fn wait_for_subscribers(h: &Harness, expected: usize, what: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    // Seeded too: a skill changed while a registration reads its first list
    // is in that list, so a test waits for it before it changes one.
    while h.engine.list_subscribers().len() != expected
        || h.engine.list_subscribers().seeded_len() != expected
    {
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: expected {expected} registered sink(s) after 5s, found {}",
            h.engine.list_subscribers().len()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// A subscription that ended leaves nothing behind that a later flip would
/// try to write to. `SubscriptionSink` holds a `Peer` and a child cancellation
/// token (`service/server.rs:139-144`), so a registry that kept dead entries
/// would pin them for the process's life; the guard in `McpServer::listen`
/// drops the entry when the stream ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_subscription_is_unregistered_rather_than_written_to() {
    let h = Harness::new().await;
    let (client, _server, _recorder) = h.connect_modern().await;

    let subscription = client
        .peer()
        .listen(SubscriptionFilter::builder().tools_list_changed().build())
        .await
        .expect("subscriptions/listen is served on the modern lifecycle");
    // Registration is not synchronous with the client's return either: rmcp
    // sends the subscription acknowledgment in `SubscriptionContext::establish`
    // BEFORE the handler that registers the sink runs, so `listen` resolving
    // on the client only proves the acknowledgment arrived. Under full-suite
    // load the immediate assertion read 0 (2026-09-02); wait for the state.
    wait_for_subscribers(&h, 1, "the open stream is registered").await;

    drop(subscription);
    // Cancellation travels to the server as a notification, so the
    // unregistration is not synchronous with the drop. Poll for the state
    // instead of trusting one fixed window: under full-suite load a fixed
    // 200ms lost this race (locally and on the windows CI leg, 2026-08-31).
    wait_for_subscribers(&h, 0, "the ended stream left a sink behind").await;

    // And the flip still works with nobody listening.
    flip_github_enabled(client.peer()).await;
    assert!(
        tool_names(client.peer())
            .await
            .contains(&"share_changes".to_string()),
        "the list moved even with no subscriber to tell"
    );
}

/// Dropping the subscription handle cancels the listen request, and the session
/// keeps serving. `SubscriptionSink` holds a `Peer` and a child cancellation
/// token (`service/server.rs:139-144`), so a subscription that ended must leave
/// nothing behind that wedges the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_subscription_leaves_the_session_serving() {
    let h = Harness::new().await;
    let (client, _server, _recorder) = h.connect_modern().await;

    let subscription = client
        .peer()
        .listen(SubscriptionFilter::builder().tools_list_changed().build())
        .await
        .expect("subscriptions/listen is served on the modern lifecycle");
    let before = tool_names(client.peer()).await;
    drop(subscription);

    let after = tool_names(client.peer()).await;
    assert_eq!(before, after);
    assert!(!after.is_empty(), "the connection still serves its tools");
}

// --- the legacy era, which keeps its own answer ------------------------------

/// **No unsolicited push reaches a client that never asked for one.**
///
/// This is V3 itself. `configure` used to send `notifications/tools/list_changed`
/// whenever it flipped `github.enabled`, to whoever happened to be connected.
/// The flip does move the tool list again - the six collaboration tools are
/// listed only while the setting is on - but from 2026-07-28 an unsolicited
/// notification has no channel at all, so the announcement rides a
/// subscription or it does not happen. A legacy peer is the strictest case,
/// since it cannot subscribe and therefore can only ever be pushed at.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_peer_is_never_pushed_a_list_change_it_did_not_ask_for() {
    let h = Harness::new().await;
    let (client, _server, recorder) = h.connect_legacy().await;

    let before = tool_names(client.peer()).await;
    flip_github_enabled(client.peer()).await;
    let after = tool_names(client.peer()).await;
    assert_eq!(
        after.len(),
        before.len() + 6,
        "its list moved, and it will only learn that by asking again: {before:?} -> {after:?}"
    );

    // The push was fire-and-forget, so give it a moment to be wrong in.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        recorder.seen().is_empty(),
        "an unsolicited push reached a client that asked for nothing: {:?}",
        recorder.seen()
    );
}

/// A legacy peer asking to subscribe is still answered `method not found`, and
/// that answer is rmcp's rather than ours: `subscriptions/listen` does not exist
/// before 2026-07-28, so the handler branch refuses it whenever the request is
/// on the legacy lifecycle (`handler/server.rs:147-150`).
///
/// **This passes before and after this task**, which is the point: it is the
/// guard that keeps the new hooks from leaking into an era that has no such
/// method.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_peer_has_no_subscriptions_at_all() {
    let h = Harness::new().await;
    let (client, _server, _recorder) = h.connect_legacy().await;

    let error = client
        .peer()
        .listen(SubscriptionFilter::builder().tools_list_changed().build())
        .await
        .expect_err("subscriptions/listen does not exist in the legacy era");
    let text = error.to_string();
    assert!(
        text.contains("-32601") || text.to_ascii_lowercase().contains("method not found"),
        "the refusal names the missing method rather than something else: {text}"
    );
}

/// The advertised capabilities and the accepted filter say the same thing, so a
/// client is never offered a subscription for a category we do not advertise or
/// told about a capability it cannot subscribe to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_advertised_list_changed_capabilities_match_what_a_subscription_accepts() {
    let h = Harness::new().await;
    let (client, _server, _recorder) = h.connect_modern().await;

    let info = client.peer().peer_info().expect("the peer published info");
    let capabilities = info.capabilities.clone();
    assert!(
        capabilities
            .tools
            .as_ref()
            .and_then(|t| t.list_changed)
            .unwrap_or(false),
        "the tools list-changed capability is advertised"
    );

    let subscription = client
        .peer()
        .listen(
            SubscriptionFilter::builder()
                .tools_list_changed()
                .prompts_list_changed()
                .resources_list_changed()
                .build(),
        )
        .await
        .expect("subscriptions/listen is served on the modern lifecycle");
    let accepted = subscription.acknowledged();

    for (advertised, accepted, label) in [
        (
            capabilities.tools.as_ref().and_then(|c| c.list_changed),
            accepted.tools_list_changed,
            "tools",
        ),
        (
            capabilities.prompts.as_ref().and_then(|c| c.list_changed),
            accepted.prompts_list_changed,
            "prompts",
        ),
        (
            capabilities.resources.as_ref().and_then(|c| c.list_changed),
            accepted.resources_list_changed,
            "resources",
        ),
    ] {
        assert_eq!(
            advertised, accepted,
            "{label}: the capability and the accepted filter must agree"
        );
    }

    assert_eq!(
        capabilities.resources.as_ref().and_then(|c| c.subscribe),
        None,
        "resource subscriptions are not advertised, so none may be accepted"
    );
}

/// Of the three lists, only the tool list moves on `configure`, and only on
/// the one setting that gates it.
///
/// The prompts list reads `skills.serve` and `harness_onboarded`, both fixed
/// before the first request arrives. The resources list moves only with the
/// skills a caller is served (see
/// `a_subscriber_is_told_when_a_domain_skill_appears`), which neither a flip
/// nor a new virtual domain touches. That is the premise behind sending
/// exactly one notification per flip rather than three.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_tool_list_moves_and_only_on_the_setting_that_gates_it() {
    let h = Harness::new().await;
    let (client, _server, _recorder) = h.connect_modern().await;
    let peer = client.peer();

    let before = (
        tool_names(peer).await,
        peer.list_resources(Default::default())
            .await
            .unwrap()
            .resources
            .len(),
        peer.list_prompts(Default::default())
            .await
            .unwrap()
            .prompts
            .len(),
    );

    flip_github_enabled(peer).await;
    let _ = peer
        .call_tool(
            CallToolRequestParams::new("add_domain".to_string()).with_arguments(
                json!({ "domain": "second", "virtual": true })
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await;

    let after = (
        tool_names(peer).await,
        peer.list_resources(Default::default())
            .await
            .unwrap()
            .resources
            .len(),
        peer.list_prompts(Default::default())
            .await
            .unwrap()
            .prompts
            .len(),
    );
    assert_eq!(
        after.0.len(),
        before.0.len() + 6,
        "the tool list moved by the six collaboration tools: {:?} -> {:?}",
        before.0,
        after.0
    );
    assert_eq!(
        (before.1, before.2),
        (after.1, after.2),
        "and neither of the other two lists moved at all"
    );
}

/// The lifecycle these tests drive really is the modern one, so none of the
/// subscription assertions above can pass on a connection that would never
/// reach the subscription branch at all. **A guard rather than a red:** it
/// passes before and after this task.
///
/// Since rmcp 3.5.1 the discover alone chooses no lifecycle, so the guard
/// sends a first complete modern request and only then looks at the server:
/// rmcp has handed back a running session (the lifecycle is chosen) and that
/// session never saw an `initialize` (no peer info), so it is the modern one
/// with its latch armed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_modern_lifecycle_is_what_these_tests_actually_drive() {
    let h = Harness::new().await;
    let (client, mut server, _recorder) = h.connect_modern().await;

    // A legacy connection answers `initialize`; a modern one never sends it and
    // learns the same version from `server/discover`.
    let info = client.peer().peer_info().expect("the peer published info");
    assert_eq!(info.protocol_version, newest_served());

    client
        .list_all_tools()
        .await
        .expect("the first modern request is served");
    let running = server.started().await;
    assert!(
        running.peer().peer_info().is_none(),
        "the session was chosen by a modern request, not by an initialize"
    );
    assert!(
        ClientConfig::default().protocol_version >= ProtocolVersion::V_2025_03_26,
        "sanity: the rmcp client default is a real revision"
    );
}

// --- the skill list, announced per subscriber --------------------------------

const TIDE_TABLES_MD: &[u8] =
    b"---\nname: tide-tables\ndescription: Reads the tide tables.\n---\n\n# tide-tables\n";

/// A new skill in a decided domain moves a subscriber's skill list, so it is
/// told on its stream, and a sync that moved nothing tells it nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscriber_is_told_when_a_domain_skill_appears() {
    let h = Harness::new().await;
    let (client, _server, recorder) = h.connect_modern().await;
    let mut sub = client
        .peer()
        .listen(
            SubscriptionFilter::builder()
                .resources_list_changed()
                .build(),
        )
        .await
        .unwrap();
    wait_for_subscribers(&h, 1, "the stream").await;
    write_provisioned_skill(
        &h.root().join("eng"),
        "tide-tables",
        &[("SKILL.md", TIDE_TABLES_MD)],
    );
    h.engine.sync(Some("eng")).await.unwrap();
    let announced = next_within(&mut sub).await.expect("one notification");
    assert!(
        matches!(
            announced,
            ServerNotification::ResourceListChangedNotification(_)
        ),
        "what is announced is the resource list: {announced:?}"
    );
    h.engine.sync(Some("eng")).await.unwrap();
    assert!(
        next_within(&mut sub).await.is_none(),
        "an unchanged set is not announced"
    );
    assert!(recorder.seen().is_empty(), "{:?}", recorder.seen());
}

/// A legacy peer cannot subscribe, so a skill change pushes it nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_peer_is_never_pushed_a_skill_change() {
    let h = Harness::new().await;
    let (_client, _server, recorder) = h.connect_legacy().await;
    write_provisioned_skill(
        &h.root().join("eng"),
        "tide-tables",
        &[("SKILL.md", TIDE_TABLES_MD)],
    );
    h.engine.sync(Some("eng")).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(recorder.unsolicited.lock().unwrap().is_empty());
}

// --- skill engrams, announced the same way -----------------------------------

/// A finished skill engram named `name` whose body says `body`.
fn skill_engram(name: &str, body: &str) -> String {
    format!(
        "---\ntype: skill\ntitle: {name}\npermalink: agent-skills/{name}\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-12-01\nname: {name}\ndescription: The {name} skill.\nversion: 1.0.0\n---\n\n# {name}\n\n{body}\n"
    )
}

/// A plain engram at `plain.md` whose body says `body`.
fn plain_engram(body: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: Plain\npermalink: plain\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-12-01\n---\n\n# Plain\n\n{body}\n"
    )
}

/// Open a resources subscription on a fresh modern connection and wait until
/// its sink is registered.
async fn subscribe_resources(
    h: &Harness,
) -> (
    RunningService<RoleClient, Recorder>,
    ServedSession<McpServer>,
    Subscription,
) {
    let (client, server, _recorder) = h.connect_modern().await;
    let sub = client
        .peer()
        .listen(
            SubscriptionFilter::builder()
                .resources_list_changed()
                .build(),
        )
        .await
        .unwrap();
    wait_for_subscribers(h, 1, "the stream").await;
    (client, server, sub)
}

/// `notifications/resources/list_changed` arrives on `sub`, else panic with
/// `what`.
async fn expect_list_changed(sub: &mut Subscription, what: &str) {
    let announced = next_within(sub)
        .await
        .unwrap_or_else(|| panic!("{what}: one notification"));
    assert!(
        matches!(
            announced,
            ServerNotification::ResourceListChangedNotification(_)
        ),
        "{what}: {announced:?}"
    );
}

/// A skill engram written, edited, given a file and overwritten with a plain
/// engram through the engine moves a subscriber's skill list each time, and
/// it is told each time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engram_change_sends_list_changed_to_a_subscriber() {
    let h = Harness::new().await;
    let (_client, _server, mut sub) = subscribe_resources(&h).await;

    h.engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "eng".to_string(),
            title: "Release checks".to_string(),
            content: Some("## Steps\n\nRun the checks.".to_string()),
            folder: Some("agent-skills".to_string()),
            engram_type: Some("skill".to_string()),
            tags: vec!["eng".to_string()],
            status: None,
            metadata: Some(json!({
                "name": "release-checks",
                "description": "Runs the release checks.",
                "version": "1.0.0"
            })),
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    expect_list_changed(&mut sub, "a new skill engram").await;

    h.engine
        .edit_engram(&crystalline_service::params::EditParams {
            identifier: "Release checks".to_string(),
            domain: "eng".to_string(),
            operation: "find_replace".to_string(),
            find_text: Some("Run the checks.".to_string()),
            content: Some("Run every check.".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    expect_list_changed(&mut sub, "a body edit").await;

    h.engine
        .attachment_write_as(
            "eng",
            "assets/skills/release-checks/check.sh",
            b"echo check\n".to_vec(),
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    expect_list_changed(&mut sub, "a skill file upload").await;

    h.engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "eng".to_string(),
            title: "Release checks".to_string(),
            content: Some("Not a skill any more.".to_string()),
            folder: Some("agent-skills".to_string()),
            engram_type: Some("engram".to_string()),
            tags: vec!["eng".to_string()],
            status: None,
            metadata: None,
            overwrite: true,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    expect_list_changed(&mut sub, "an overwrite that unmakes the skill").await;
    assert!(next_within(&mut sub).await.is_none(), "one each");
}

/// A skill engram edited by hand on disk is announced by the targeted pass
/// that picks it up, and so is a plain engram turned into a skill by hand; a
/// plain engram edited by hand is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hand_edit_of_a_skill_engram_is_announced() {
    let h = Harness::new().await;
    let eng = h.root().join("eng");
    std::fs::create_dir_all(eng.join("agent-skills")).unwrap();
    std::fs::write(
        eng.join("agent-skills/tide.md"),
        skill_engram("tide", "Read the table."),
    )
    .unwrap();
    std::fs::write(eng.join("plain.md"), plain_engram("Nothing.")).unwrap();
    h.engine.sync(Some("eng")).await.unwrap();
    let (_client, _server, mut sub) = subscribe_resources(&h).await;

    std::fs::write(
        eng.join("agent-skills/tide.md"),
        skill_engram("tide", "Read the table twice."),
    )
    .unwrap();
    h.engine
        .sync_paths("eng", vec!["agent-skills/tide.md".to_string()])
        .await
        .unwrap();
    expect_list_changed(&mut sub, "a hand edit of a skill engram").await;

    std::fs::write(eng.join("plain.md"), plain_engram("Still nothing.")).unwrap();
    h.engine
        .sync_paths("eng", vec!["plain.md".to_string()])
        .await
        .unwrap();
    assert!(
        next_within(&mut sub).await.is_none(),
        "a plain engram edited by hand moves no skill"
    );

    std::fs::write(
        eng.join("plain.md"),
        skill_engram("plain", "Now a skill.").replace("agent-skills/plain", "plain"),
    )
    .unwrap();
    h.engine
        .sync_paths("eng", vec!["plain.md".to_string()])
        .await
        .unwrap();
    expect_list_changed(&mut sub, "an engram made a skill by hand").await;
}

/// A skill engram named `name` written into `domain` through the engine.
async fn write_skill(h: &Harness, domain: &str, name: &str) {
    h.engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: domain.to_string(),
            title: name.to_string(),
            content: Some("## Steps\n\nRun the checks.".to_string()),
            folder: Some("agent-skills".to_string()),
            engram_type: Some("skill".to_string()),
            tags: vec![domain.to_string()],
            status: None,
            metadata: Some(json!({
                "name": name,
                "description": format!("The {name} skill."),
                "version": "1.0.0"
            })),
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
}

/// An unattended stdio session subscribes with the read limit it is
/// answered by, so a skill that appears in a domain its limit hides tells
/// it nothing, while the owner's interactive session, the control, is told;
/// a skill in a domain it may read tells it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unattended_session_is_never_told_about_a_domain_its_limit_hides() {
    let h = Harness::with_private_lab().await;
    let (_owner_client, _owner_server, mut owner) = subscribe_resources(&h).await;
    let (run_client, _run_server, _recorder) = h
        .connect_modern_to(McpServer::new(h.engine.clone()).with_unattended(true))
        .await;
    let mut run = run_client
        .peer()
        .listen(
            SubscriptionFilter::builder()
                .resources_list_changed()
                .build(),
        )
        .await
        .unwrap();
    wait_for_subscribers(&h, 2, "both streams").await;

    write_skill(&h, "lab", "lab-checks").await;
    expect_list_changed(&mut owner, "the owner reads lab").await;
    assert!(
        next_within(&mut run).await.is_none(),
        "lab is hidden from the unattended session"
    );

    write_skill(&h, "eng", "eng-checks").await;
    expect_list_changed(&mut run, "the unattended session reads eng").await;
    expect_list_changed(&mut owner, "and so does the owner").await;
    assert!(next_within(&mut run).await.is_none(), "once");
}

/// The stdio twin of the HTTP `a_run_that_ends_while_listening_falls_back_to_the_built_ins`:
/// a listening session's audience is derived again at every compute. The
/// owner's interactive session reads like the owner's run while a lease is
/// live, so a skill in lab (hidden from a run on eng) tells it nothing; once
/// the lease is given back, the next change in lab tells it, as its list now
/// holds lab again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_ends_while_a_stdio_session_listens_takes_effect_at_the_next_announce() {
    use crystalline_core::automation::Loop;
    let h = Harness::with_private_lab().await;
    let (_client, _server, mut sub) = subscribe_resources(&h).await;
    wait_for_subscribers(&h, 1, "the owner's stream").await;

    let taken = h
        .engine
        .automation_lease_take(
            Loop::Evolve,
            "eng",
            "cli",
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    let token = taken["token"].as_str().expect("a lease token").to_string();
    write_skill(&h, "lab", "during-run").await;
    assert!(
        next_within(&mut sub).await.is_none(),
        "during the run on eng, lab is hidden from the session"
    );
    write_skill(&h, "eng", "eng-checks").await;
    expect_list_changed(&mut sub, "the run reads eng").await;

    h.engine
        .automation_lease_release(
            Loop::Evolve,
            "eng",
            &token,
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    write_skill(&h, "lab", "after-run").await;
    expect_list_changed(&mut sub, "after the run its list holds lab again").await;
    assert!(next_within(&mut sub).await.is_none(), "once");
}

/// A domain renamed while an unattended stdio session listens stays hidden
/// from it on the live path: its audience is derived again from the
/// session, and the renamed domain keeps its readers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_domain_renamed_while_a_stdio_run_listens_stays_hidden() {
    let h = Harness::with_private_lab().await;
    let (_owner_client, _owner_server, mut owner) = subscribe_resources(&h).await;
    let (run_client, _run_server, _recorder) = h
        .connect_modern_to(McpServer::new(h.engine.clone()).with_unattended(true))
        .await;
    let mut run = run_client
        .peer()
        .listen(
            SubscriptionFilter::builder()
                .resources_list_changed()
                .build(),
        )
        .await
        .unwrap();
    wait_for_subscribers(&h, 2, "both streams").await;

    h.engine
        .rename_domain(
            "lab",
            "lab2",
            true,
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    // The rename itself may move the owner's list; drain it. The run is
    // told nothing: lab was hidden from it, and lab2 is too.
    while next_within(&mut owner).await.is_some() {}
    assert!(
        next_within(&mut run).await.is_none(),
        "the rename of a hidden domain tells the run nothing"
    );

    write_skill(&h, "lab2", "lab-checks").await;
    expect_list_changed(&mut owner, "the owner reads lab2").await;
    assert!(
        next_within(&mut run).await.is_none(),
        "lab2 is lab, hidden from the unattended session"
    );
    write_skill(&h, "eng", "eng-checks").await;
    expect_list_changed(&mut run, "the unattended session reads eng").await;
}
