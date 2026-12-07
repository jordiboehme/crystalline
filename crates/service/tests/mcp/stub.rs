//! In-process rmcp duplex tests for the degraded status server.
//!
//! A `tokio::io::duplex` pair connects a real rmcp client to a
//! [`DegradedServer`] in the same process, driving the actual JSON-RPC
//! initialize handshake, `tools/list` and `tools/call`. `StubStatus`'s fields
//! are public, so the status is built directly with no lock, socket or
//! environment involved; the same duplex pattern as `tests/mcp/mcp_instructions.rs`.

use crystalline_service::mcp::newest_legacy_handshake_version;
use crystalline_service::{DegradedServer, StubStatus};
use rmcp::model::{CallToolRequestParams, ClientConfig, ProtocolVersion};
use rmcp::service::RunningService;
use rmcp::{RoleClient, RoleServer, ServerHandler};
use serde_json::Value;

/// A newer-daemon-on-mcpb status: the upgrade-skew case whose copy points at
/// the releases page, so a single fixture exercises the interesting path.
fn mcpb_skew_status() -> StubStatus {
    StubStatus {
        reason: "cannot run an embedded MCP server: this process asked for the index, but another Crystalline instance already owns it: pid 4242, v99.0.0, started by serve, and its record says it bound 127.0.0.1:7411".to_string(),
        binary_version: crystalline_core::VERSION.to_string(),
        daemon_version: Some("99.0.0".to_string()),
        daemon_pid: Some(4242),
        channel: Some("mcpb".to_string()),
        bridge: None,
    }
}

/// Open one rmcp connection to a degraded server carrying `status`. The server
/// handshake blocks until the client sends `initialize`, so the two run
/// concurrently, exactly as in the healthy-server harness.
async fn connect(
    status: StubStatus,
) -> (
    RunningService<RoleClient, ()>,
    RunningService<RoleServer, DegradedServer>,
) {
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let server_task =
        tokio::spawn(
            async move { rmcp::serve_server(DegradedServer::new(status), server_io).await },
        );
    let client = rmcp::serve_client((), client_io).await.unwrap();
    let server = server_task.await.unwrap().unwrap();
    (client, server)
}

/// The text of a tool result's first content block.
fn first_text(result: &rmcp::model::CallToolResult) -> String {
    let v = serde_json::to_value(result).unwrap();
    v.pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initialize_succeeds_and_identifies_as_crystalline_with_degraded_copy() {
    let (client, _server) = connect(mcpb_skew_status()).await;
    let info = client
        .peer()
        .peer_info()
        .expect("the server sent its handshake");
    // `ServerPeerInfo::server_info` is optional because a discovery response
    // need not carry an identity (rmcp 3.1.2 `model.rs:1102`); an `initialize`
    // answer always does, so the unwrap is part of the assertion.
    let server_info = info
        .server_info
        .as_ref()
        .expect("the server identified itself");
    assert_eq!(server_info.name, "crystalline", "identifies as crystalline");
    assert_eq!(
        server_info.version,
        crystalline_core::VERSION,
        "at this binary's version"
    );
    let instructions = info
        .instructions
        .clone()
        .expect("degraded instructions present");
    assert!(
        instructions.contains("degraded mode"),
        "instructions announce degraded mode:\n{instructions}"
    );
    assert!(
        instructions.contains("https://github.com/jordiboehme/crystalline/releases"),
        "the mcpb skew points at the releases page:\n{instructions}"
    );
}

/// The degraded server serves the same protocol set as the healthy one, and
/// answers a version nobody serves the same way. It is stdio-only (`client.rs`
/// builds it on the bridge path), so it warns and answers rather than refusing:
/// a client that arrives here is already in a failure it is meant to be told
/// about, and refusing its handshake would replace the explanation with a dead
/// session.
///
/// The downgrade target is the newest revision that still has a handshake
/// rather than the newest we serve, which for the degraded server is
/// `get_info().protocol_version` itself - it keeps rmcp's default `initialize`,
/// so that field **is** `negotiate_protocol_version`'s `server_fallback`
/// (rmcp 3.1.2 `service/server.rs:590`). Left at `ServerInfo::default()` it
/// would be rmcp's `LATEST`, which moves when the crate does.
///
/// The requested string is deliberately one nobody implements: 2026-07-28 is
/// served now, and asking for it here would test the echo rather than the
/// downgrade.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_asking_for_an_unserved_protocol_version_is_answered_with_ours() {
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let server_task = tokio::spawn(async move {
        rmcp::serve_server(DegradedServer::new(mcpb_skew_status()), server_io).await
    });
    let mut info = ClientConfig::default();
    info.protocol_version =
        serde_json::from_value(serde_json::Value::String("2027-01-01".to_string())).unwrap();
    let client = rmcp::serve_client(info, client_io).await.unwrap();
    let server = server_task.await.unwrap().unwrap();
    let answered = client
        .peer()
        .peer_info()
        .as_ref()
        .map(|i| i.protocol_version.clone())
        .expect("the server answered initialize");
    assert_eq!(answered, newest_legacy_handshake_version());
    drop(client);
    drop(server);
}

/// The degraded server answers a handshake naming 2026-07-28 exactly as the
/// healthy one does - with the newest revision that still has a handshake,
/// rmcp 3.2.0's `negotiate_protocol_version` rule. A client cannot learn a
/// different answer from a failed start than it would have got from a healthy
/// one, which is the whole reason `supported_protocol_versions` is shared
/// rather than duplicated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_degraded_server_answers_an_era_handshake_like_the_healthy_one() {
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let server_task = tokio::spawn(async move {
        rmcp::serve_server(DegradedServer::new(mcpb_skew_status()), server_io).await
    });
    let mut info = ClientConfig::default();
    info.protocol_version = ProtocolVersion::V_2026_07_28;
    let client = rmcp::serve_client(info, client_io).await.unwrap();
    let server = server_task.await.unwrap().unwrap();
    let answered = client
        .peer()
        .peer_info()
        .as_ref()
        .map(|i| i.protocol_version.clone())
        .expect("the server answered initialize");
    assert_eq!(answered, newest_legacy_handshake_version());
    drop(client);
    drop(server);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tools_list_exposes_exactly_the_status_tool() {
    let (client, _server) = connect(mcpb_skew_status()).await;
    let tools = client.peer().list_all_tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(
        names,
        ["status"],
        "exactly one tool named status: {names:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calling_status_returns_the_json_payload() {
    let (client, _server) = connect(mcpb_skew_status()).await;
    let result = client
        .peer()
        .call_tool(CallToolRequestParams::new("status"))
        .await
        .unwrap();
    let payload: Value = serde_json::from_str(&first_text(&result)).expect("payload is JSON");
    assert_eq!(payload["available"], serde_json::json!(false));
    assert_eq!(payload["daemon_version"], serde_json::json!("99.0.0"));
    assert_eq!(payload["daemon_pid"], serde_json::json!(4242));
    assert_eq!(payload["channel"], serde_json::json!("mcpb"));
    assert!(
        payload["fix"].as_str().is_some_and(|f| !f.is_empty()),
        "fix present: {payload}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_real_tool_call_is_a_tool_error_carrying_the_fix() {
    let (client, _server) = connect(mcpb_skew_status()).await;
    // A client replaying a cached tool list from a healthy session calls a real
    // tool by name; it must learn why it failed, not get an opaque protocol
    // error, so the call succeeds at the protocol level with is_error set.
    let result = client
        .peer()
        .call_tool(CallToolRequestParams::new("search_engrams"))
        .await
        .expect("a stale tool call is a tool-level error, not a protocol error");
    assert_eq!(
        result.is_error,
        Some(true),
        "the result is flagged an error"
    );
    let text = first_text(&result);
    assert!(
        text.contains("install it over the current extension"),
        "the error carries the fix to relay:\n{text}"
    );
}

/// The degraded server serves no skills: it declares no skills extension, so
/// rmcp answers `skills/list` with method not found before any handler runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_degraded_server_does_not_offer_skills() {
    let server = DegradedServer::new(mcpb_skew_status());
    assert!(!server.get_info().capabilities.supports_skills());
    let (client, _server) = connect(mcpb_skew_status()).await;
    let err = client
        .peer()
        .list_skills(None)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("-32601")
            || err.contains("method not found")
            || err.contains("MethodNotFound"),
        "{err}"
    );
}
