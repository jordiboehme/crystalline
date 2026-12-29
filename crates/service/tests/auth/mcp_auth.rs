//! The MCP gate: with `auth.mcp` on, an agent reaching the HTTP endpoint
//! authenticates before the transport sees its request.
//!
//! Driven against the production router (`daemon::http_router`, the same
//! construction `run_http` mounts) over a live loopback listener, because the
//! whole point of the gate is where it sits in that router - in front of the
//! streamable-HTTP service and behind nothing else, so `/health` and the JSON
//! API keep their own rules and a browser navigation still gets the app shell.
//!
//! The refusal is deliberately HTTP-level rather than a JSON-RPC error: an
//! unauthenticated caller never opens a session, so there is no room to be
//! inside. Every rejected credential gets the identical answer - no header, a
//! wrong scheme, a token that never existed, a revoked one, one belonging to a
//! disabled account - so the response can never be read as an oracle telling an
//! attacker which half of a guess was right.
//!
//! Authenticating each request on its own is not the whole of it, though: a
//! session is protocol state rmcp routes by an id, so the gate also binds each
//! session to the identity that opened it and refuses anyone else who names it.
//! Two accounts that both hold valid tokens are still two accounts.

use crate::support::{McpTestSession, initialize_body_as, raw_post};

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use crystalline_core::config::{
    AuthConfig, DomainEntry, GitHubConfig, GlobalConfig, OriginConfig, ResponseFormat,
    ServiceConfig,
};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::Engine;
use crystalline_service::Scope;
use crystalline_service::daemon::http_router;
use crystalline_service::rest::{AgentLoops, AuthStore, Role};

/// A real temp-directory domain synced into an in-memory store, with
/// `auth.mcp` set to `mcp_auth`, `auth.proxy_headers` to `proxy_headers`,
/// `auth.oauth` to `oauth` - `None` included, which is the derived case - and
/// `auth.oidc.redirect_uri` to `redirect_uri`.
/// Modelled on the other service integration suites' engine builders; the
/// response format is pinned to plain JSON so no assertion here has to account
/// for TOON framing.
///
/// The forward-auth mode is a parameter so a test can prove it opens no door
/// here: this gate resolves personal MCP tokens and reads nothing else,
/// whatever a proxy in front says about the person.
///
/// `redirect_uri` is set on its own, with no issuer and no client beside it, on
/// purpose: single sign-on stays off (the relying party refuses a half
/// configured block), and the origin rule still reads the key, because it is
/// the one place an operator behind a Host-rewriting proxy has already written
/// this instance's public address.
async fn build_engine_with(
    mcp_auth: bool,
    proxy_headers: bool,
    oauth: Option<bool>,
    redirect_uri: Option<&str>,
) -> (tempfile::TempDir, Arc<Engine>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig::default();
    let dir = root.join("eng");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n",
    )
    .unwrap();
    cfg.domains
        .insert("eng".to_string(), DomainEntry::file(dir));
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    cfg.auth = Some(AuthConfig {
        mcp: Some(mcp_auth),
        proxy_headers: proxy_headers.then_some(true),
        // Passed through as it arrives, tri-state and all: `Some(false)` is
        // the explicit off every caller that is not about OAuth wants, since
        // with `mcp_auth` true an unset value derives back on, and `None` is
        // how the one test about that derivation asks for it.
        oauth,
        oidc: redirect_uri.map(|uri| crystalline_core::config::OidcConfig {
            redirect_uri: Some(uri.to_string()),
            ..crystalline_core::config::OidcConfig::default()
        }),
        ..AuthConfig::default()
    });
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(
        Engine::new(
            Arc::new(StoreLock::new(store)),
            cfg,
            None,
            Some(config_path),
        )
        // `remove_domain` sweeps the overlay journal under the state
        // directory, and that sweep removes a folder tree.
        .with_state_dir(root.join("state")),
    );
    engine.sync(None).await.unwrap();
    (tmp, engine)
}

/// Serve the production router on an ephemeral loopback port, handing back the
/// address, the temp directory that has to outlive the server, and the auth
/// store so a test can issue and revoke tokens against the very store the gate
/// resolves them through.
async fn serve_with_mcp_auth(
    mcp_auth: bool,
) -> (std::net::SocketAddr, tempfile::TempDir, Arc<AuthStore>) {
    serve_with_mcp_auth_and(mcp_auth, false, Some(false)).await
}

/// [`serve_with_mcp_auth`] with `auth.oauth` on beside the gate, which is the
/// only combination the setting allows: the tokens OAuth issues are checked at
/// that gate, so `auth.oauth` without `auth.mcp` refuses to start.
async fn serve_with_oauth() -> (std::net::SocketAddr, tempfile::TempDir, Arc<AuthStore>) {
    serve_with_mcp_auth_and(true, false, Some(true)).await
}

/// The instance an operator gets by turning `auth.mcp` on and nothing else:
/// `auth.oauth` unset, so it follows `auth.mcp` where the UI is served, which
/// is the shape `docs/deployment.md` recommends for a shared instance.
async fn serve_with_derived_oauth() -> (std::net::SocketAddr, tempfile::TempDir, Arc<AuthStore>) {
    serve_with_mcp_auth_and(true, false, None).await
}

/// [`serve_with_mcp_auth`] on an instance that also trusts the forward-auth
/// `Remote-*` headers, and serves OAuth when `oauth` is set.
async fn serve_with_mcp_auth_and(
    mcp_auth: bool,
    proxy_headers: bool,
    oauth: Option<bool>,
) -> (std::net::SocketAddr, tempfile::TempDir, Arc<AuthStore>) {
    serve_with(mcp_auth, proxy_headers, oauth, None).await
}

/// The tail every fixture in this file shares once its engine and auth store
/// are built: mount the production router, bind an ephemeral loopback port
/// and serve it on a spawned task.
///
/// Served the way `run_http` serves it, connect info included: the peer
/// address the first-run setup route reads lives in the extensions this adds,
/// and a plain router would leave it missing.
async fn spawn_serving(engine: Arc<Engine>, store: Arc<AuthStore>) -> std::net::SocketAddr {
    let router = http_router(engine, Arc::new(AtomicUsize::new(0)), &[], store, None).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr
}

/// The whole of what the suite can configure, for the two tests that need the
/// `auth.oidc.redirect_uri` override.
async fn serve_with(
    mcp_auth: bool,
    proxy_headers: bool,
    oauth: Option<bool>,
    redirect_uri: Option<&str>,
) -> (std::net::SocketAddr, tempfile::TempDir, Arc<AuthStore>) {
    let (tmp, engine) = build_engine_with(mcp_auth, proxy_headers, oauth, redirect_uri).await;
    let store = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    let addr = spawn_serving(engine, store.clone()).await;
    (addr, tmp, store)
}

/// A team domain in review mode - `review: overlay`, with the origin and
/// `github.enabled` review mode requires, since a domain that reviews changes
/// with nothing to propose to is a gate with no door - served on an instance
/// where `auth.mcp` is left off. That is the default install's legacy open
/// tier: nobody authenticates, so an HTTP agent reaches every tool as
/// [`crystalline_service::Scope::Anonymous`], which is exactly the shape that
/// puts a review-mode domain's missing-identity refusal in a write's path
/// without ever tripping the member-level gate `refuse_unwritable` guards.
async fn serve_reviewed_domain_with_mcp_auth_off()
-> (std::net::SocketAddr, tempfile::TempDir, Arc<AuthStore>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig::default();
    let dir = root.join("team");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: team\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# team\n\n## Scope\n\n- Everything about team\n\n## When to Use\n\n- Route here for team questions\n",
    )
    .unwrap();
    let mut entry = DomainEntry::file(dir);
    entry.review = Some(crystalline_core::config::ReviewMode::Overlay);
    entry.origin = Some(OriginConfig {
        repo: "acme/team".to_string(),
        path: None,
        branch: Some("main".to_string()),
        poll_secs: None,
    });
    cfg.domains.insert("team".to_string(), entry);
    cfg.github = Some(GitHubConfig {
        enabled: Some(true),
        ..GitHubConfig::default()
    });
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    // `auth.mcp` deliberately left unset: the default install this test is
    // about never turns it on.
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(
        Engine::new(
            Arc::new(StoreLock::new(store)),
            cfg,
            None,
            Some(config_path),
        )
        .with_state_dir(root.join("state")),
    );
    engine.sync(None).await.unwrap();
    let auth = Arc::new(AuthStore::open(&root.join("web-auth.db")).await.unwrap());
    let addr = spawn_serving(engine, auth.clone()).await;
    (addr, tmp, auth)
}

/// Serve a team instance that shares with personal GitHub identities, with the
/// gate on and nobody connected to anything.
///
/// Built in two phases, and both halves are load-bearing (the pattern is
/// `tests/mcp/mcp_modern_era.rs`'s `Harness::share_personally`). Phase one
/// subscribes a team domain through an injected mock forge, so no network is
/// touched and no credential is needed. Phase two re-opens the engine from the
/// config the subscription left on disk with NO provider injected: an injected
/// mock short-circuits credential resolution for both identity modes
/// (`Engine::resolve_share_provider`), so a test that kept it would never reach
/// the token store and never see the refusal this asserts on.
///
/// The token store is an empty temp directory throughout, which is what
/// "connected nothing yet" means here and is why the developer's real OS
/// keychain is never read.
async fn serve_personal_share_with_mcp_auth()
-> (std::net::SocketAddr, tempfile::TempDir, Arc<AuthStore>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let config_path = root.join("config.yaml");
    let token_store = root.join("token-store");
    let origins = root.join("origins");
    std::fs::create_dir_all(&token_store).unwrap();

    let mut cfg = GlobalConfig {
        github: Some(GitHubConfig {
            enabled: Some(true),
            ..GitHubConfig::default()
        }),
        service: Some(ServiceConfig {
            response_format: Some(ResponseFormat::Json),
            ..ServiceConfig::default()
        }),
        auth: Some(AuthConfig {
            mcp: Some(true),
            // Explicit off: with `auth.mcp` on and the UI at its default an
            // unset `auth.oauth` derives back on, and this fixture is about
            // the personal-token tier alone.
            oauth: Some(false),
            ..AuthConfig::default()
        }),
        ..GlobalConfig::default()
    };
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();

    let mock = Arc::new(crate::support::MockProvider::new());
    let commit = mock.add_commit(
        [(
            "MANIFEST.md".to_string(),
            b"---\ntype: manifest\ntitle: kb\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# kb\n\n## Scope\n\n- Everything\n\n## When to Use\n\n- Always\n"
                .to_vec(),
        )]
        .into_iter()
        .collect(),
    );
    mock.set_branch("main", &commit);
    let subscribing = Arc::new(
        Engine::new(
            Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap())),
            cfg.clone(),
            None,
            Some(config_path.clone()),
        )
        .with_token_store_dir(token_store.clone())
        .with_origin_provider(mock)
        .with_origins_dir(origins.clone()),
    );
    subscribing
        .origin_add(
            "team/knowledge",
            Some("kb"),
            None,
            None,
            Some(root.join("kb").to_str().unwrap()),
            None,
        )
        .await
        .unwrap();
    drop(subscribing);

    // Phase two, off the config the subscription wrote: the domain
    // registration is on disk, the mode is personal and no agent identity is
    // named, which is the one configuration in which an account actor and the
    // HTTP-agent actor refuse with different texts.
    cfg = crystalline_core::config::load_yaml(&config_path).unwrap();
    let github = cfg.github.get_or_insert_with(GitHubConfig::default);
    github.enabled = Some(true);
    github.share_identity = Some("personal".to_string());
    github.agent_identity = None;
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let engine = Arc::new(
        Engine::new(
            Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap())),
            cfg,
            None,
            Some(config_path),
        )
        .with_token_store_dir(token_store)
        .with_origins_dir(origins),
    );

    let store = Arc::new(AuthStore::open(&root.join("web-auth.db")).await.unwrap());
    let router = http_router(
        engine,
        Arc::new(AtomicUsize::new(0)),
        &[],
        store.clone(),
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (addr, tmp, store)
}

/// The `initialize` a legacy client opens with - the same shape
/// `tests/mcp/http_stream.rs` drives the handshake through, so a refusal here can
/// only be the gate and never a malformed body.
fn initialize_body() -> String {
    initialize_body_as("mcp-auth-test")
}

/// POST that handshake at the endpoint root, optionally presenting `bearer` as
/// the `Authorization` header verbatim (so a test can send a malformed one).
async fn post_initialize(
    addr: &std::net::SocketAddr,
    authorization: Option<&str>,
) -> reqwest::Response {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client
        .post(format!("http://{addr}/"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(initialize_body());
    if let Some(value) = authorization {
        request = request.header("authorization", value);
    }
    request.send().await.unwrap()
}

/// The revision whose requests carry their own `_meta` and route statelessly,
/// with no session in the picture at all.
const ERA: &str = "2026-07-28";

/// A modern-era `tools/list`: the era's two required `_meta` keys in the body
/// and the SEP-2243 standard headers beside them, which is the shape that
/// reaches the transport without ever touching a session.
async fn post_stateless_tools_list(
    addr: &std::net::SocketAddr,
    token: Option<&str>,
) -> reqwest::Response {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/list",
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": ERA,
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {
                    "name": "mcp-auth-test",
                    "version": "0.0.0"
                },
            }
        }
    })
    .to_string();
    let mut request = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{addr}/"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", ERA)
        .header("mcp-method", "tools/list")
        .body(body);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.send().await.unwrap()
}

/// The `notifications/initialized` a client sends straight after a successful
/// handshake, on the session the handshake minted.
async fn post_on_session(
    addr: &std::net::SocketAddr,
    session: &str,
    token: &str,
) -> reqwest::Response {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{addr}/"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", session)
        .header("authorization", format!("Bearer {token}"))
        .body(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .send()
        .await
        .unwrap()
}

/// The session id a successful handshake minted.
fn minted_session(response: &reqwest::Response) -> String {
    response
        .headers()
        .get("mcp-session-id")
        .expect("a legacy handshake mints a session")
        .to_str()
        .unwrap()
        .to_string()
}

/// Two accounts, each with a live token.
async fn two_agents(store: &AuthStore) -> (String, String) {
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    store
        .add_user("bob", "Bob", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    (
        store.issue_mcp_token("ada", "agent").await.unwrap().token,
        store.issue_mcp_token("bob", "agent").await.unwrap().token,
    )
}

/// The same, with a well-formed `Bearer` presentation of `token`.
async fn post_initialize_with_token(
    addr: &std::net::SocketAddr,
    token: Option<&str>,
) -> reqwest::Response {
    match token {
        Some(token) => post_initialize(addr, Some(&format!("Bearer {token}"))).await,
        None => post_initialize(addr, None).await,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthenticated_http_mcp_is_refused_at_the_door_when_auth_is_on() {
    let (addr, _guard, _store) = serve_with_mcp_auth(true).await;
    let resp = post_initialize(&addr, None).await;
    assert_eq!(resp.status(), 401);
    assert_eq!(resp.headers()["www-authenticate"], "Bearer");
    let body: serde_json::Value = resp.json().await.unwrap();
    let text = body["error"].as_str().unwrap();
    assert!(
        text.contains("Agent access"),
        "teaching text names the fix: {text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_valid_token_opens_the_session_and_a_revoked_one_stops_working() {
    let (addr, _guard, store) = serve_with_mcp_auth(true).await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let issued = store.issue_mcp_token("ada", "t").await.unwrap();
    let ok = post_initialize_with_token(&addr, Some(&issued.token)).await;
    assert_eq!(ok.status(), 200);
    // Drop the open SSE stream before revoking, so the next request is a fresh
    // decision rather than the same connection's answer.
    drop(ok);
    assert!(store.revoke_mcp_token("ada", issued.id).await.unwrap());
    let refused = post_initialize_with_token(&addr, Some(&issued.token)).await;
    assert_eq!(refused.status(), 401);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_auth_off_the_legacy_open_tier_still_serves() {
    let (addr, _guard, _store) = serve_with_mcp_auth(false).await;
    let resp = post_initialize_with_token(&addr, None).await;
    assert_eq!(resp.status(), 200);
}

/// **An unauthenticated agent's write into a review-mode domain is refused in
/// words a model can read, not a protocol error it renders opaquely.**
///
/// `refuse_unwritable` lets this caller through exactly as
/// `with_auth_off_the_legacy_open_tier_still_serves` shows it does: the
/// legacy open tier has no accounts to hold a member level, so review mode is
/// not a question that gate answers. What review mode still needs is
/// somebody to hold the draft `write_engram` would otherwise open, and an
/// unauthenticated HTTP agent has nobody. The engine refuses with
/// `OVERLAY_NEEDS_IDENTITY`, and this is the test that pins how that refusal
/// must arrive: as a `CallToolResult` with `isError`, the same shape
/// `refusal_is_readable` already checks for the domain-removal gate, and
/// never as the JSON-RPC error `to_error`'s default mapping would otherwise
/// give every other `Refused` message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unauthenticated_agents_overlay_write_answers_the_teaching_text() {
    let (addr, tmp, _store) = serve_reviewed_domain_with_mcp_auth_off().await;
    let session = McpTestSession::open(&addr, None).await;
    let raw = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "team",
                "title": "Anon Trace",
                "content": "- [fact] traced",
            }),
        )
        .await;
    refusal_is_readable(&raw, "an unauthenticated overlay write");
    let payload = payload_of(&raw);
    let text = payload["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        text.contains(crystalline_service::OVERLAY_NEEDS_IDENTITY),
        "the teaching text names the fix: {text}"
    );
    // The refusal is not only readable, it is a refusal: nothing landed in
    // the working tree the team reviewed, and no draft was opened under the
    // state directory either, the same pair `attachments.rs` pins for the
    // sibling verb.
    assert!(
        !tmp.path().join("team/anon-trace.md").exists(),
        "the refused write left the working tree untouched"
    );
    assert!(
        !tmp.path().join("state/overlays").exists(),
        "and drafted nothing under the state directory either"
    );
}

/// **An unauthenticated agent's share of a review-mode domain is refused in
/// the same teaching words its write is, not in a protocol error.**
///
/// Task 18 taught `share_changes` to say that a share of a reviewing domain is
/// a share of somebody's draft, so an agent that follows that sentence and
/// calls the verb with no identity has done exactly what it was told. The
/// engine answers `OVERLAY_NEEDS_IDENTITY` - the same refusal the write path
/// answers - and it has to arrive the same way: a `CallToolResult` carrying
/// `isError` and the text, rather than the JSON-RPC error `to_error` gives
/// every other `Refused` message, which a client renders opaquely and a model
/// cannot act on.
///
/// The identity is resolved ahead of the credential and ahead of every forge
/// call (`Engine::overlay_share_identity`), so this refusal is reached with
/// nothing connected and no network touched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unauthenticated_agents_share_answers_the_teaching_text() {
    let (addr, _tmp, _store) = serve_reviewed_domain_with_mcp_auth_off().await;
    let session = McpTestSession::open(&addr, None).await;
    let raw = session
        .call_tool("share_changes", serde_json::json!({ "domain": "team" }))
        .await;
    refusal_is_readable(&raw, "an unauthenticated share of a reviewing domain");
    let payload = payload_of(&raw);
    let text = payload["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        text.contains(crystalline_service::OVERLAY_NEEDS_IDENTITY),
        "the teaching text names the fix: {text}"
    );
}

/// **The other two verbs that resolve a sharer's identity answer the same
/// teaching refusal**, for the same reason `share_changes` does.
///
/// A withdrawal in a reviewing domain withdraws somebody's proposal of their
/// draft, and a conflict resolution settles somebody's draft against the
/// team's copy: both ask `Engine::overlay_share_identity` first, and an agent
/// with no identity holds no draft to withdraw or settle. The refusal is the
/// one that says how to get an identity, so it has to arrive readable -
/// `isError` with the text - rather than as the JSON-RPC error every other
/// `Refused` message keeps.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unauthenticated_agents_withdrawal_answers_the_teaching_text() {
    let (addr, _tmp, _store) = serve_reviewed_domain_with_mcp_auth_off().await;
    let session = McpTestSession::open(&addr, None).await;
    let raw = session
        .call_tool("withdraw_proposal", serde_json::json!({ "domain": "team" }))
        .await;
    refusal_is_readable(&raw, "an unauthenticated withdrawal in a reviewing domain");
    let payload = payload_of(&raw);
    let text = payload["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        text.contains(crystalline_service::OVERLAY_NEEDS_IDENTITY),
        "the teaching text names the fix: {text}"
    );
}

/// [`an_unauthenticated_agents_withdrawal_answers_the_teaching_text`]'s
/// sibling, for the verb that settles a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unauthenticated_agents_conflict_resolution_answers_the_teaching_text() {
    let (addr, _tmp, _store) = serve_reviewed_domain_with_mcp_auth_off().await;
    let session = McpTestSession::open(&addr, None).await;
    let raw = session
        .call_tool(
            "resolve_conflict",
            serde_json::json!({
                "domain": "team",
                "path": "plan.md",
                "resolution": "mine",
            }),
        )
        .await;
    refusal_is_readable(&raw, "an unauthenticated conflict resolution");
    let payload = payload_of(&raw);
    let text = payload["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        text.contains(crystalline_service::OVERLAY_NEEDS_IDENTITY),
        "the teaching text names the fix: {text}"
    );
}

/// Every way of failing the gate answers the same bytes. A refusal that said
/// "malformed token" for one input and "unknown token" for another would tell a
/// caller which half of a guess landed; there is exactly one refusal here, and
/// this test is what keeps it that way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_rejected_credential_gets_the_identical_refusal() {
    let (addr, _guard, store) = serve_with_mcp_auth(true).await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    // A live token whose account is then disabled: the account is the thing
    // that stopped being allowed, and the gate must not say so.
    let disabled = store.issue_mcp_token("ada", "disabled").await.unwrap();
    store.set_disabled("ada", true).await.unwrap();

    let baseline = post_initialize(&addr, None).await;
    assert_eq!(baseline.status(), 401);
    let baseline = baseline.text().await.unwrap();

    let presentations = [
        // No scheme at all.
        "cmt_0123456789abcdef".to_string(),
        // The wrong scheme, carrying something that looks right.
        format!("Basic {}", disabled.token),
        // Well formed, but nothing this store ever issued.
        format!("Bearer cmt_{}", "0".repeat(64)),
        // Not an MCP token's shape.
        "Bearer not-a-token".to_string(),
        // Empty credentials.
        "Bearer ".to_string(),
        // A real token belonging to a disabled account.
        format!("Bearer {}", disabled.token),
    ];
    for presentation in presentations {
        let resp = post_initialize(&addr, Some(&presentation)).await;
        assert_eq!(
            resp.status(),
            401,
            "presentation must be refused: {presentation}"
        );
        assert_eq!(resp.headers()["www-authenticate"], "Bearer");
        assert_eq!(
            resp.text().await.unwrap(),
            baseline,
            "refusal must be byte-identical to the no-header one: {presentation}"
        );
    }

    // And the same lowercase scheme a spec-following client may send is not a
    // refusal at all: scheme matching is case-insensitive.
    store.set_disabled("ada", false).await.unwrap();
    let issued = store.issue_mcp_token("ada", "live").await.unwrap();
    let ok = post_initialize(&addr, Some(&format!("bearer {}", issued.token))).await;
    assert_eq!(ok.status(), 200);
}

/// **A live agent token opens the MCP door, and is no identity on the JSON
/// API.** The door lets a live agent token in (what it may call is decided per
/// call, see `tests/remote/agents.rs`), on the handshake and on the stateless
/// modern-era path. A revoked or unknown agent token gets the bytes a missing
/// header gets. On `/api/v1` an agent token is answered exactly like a
/// request with no credential at all: the JSON API takes no bearer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_token_opens_the_mcp_door_and_is_no_identity_on_the_json_api() {
    let (addr, _guard, store) = serve_with_mcp_auth(true).await;
    let (_, live) = store
        .add_agent(
            "nightly",
            None,
            crystalline_service::rest::AgentLoops::Both,
            "root",
            "",
            crystalline_service::rest::AGENT_TOKEN_DEFAULT_TTL_SECS,
        )
        .await
        .unwrap();
    // The token really is live: the store resolves it.
    assert!(store.agent_for_token(&live.token).await.unwrap().is_some());
    let revoked = store
        .issue_agent_token("nightly", "second", 86_400)
        .await
        .unwrap();
    assert!(
        store
            .revoke_agent_token("nightly", revoked.id)
            .await
            .unwrap()
    );

    let baseline = post_initialize(&addr, None).await;
    assert_eq!(baseline.status(), 401);
    let baseline = baseline.text().await.unwrap();
    for token in [revoked.token.clone(), format!("cag_{}", "0".repeat(64))] {
        let resp = post_initialize(&addr, Some(&format!("Bearer {token}"))).await;
        assert_eq!(resp.status(), 401);
        assert_eq!(resp.headers()["www-authenticate"], "Bearer");
        assert_eq!(resp.text().await.unwrap(), baseline);
    }
    let opened = post_initialize(&addr, Some(&format!("Bearer {}", live.token))).await;
    assert_eq!(opened.status(), 200);
    let stateless = post_stateless_tools_list(&addr, Some(&live.token)).await;
    assert_eq!(stateless.status(), 200);

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for path in ["/api/v1/agents", "/api/v1/domains", "/api/v1/auth/me"] {
        let bare = client
            .get(format!("http://{addr}{path}"))
            .send()
            .await
            .unwrap();
        let with_agent = client
            .get(format!("http://{addr}{path}"))
            .bearer_auth(&live.token)
            .send()
            .await
            .unwrap();
        assert_eq!(with_agent.status(), bare.status(), "{path}");
        // `/auth/me` is public and answers "nobody" either way; the other two
        // are closed to a request with no session.
        if path != "/api/v1/auth/me" {
            assert_eq!(with_agent.status(), 401, "{path} served an agent token");
        }
        assert_eq!(
            with_agent.text().await.unwrap(),
            bare.text().await.unwrap(),
            "{path}"
        );
    }
}

/// With `auth.oauth` on too, a live agent token opens the door, and an agent
/// token nobody issued gets the OAuth refusal a missing header gets,
/// challenge header and body alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_agent_token_gets_the_oauth_refusal_byte_for_byte() {
    let (addr, _guard, store) = serve_with_oauth().await;
    let (_, live) = store
        .add_agent(
            "nightly",
            None,
            crystalline_service::rest::AgentLoops::Both,
            "root",
            "",
            crystalline_service::rest::AGENT_TOKEN_DEFAULT_TTL_SECS,
        )
        .await
        .unwrap();
    let opened = post_initialize(&addr, Some(&format!("Bearer {}", live.token))).await;
    assert_eq!(opened.status(), 200);
    let baseline = post_initialize(&addr, None).await;
    let agent = post_initialize(&addr, Some(&format!("Bearer cag_{}", "0".repeat(64)))).await;
    assert_eq!(agent.status(), 401);
    assert_eq!(agent.status(), baseline.status());
    let challenge = agent.headers()["www-authenticate"].clone();
    assert!(
        challenge.to_str().unwrap().contains("resource_metadata"),
        "{challenge:?}"
    );
    assert_eq!(challenge, baseline.headers()["www-authenticate"]);
    assert_eq!(agent.text().await.unwrap(), baseline.text().await.unwrap());
}

/// The gate wraps the transport, not the router: the health probe an
/// orchestrator polls and the JSON API's own auth rules are untouched by
/// `auth.mcp`. If the gate ever migrates up to the router, this is what fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_health_probe_and_the_json_api_keep_their_own_rules() {
    let (addr, _guard, _store) = serve_with_mcp_auth(true).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let health = client
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 200);
    // The API answers its own way (401 from the REST guard, not the MCP gate),
    // which is visible in the header the MCP gate always sets and this does not.
    let api = client
        .get(format!("http://{addr}/api/v1/domains"))
        .send()
        .await
        .unwrap();
    assert!(
        !api.headers().contains_key("www-authenticate"),
        "the JSON API must not be answered by the MCP gate"
    );
}

/// A session belongs to the account that opened it. Ada may go on using hers;
/// Bob, whose own token is perfectly good, may not borrow it - and the refusal
/// says only that the session is someone else's, never whose.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_is_bound_to_the_identity_that_opened_it() {
    let (addr, _guard, store) = serve_with_mcp_auth(true).await;
    let (ada, bob) = two_agents(&store).await;

    let handshake = post_initialize_with_token(&addr, Some(&ada)).await;
    assert_eq!(handshake.status(), 200);
    let session = minted_session(&handshake);
    drop(handshake);

    let mine = post_on_session(&addr, &session, &ada).await;
    assert!(
        mine.status().is_success(),
        "the account that opened the session keeps using it: {}",
        mine.status()
    );

    let borrowed = post_on_session(&addr, &session, &bob).await;
    assert_eq!(
        borrowed.status(),
        403,
        "another identity's valid token does not open someone else's session"
    );
    assert!(
        !borrowed.headers().contains_key("www-authenticate"),
        "nothing is wrong with the credential, so this is not a challenge"
    );
    let body: serde_json::Value = borrowed.json().await.unwrap();
    let text = body["error"].as_str().unwrap();
    assert_eq!(
        text,
        crystalline_service::MCP_SESSION_IDENTITY_MISMATCH,
        "the mismatch has its own body, distinct from the 401 teaching text"
    );
    assert!(
        !text.contains("ada"),
        "the refusal must not name the session's owner: {text}"
    );

    // Ending the session gives the claim up with it, so the gate's record
    // never outlives the transport's own state. Ada's own DELETE is
    // authenticated and matches, so it goes through; what is left afterwards is
    // an id nothing stands behind, which the transport itself refuses.
    let ended = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .delete(format!("http://{addr}/"))
        .header("mcp-session-id", &session)
        .header("authorization", format!("Bearer {ada}"))
        .send()
        .await
        .unwrap();
    assert!(
        ended.status().is_success(),
        "the owner may end her own session: {}",
        ended.status()
    );
    let stale = post_on_session(&addr, &session, &bob).await;
    assert_eq!(
        stale.status(),
        404,
        "with the claim released the transport answers for its own vanished session"
    );
}

/// The binding is about sessions and nothing else: a modern-era request carries
/// its own `_meta`, routes statelessly and names no session, so any
/// authenticated identity is served on it whoever else is connected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stateless_request_from_another_identity_is_untouched_by_the_binding() {
    let (addr, _guard, store) = serve_with_mcp_auth(true).await;
    let (ada, bob) = two_agents(&store).await;

    let handshake = post_initialize_with_token(&addr, Some(&ada)).await;
    assert_eq!(handshake.status(), 200);
    drop(handshake);

    let stateless = post_stateless_tools_list(&addr, Some(&bob)).await;
    assert_eq!(
        stateless.status(),
        200,
        "a session-less request is not bound to anyone"
    );
}

/// A revoked token stops working on the session it opened, and it is refused as
/// an authentication failure rather than as a mismatch: the token no longer
/// resolves at all, so the ordinary 401 path answers it before the binding is
/// ever consulted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_token_is_refused_on_the_session_it_opened() {
    let (addr, _guard, store) = serve_with_mcp_auth(true).await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let issued = store.issue_mcp_token("ada", "agent").await.unwrap();

    let handshake = post_initialize_with_token(&addr, Some(&issued.token)).await;
    assert_eq!(handshake.status(), 200);
    let session = minted_session(&handshake);
    drop(handshake);

    assert!(store.revoke_mcp_token("ada", issued.id).await.unwrap());
    let refused = post_on_session(&addr, &session, &issued.token).await;
    assert_eq!(
        refused.status(),
        401,
        "a revoked token is an authentication failure, not a mismatch"
    );
    assert_eq!(refused.headers()["www-authenticate"], "Bearer");
    let body: serde_json::Value = refused.json().await.unwrap();
    assert!(
        body["error"].as_str().unwrap().contains("Agent access"),
        "the ordinary teaching text answers it"
    );
}

/// The refusal does not depend on the shape of the request: a modern-era
/// (2026-07-28) request carries its own `_meta` and routes statelessly, by far
/// the most different path through the transport, and it is refused at the same
/// door with the same bytes as a legacy handshake.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unauthenticated_modern_era_request_is_refused_at_the_same_door() {
    let (addr, _guard, _store) = serve_with_mcp_auth(true).await;
    let baseline = post_initialize(&addr, None).await;
    assert_eq!(baseline.status(), 401);
    let baseline = baseline.text().await.unwrap();

    let refused = post_stateless_tools_list(&addr, None).await;
    assert_eq!(refused.status(), 401);
    assert_eq!(refused.headers()["www-authenticate"], "Bearer");
    assert_eq!(
        refused.text().await.unwrap(),
        baseline,
        "one refusal, whatever era the request speaks"
    );
}

// --- the session IS the account ---------------------------------------------
//
// Authenticating at the door is half of it. The other half is that the account
// the door resolved reaches the tool call: a write records the human the agent
// acted for, and a personal-identity share runs on that human's own GitHub
// credential rather than on the instance-wide agent account. Both are driven
// end to end here, through the real transport, because the whole claim is that
// the identity survives the trip from the HTTP request into the tool body.

/// **A write by an authenticated agent records the account it acted for.**
///
/// The provenance an engram carries is `generated.by`, and with the gate on it
/// names both halves of who wrote it: the client that asked, and the human
/// whose token opened the session. Without the identity reaching the tool body
/// this reads as the client alone, and an audit of who taught the instance what
/// would stop at "some agent".
///
/// The account arrives as `for-ada` rather than `for ada` because
/// `Engine::actor` runs every actor string through the engine's sanitizer,
/// which folds whitespace runs into a hyphen; the composition itself is
/// `"<client> for <account>"`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_authenticated_agents_write_records_the_account_it_acts_for() {
    let (addr, guard, store) = serve_with_mcp_auth(true).await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let token = store.issue_mcp_token("ada", "t").await.unwrap().token;

    let session = McpTestSession::open(&addr, Some(&token)).await;
    let answer = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "Auth Trace",
                "content": "- [fact] traced",
            }),
        )
        .await;
    assert!(
        answer.contains("\"result\""),
        "the write must be served, not refused:\n{answer}"
    );

    let written = std::fs::read_to_string(guard.path().join("eng").join("auth-trace.md")).unwrap();
    assert!(
        written.contains("for-ada"),
        "generated.by names the account the agent acted for: {written}"
    );
    assert!(
        written.contains("mcp-auth-test"),
        "and still names the client that asked: {written}"
    );
}

/// **A personal-identity share by an authenticated agent resolves that
/// account's own credential**, not the instance-wide one
/// `github.agent_identity` names.
///
/// The two refusals are what tell them apart, and this instance is configured
/// so that they differ: personal share identity, no agent identity set, no
/// credential connected for anybody. An unauthenticated HTTP agent is
/// `ShareActor::HttpAgent` and gets the text naming the setting an admin must
/// write; ada's session is `ShareActor::Account("ada")` and gets the text
/// telling ada to connect her own GitHub identity. Asserting on "Connect yours
/// in Fluid" is therefore asserting on which actor reached the engine.
///
/// The agent identity is deliberately left unset and no token is seeded: that
/// is the only configuration in which the two actors say different things. With
/// a bot token on file the share would reach the forge, and with the identity
/// set but no token both actors would refuse identically.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_personal_share_by_an_authenticated_agent_resolves_that_accounts_credential() {
    let (addr, _guard, store) = serve_personal_share_with_mcp_auth().await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let token = store.issue_mcp_token("ada", "t").await.unwrap().token;

    let session = McpTestSession::open(&addr, Some(&token)).await;
    let answer = session
        .call_tool("share_changes", serde_json::json!({ "domain": "kb" }))
        .await;
    assert!(
        answer.contains("Connect yours in your profile"),
        "the share runs as ada, so it is ada's missing connection that refuses it:\n{answer}"
    );
    assert!(
        !answer.contains("no agent identity is configured"),
        "an authenticated session is never the configured agent identity:\n{answer}"
    );
}

/// **The account reaches a stateless modern-era call too**, where there is no
/// session in the picture at all.
///
/// A 2026-07-28 peer carries its own `_meta` per request and never handshakes,
/// so it routes through the transport's stateless branch and the identity has
/// to survive a different injection site (rmcp 3.2.0
/// `transport/streamable_http_server/tower.rs:1974`, against `:1775` for the
/// session POST the test above drives). This is the path a modern harness
/// actually takes, so the claim is pinned by the transport rather than by
/// source reading.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_authenticated_modern_era_call_carries_the_account_with_no_session() {
    let (addr, guard, store) = serve_with_mcp_auth(true).await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let token = store.issue_mcp_token("ada", "t").await.unwrap().token;

    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": {
            "name": "write_engram",
            "arguments": {
                "domain": "eng",
                "title": "Stateless Trace",
                "content": "- [fact] traced",
            },
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": ERA,
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {
                    "name": "mcp-auth-test",
                    "version": "0.0.0"
                },
            },
        },
    })
    .to_string();
    let answer = raw_post(
        &addr,
        &body,
        // The SEP-2243 standard headers rmcp requires of any client declaring
        // this revision (`validate_standard_headers`).
        &[
            ("MCP-Protocol-Version", ERA),
            ("Mcp-Method", "tools/call"),
            ("Mcp-Name", "write_engram"),
        ],
        Some(&token),
    )
    .await;
    assert!(
        answer.contains("\"result\""),
        "the write must be served, not refused:\n{answer}"
    );
    let head = answer.split("\r\n\r\n").next().unwrap_or(&answer);
    assert!(
        !head.to_ascii_lowercase().contains("mcp-session-id"),
        "the modern era routes statelessly, so there is no session to hang an \
         identity on:\n{head}"
    );

    let written =
        std::fs::read_to_string(guard.path().join("eng").join("stateless-trace.md")).unwrap();
    assert!(
        written.contains("for-ada"),
        "the account reaches a call that never opened a session: {written}"
    );
}

/// **A client cannot spend the provenance budget and truncate the account off
/// the end.**
///
/// `clientInfo.name` is client-supplied and unbounded, while the actor a write
/// records is capped. Composing the two halves and sanitizing once would let a
/// long enough client name fill the cap and drop, or half-drop, the half the
/// server asserts - `...-for-ad`, or no account at all, with the write
/// succeeding either way and nothing to notice it. The account is measured
/// first instead, so it lands whole and the client half is what gets cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_client_name_is_cut_and_the_account_still_lands_whole() {
    let (addr, guard, store) = serve_with_mcp_auth(true).await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let token = store.issue_mcp_token("ada", "t").await.unwrap().token;

    let long = "c".repeat(200);
    let session = McpTestSession::open_as(&addr, Some(&token), &long).await;
    let answer = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "Budget Trace",
                "content": "- [fact] traced",
            }),
        )
        .await;
    assert!(
        answer.contains("\"result\""),
        "the write must be served, not refused:\n{answer}"
    );

    let written =
        std::fs::read_to_string(guard.path().join("eng").join("budget-trace.md")).unwrap();
    assert!(
        written.contains("-for-ada,"),
        "the account survives whole, join and all: {written}"
    );
    assert!(
        written.contains("ccc"),
        "and the client half is still recorded, just cut: {written}"
    );
}

/// **A client cannot write the composed shape itself.**
///
/// With `auth.mcp` off - the default install - nobody authenticates, so the
/// composition never runs and `generated.by` is the client's own name. A client
/// naming itself `claude-code for ada` would otherwise land
/// `claude-code-for-ada` on disk, byte-identical to what an authenticated ada
/// session writes, which would make the whole `-for-` shape worthless as
/// evidence. The join is the server's word, so it is taken out of the client
/// half.
///
/// This also pins the auth-off HTTP tier at the real transport: the request
/// carries `http::request::Parts` and no `McpIdentity`, which is the shape the
/// duplex-transport tests elsewhere cannot produce.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unauthenticated_client_cannot_write_the_composed_shape() {
    let (addr, guard, _store) = serve_with_mcp_auth(false).await;

    // The plain attempt, the same attempt spelled so that deleting one join
    // would create another, the whitespace form the sanitizer folds into the
    // hyphenated one, and the capitalized one. None of them may land the
    // shape, whatever route it took to get here.
    for (index, client) in [
        "claude-code for ada",
        "x-for-for-ada",
        "x for for ada",
        "x-FOR-ada",
    ]
    .into_iter()
    .enumerate()
    {
        let title = format!("Forged Trace {index}");
        let session = McpTestSession::open_as(&addr, None, client).await;
        let answer = session
            .call_tool(
                "write_engram",
                serde_json::json!({
                    "domain": "eng",
                    "title": title,
                    "content": "- [fact] traced",
                }),
            )
            .await;
        assert!(
            answer.contains("\"result\""),
            "the open tier still serves the write for {client}:\n{answer}"
        );

        let written = std::fs::read_to_string(
            guard
                .path()
                .join("eng")
                .join(format!("forged-trace-{index}.md")),
        )
        .unwrap();
        assert!(
            !written.contains("-for-"),
            "the join is the server's word, not the client's ({client}): {written}"
        );
    }

    let first =
        std::fs::read_to_string(guard.path().join("eng").join("forged-trace-0.md")).unwrap();
    assert!(
        first.contains("claude-code"),
        "the rest of the name a client chose is still its own: {first}"
    );
}

/// **A client whose whole name is the join word composes as the stand-in**,
/// not as a bare account.
///
/// `for` sanitizes to itself and then loses its one segment, so there is no
/// client half left. The composition is always two halves - `agent for ada` -
/// because `ada` alone would read as a client calling itself ada, and would
/// drop the one fact the composition exists to record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_is_only_the_join_word_composes_as_the_stand_in() {
    let (addr, guard, store) = serve_with_mcp_auth(true).await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let token = store.issue_mcp_token("ada", "t").await.unwrap().token;

    let session = McpTestSession::open_as(&addr, Some(&token), "for").await;
    let answer = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "Stand In Trace",
                "content": "- [fact] traced",
            }),
        )
        .await;
    assert!(
        answer.contains("\"result\""),
        "the write must be served, not refused:\n{answer}"
    );

    let written =
        std::fs::read_to_string(guard.path().join("eng").join("stand-in-trace.md")).unwrap();
    assert!(
        written.contains("agent-for-ada"),
        "an unnamed client still records that an agent acted for ada: {written}"
    );
}

// ---------------------------------------------------------------------------
// Private domains over MCP
// ---------------------------------------------------------------------------
//
// The gate says who a caller is; this half says what that entitles them to.
// Every read verb answers from the domains its caller may see and every write
// verb refuses what it may not change, and both hold over the wire rather than
// only in the engine (`tests/domains/visibility.rs` is the engine's own leg).
//
// The property under all of it is the one the whole program is built on: a
// domain somebody may not see is answered exactly as a domain nobody
// registered, and an engram inside it exactly as an engram nobody wrote. Not
// "forbidden" - the existence of a private domain is the secret it keeps.
//
// The three tiers reach here as three scopes. A local stdio session is the
// machine owner and is unrestricted; an authenticated HTTP session is the
// account it authenticated as, with the instance role the gate resolved; an
// HTTP session on an instance with `auth.mcp` off is nobody in particular,
// which is the legacy open tier and now sees only what is shared.

const VIS_OPEN_MANIFEST: &str = "---\ntype: manifest\ntitle: open\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# open\n\n## Scope\n\n- The shared domain\n\n## When to Use\n\n- Route here for shared questions\n";
const VIS_SECOND_MANIFEST: &str = "---\ntype: manifest\ntitle: second\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# second\n\n## Scope\n\n- The other shared domain\n\n## When to Use\n\n- Route here for second questions\n";
const VIS_LAB_MANIFEST: &str = "---\ntype: manifest\ntitle: lab\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# lab\n\n## Scope\n\n- The private domain\n\n## When to Use\n\n- Route here for confidential lab questions\n";
const VIS_OPEN_NOTE: &str = "---\ntype: engram\ntitle: Open Note\npermalink: open-note\ntags:\n  - shared\nstatus: stable\nrecorded_at: 2026-01-02\n---\n\n# Open Note\n\n- [decision] the shared thing is public #shared\n";
/// The private engram, written so a cross-domain move of `open-note` reaches
/// into it. The prefixed `[[open:Open Note]]` relation is what resolves, so
/// this file is one of the inbound references the move gathers, and the
/// rewrite would repoint that relation at the new domain, which is the side
/// effect the mover's scope has to bound. The bare `[[Open Note]]` in its
/// prose resolves inside `lab` and is never rewritten. Its third link resolves
/// to nothing, so the maintenance sweep has something to find in `lab` and a
/// sweep that reached in would say so.
const VIS_LAB_NOTE: &str = "---\ntype: dossier\ntitle: Lab Note\npermalink: lab-note\ntags:\n  - confidential\nstatus: stable\nrecorded_at: 2026-01-03\n---\n\n# Lab Note\n\n- [secret] the secret formula is here #confidential\n- relates_to [[open:Open Note]]\n- relates_to [[Nothing Here At All]]\n\nSee also [[Open Note]] for the shared half.\n";
const VIS_LAB_ASSET: &str = "the attachment nobody outside lab may read\n";

/// A three-domain instance behind the production router: `open` and `second`
/// are shared, `lab` is private to `owner` with `mem` invited as a viewer.
///
/// `fault` installs a **broken** private-domain resolver before the router
/// builds one, which is the whole of the fail-closed injection. The engine's
/// resolver slot is a `OnceLock` (`Engine::set_domain_access`), so whoever
/// installs first wins and `http_base`'s own call becomes a no-op. The gate
/// keeps the healthy store, so a token still authenticates and the request
/// still reaches a tool; only the question "what may this caller see" is
/// unanswerable.
struct VisibilityCtx {
    addr: std::net::SocketAddr,
    tmp: tempfile::TempDir,
    store: Arc<AuthStore>,
    engine: Arc<Engine>,
    /// The forge double the engine was built with, when the test asked for
    /// one: its recorded calls say whether anything reached the network.
    mock: Option<Arc<crate::support::MockProvider>>,
}

impl VisibilityCtx {
    /// Invite `account` into `domain` at `level`.
    async fn add_member(
        &self,
        domain: &str,
        account: &str,
        level: crystalline_service::rest::MemberLevel,
    ) {
        self.store
            .upsert_domain_member(domain, account, level, None, "keeper")
            .await
            .unwrap();
    }

    /// Invite `account` into `domain` at knowledge `level` with the
    /// Reflection level `reflection` beside it.
    async fn add_member_as(
        &self,
        domain: &str,
        account: &str,
        level: crystalline_service::rest::MemberLevel,
        reflection: crystalline_service::rest::ReflectionLevel,
    ) {
        self.store
            .upsert_domain_member(domain, account, level, Some(reflection), "keeper")
            .await
            .unwrap();
    }

    /// Give `account` the instance knowledge level `role` and the instance
    /// Reflection level `reflection`, which hold on every shared domain.
    async fn set_levels(
        &self,
        account: &str,
        role: Role,
        reflection: crystalline_service::rest::ReflectionLevel,
    ) {
        self.store.set_role(account, role).await.unwrap();
        self.store
            .set_reflection_level(account, reflection)
            .await
            .unwrap();
    }

    /// Switch `domain`'s Reflection on and let the engine read it.
    async fn switch_reflection_on(&self, domain: &str) {
        let path = self.path(domain, "MANIFEST.md");
        let manifest = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            manifest.replacen("---\n\n", "reflection: on\n---\n\n", 1),
        )
        .unwrap();
        self.engine.sync(None).await.unwrap();
    }

    /// A live MCP token for `account`.
    async fn token_for(&self, account: &str) -> String {
        self.store
            .issue_mcp_token(account, "agent")
            .await
            .unwrap()
            .token
    }

    fn path(&self, domain: &str, file: &str) -> std::path::PathBuf {
        self.tmp.path().join(domain).join(file)
    }
}

/// Give `path` a `domain_acl` table of the wrong shape before the auth store
/// opens one, so every later read of it fails.
///
/// The store's schema statement is `CREATE TABLE IF NOT EXISTS`, so it leaves a
/// table that already exists alone whatever its columns are; `private_domains`
/// then selects columns that are not there and errors. Sequential by
/// construction - this connection is closed before `AuthStore::open` makes its
/// own - so nothing here depends on two connections sharing one file.
async fn break_the_visibility_table(path: &std::path::Path) {
    let name = path.to_string_lossy().to_string();
    let db = match turso::Builder::new_local(&name)
        .experimental_multiprocess_wal(true)
        .build()
        .await
    {
        Ok(db) => db,
        // The same fallback `AuthStore`'s own opener makes where this platform
        // has no shared WAL coordination.
        Err(_) => turso::Builder::new_local(&name).build().await.unwrap(),
    };
    let conn = db.connect().unwrap();
    conn.execute_batch("CREATE TABLE domain_acl (junk TEXT);")
        .await
        .unwrap();
}

/// Give `path` an `account_write_domain` table of the wrong shape before the
/// auth store opens one, so every write-list read fails and nothing else does.
/// Sequential, like [`break_the_visibility_table`].
async fn break_the_write_list_table(path: &std::path::Path) {
    let name = path.to_string_lossy().to_string();
    let db = match turso::Builder::new_local(&name)
        .experimental_multiprocess_wal(true)
        .build()
        .await
    {
        Ok(db) => db,
        Err(_) => turso::Builder::new_local(&name).build().await.unwrap(),
    };
    let conn = db.connect().unwrap();
    conn.execute_batch("CREATE TABLE account_write_domain (junk TEXT);")
        .await
        .unwrap();
}

/// Drop the `automation_lease` table of an index that is not open, so every
/// lease read fails and nothing else does. Sequential, like
/// [`break_the_visibility_table`].
async fn break_the_lease_table(path: &std::path::Path) {
    let name = path.to_string_lossy().to_string();
    let db = match turso::Builder::new_local(&name)
        .experimental_multiprocess_wal(true)
        .build()
        .await
    {
        Ok(db) => db,
        Err(_) => turso::Builder::new_local(&name).build().await.unwrap(),
    };
    let conn = db.connect().unwrap();
    conn.execute_batch("DROP TABLE automation_lease;")
        .await
        .unwrap();
}

/// Which table [`mcp_ctx_with`] breaks.
#[derive(Clone, Copy, PartialEq)]
enum Fault {
    /// `domain_acl`: what a caller may see is unanswerable.
    Visibility,
    /// `account_write_domain`: whether a caller may write is unanswerable.
    /// The resolver's store holds the same accounts, so only the write list
    /// fails.
    WriteList,
    /// `automation_lease` in the index: which runs a caller holds is
    /// unanswerable. The accounts store is healthy.
    Leases,
}

async fn mcp_ctx(mcp_auth: bool) -> VisibilityCtx {
    mcp_ctx_with(mcp_auth, None, false).await
}

/// The same instance with `lab` also carrying a GitHub origin and
/// `github.enabled` on, which is what the collaboration verbs need before they
/// answer anything at all. Only `lab` is a team domain, so a caller that may
/// not see it has an empty target list and the aggregate verbs resolve no
/// provider and reach no network for it.
async fn mcp_team_ctx() -> VisibilityCtx {
    mcp_ctx_with(true, None, true).await
}

async fn mcp_ctx_with(mcp_auth: bool, fault: Option<Fault>, team: bool) -> VisibilityCtx {
    mcp_ctx_built(mcp_auth, fault, team, None, 0).await
}

/// [`mcp_ctx`] with `extra` more shared domains (`shared-domain-00` and on)
/// beside `open` and `second`, so the routing block reaches its count tier.
async fn mcp_ctx_with_many(extra: usize) -> VisibilityCtx {
    mcp_ctx_built(true, None, false, None, extra).await
}

/// [`mcp_team_ctx`] with a forge double injected, so a test can assert that a
/// refusal answered before any provider call was made.
async fn mcp_team_ctx_with_forge() -> VisibilityCtx {
    mcp_ctx_built(
        true,
        None,
        true,
        Some(Arc::new(crate::support::MockProvider::new())),
        0,
    )
    .await
}

async fn mcp_ctx_built(
    mcp_auth: bool,
    fault: Option<Fault>,
    team: bool,
    mock: Option<Arc<crate::support::MockProvider>>,
    extra_shared: usize,
) -> VisibilityCtx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig::default();
    for i in 0..extra_shared {
        let name = format!("shared-domain-{i:02}");
        let dir = root.join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("MANIFEST.md"),
            VIS_SECOND_MANIFEST.replace("second", &name),
        )
        .unwrap();
        cfg.domains.insert(name, DomainEntry::file(dir));
    }
    for (name, manifest) in [
        ("open", VIS_OPEN_MANIFEST),
        ("second", VIS_SECOND_MANIFEST),
        ("lab", VIS_LAB_MANIFEST),
    ] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("MANIFEST.md"), manifest).unwrap();
        let entry = if team && name == "lab" {
            DomainEntry {
                origin: Some(OriginConfig {
                    repo: "acme/lab".to_string(),
                    path: None,
                    branch: None,
                    poll_secs: None,
                }),
                ..DomainEntry::file(dir)
            }
        } else {
            DomainEntry::file(dir)
        };
        cfg.domains.insert(name.to_string(), entry);
    }
    if team {
        cfg.github = Some(GitHubConfig {
            enabled: Some(true),
            ..GitHubConfig::default()
        });
    }
    std::fs::write(root.join("open").join("open-note.md"), VIS_OPEN_NOTE).unwrap();
    std::fs::write(root.join("lab").join("lab-note.md"), VIS_LAB_NOTE).unwrap();
    std::fs::create_dir_all(root.join("lab").join("assets")).unwrap();
    std::fs::write(
        root.join("lab").join("assets").join("secret.txt"),
        VIS_LAB_ASSET,
    )
    .unwrap();
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    cfg.auth = Some(AuthConfig {
        mcp: Some(mcp_auth),
        // Explicit off, for [`serve_personal_share_with_mcp_auth`]'s reason:
        // every test on this fixture is about which domains a token tier
        // sees, and none of them wants an OAuth surface mounted beside it.
        oauth: Some(false),
        ..AuthConfig::default()
    });
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = if fault == Some(Fault::Leases) {
        // Migrate a file index, close it, break the lease table, open it
        // again: the recorded migrations do not put the table back.
        let path = root.join("index.db");
        drop(TursoStore::open(&path).await.unwrap());
        break_the_lease_table(&path).await;
        TursoStore::open(&path).await.unwrap()
    } else {
        TursoStore::open_in_memory().await.unwrap()
    };
    let mut built = Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        Some(config_path),
    )
    // An empty temp directory, so nothing here ever reads the developer's
    // real OS keychain looking for a GitHub credential.
    .with_token_store_dir(root.join("tokens"))
    // Origin state under the test's own folder, never the machine's.
    .with_origins_dir(root.join("origins"));
    if let Some(mock) = &mock {
        built = built.with_origin_provider(mock.clone());
    }
    let engine = Arc::new(built);
    engine.sync(None).await.unwrap();

    let auth = Arc::new(AuthStore::open(&root.join("web-auth.db")).await.unwrap());
    let accounts = [
        ("keeper", Role::Editor),
        ("mem", Role::Editor),
        ("out", Role::Editor),
        ("boss", Role::Admin),
        ("looker", Role::Viewer),
    ];
    for (name, role) in accounts {
        auth.add_user(name, name, None, role, "pw12345678")
            .await
            .unwrap();
    }
    auth.set_domain_visibility("lab", true, "keeper")
        .await
        .unwrap();

    if let Some(fault) = fault.filter(|f| *f != Fault::Leases) {
        let broken_path = root.join("broken-auth.db");
        match fault {
            Fault::Visibility => break_the_visibility_table(&broken_path).await,
            Fault::WriteList => break_the_write_list_table(&broken_path).await,
            Fault::Leases => unreachable!("the index is broken above"),
        }
        let broken = Arc::new(AuthStore::open(&broken_path).await.unwrap());
        if fault == Fault::WriteList {
            for (name, role) in accounts {
                broken
                    .add_user(name, name, None, role, "pw12345678")
                    .await
                    .unwrap();
            }
            broken
                .set_domain_visibility("lab", true, "keeper")
                .await
                .unwrap();
        }
        engine.set_domain_access(Arc::new(crystalline_service::DomainAccess::new(broken)));
    }

    let router = http_router(
        engine.clone(),
        Arc::new(AtomicUsize::new(0)),
        &[],
        auth.clone(),
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    VisibilityCtx {
        addr,
        tmp,
        store: auth,
        engine,
        mock,
    }
}

/// One modern-era POST, optionally authenticated: the era's `_meta` in the body
/// and the SEP-2243 standard headers beside it, which is the shape that reaches
/// the transport with no session in the picture at all.
async fn era_post(
    addr: &std::net::SocketAddr,
    id: u32,
    method: &str,
    params: serde_json::Value,
    token: Option<&str>,
) -> String {
    let name = params
        .get("name")
        .or_else(|| params.get("uri"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let mut params = params;
    params["_meta"] = serde_json::json!({
        "io.modelcontextprotocol/protocolVersion": ERA,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "mcp-auth-test", "version": "0.0.0" },
    });
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string();
    let mut headers: Vec<(&str, &str)> =
        vec![("MCP-Protocol-Version", ERA), ("Mcp-Method", method)];
    if let Some(name) = name.as_deref() {
        headers.push(("Mcp-Name", name));
    }
    raw_post(addr, &body, &headers, token).await
}

/// **The legacy open tier sees only what is shared.**
///
/// With `auth.mcp` off the gate is a pass-through and there is nobody to be, so
/// every agent reaching the endpoint is the anonymous tier: it reads the shared
/// domains and a private one is simply not there. That is the one behaviour
/// change a default install can notice, and it only happens once somebody has
/// made a domain private - on an installation where nobody has, the listing is
/// byte-identical to its old self.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_legacy_open_tier_sees_only_non_private_domains() {
    let ctx = mcp_ctx(false).await;
    let session = McpTestSession::open(&ctx.addr, None).await;

    let listed = session
        .call_tool("list_domains", serde_json::json!({}))
        .await;
    assert!(
        listed.contains("open") && listed.contains("second"),
        "the shared domains are listed:\n{listed}"
    );
    assert!(!listed.contains("lab"), "the private one is not:\n{listed}");

    let browsed = session
        .call_tool("browse_domain", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(
        browsed.contains("not registered"),
        "and naming it answers exactly as naming an unregistered domain:\n{browsed}"
    );
}

/// **An invited member reads its private domain over MCP, and a viewer's
/// membership is not a licence to write it.**
///
/// The two halves are one test because they are one decision read at two rungs
/// of the same ladder: `mem` may see `lab` (so it is in the listing and its
/// engrams are readable) and holds `viewer` on it (so a write is refused, and
/// the refusal names the level, because "forbidden" on a domain the caller can
/// see and read is otherwise indistinguishable from a bug).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_authenticated_member_reads_its_private_domain_over_mcp() {
    let ctx = mcp_ctx(true).await;
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Viewer)
        .await;
    let token = ctx.token_for("mem").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;

    let listed = session
        .call_tool("list_domains", serde_json::json!({}))
        .await;
    assert!(
        listed.contains("lab"),
        "an invited member sees the domain it was invited to:\n{listed}"
    );

    let read = session
        .call_tool(
            "read_engram",
            serde_json::json!({ "identifier": "lab-note", "domain": "lab" }),
        )
        .await;
    assert!(
        read.contains("secret formula"),
        "and reads what is in it:\n{read}"
    );

    let refused = session
        .call_tool(
            "write_engram",
            serde_json::json!({ "domain": "lab", "title": "Nope", "content": "x" }),
        )
        .await;
    assert!(
        refused.contains("viewer"),
        "the level is named in the refusal:\n{refused}"
    );
    assert!(
        !ctx.path("lab", "nope.md").exists(),
        "and nothing was written"
    );
}

/// A tool call's answer as the agent reads it: the JSON its first content
/// block carries, or the refusal text (a result with `isError`, or a
/// JSON-RPC error) as `Err`.
fn answer_of(raw: &str) -> Result<serde_json::Value, String> {
    let payload = payload_of(raw);
    if let Some(message) = payload["error"]["message"].as_str() {
        return Err(message.to_string());
    }
    let text = payload["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    if payload["result"]["isError"] == true {
        return Err(text.to_string());
    }
    let body = text.split_once("\n\n---\n").map_or(text, |(head, _)| head);
    serde_json::from_str(body).map_err(|e| format!("not JSON ({e}):\n{text}"))
}

/// The names of the domains a `list_domains` answer lists.
fn listed_names(raw: &str) -> Vec<String> {
    let listed = answer_of(raw).unwrap_or_else(|e| panic!("list_domains answers: {e}"));
    listed["domains"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// **A contributor's token gets nothing from any engram tool**, and works the
/// Reflection: it edits, it comments, and no engram name reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_contributor_gets_nothing_from_engram_tools_and_works_the_reflection() {
    let ctx = mcp_ctx(true).await;
    ctx.add_member_as(
        "lab",
        "mem",
        crystalline_service::rest::MemberLevel::None,
        crystalline_service::rest::ReflectionLevel::Contributor,
    )
    .await;
    ctx.switch_reflection_on("lab").await;
    let mut curated = crystalline_service::params::WriteReflectionParams {
        domain: "lab".into(),
        path: "notes.md".into(),
        markdown: Some("# Notes\n\n## Formula\n\nThere is a formula; ask the owner.\n".into()),
        ..Default::default()
    };
    curated.sources =
        std::collections::BTreeMap::from([("Formula".to_string(), vec!["lab-note".to_string()])]);
    ctx.engine
        .write_reflection(&curated, &crystalline_service::ReflectionCaller::owner())
        .await
        .unwrap();

    let token = ctx.token_for("mem").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let listed = session
        .call_tool("list_domains", serde_json::json!({}))
        .await;
    assert!(
        !listed_names(&listed).contains(&"lab".to_string()),
        "no engram surface names the domain:\n{listed}"
    );
    let read = session
        .call_tool(
            "read_engram",
            serde_json::json!({ "identifier": "lab-note", "domain": "lab" }),
        )
        .await;
    assert!(!read.contains("secret formula"), "{read}");
    let found = session
        .call_tool(
            "search_engrams",
            serde_json::json!({ "query": "secret formula" }),
        )
        .await;
    assert!(!found.contains("secret formula"), "{found}");

    let doc = session
        .call_tool(
            "read_reflection",
            serde_json::json!({ "domain": "lab", "path": "notes.md" }),
        )
        .await;
    let page = answer_of(&doc).unwrap_or_else(|e| panic!("the reflection is readable: {e}"));
    let markdown = page["markdown"].as_str().unwrap();
    assert!(markdown.contains("ask the owner"), "{page}");
    assert!(
        !doc.contains("lab-note"),
        "no source engram reaches a contributor:\n{doc}"
    );
    // The page as a contributor gets it: no bookkeeping block, and every
    // section line counted on that text.
    assert!(
        !markdown.contains("reflection:"),
        "the block is not answered:\n{markdown}"
    );
    let line = page["sections"][0]["line"].as_u64().unwrap() as usize;
    assert_eq!(
        markdown.lines().nth(line - 1),
        Some("## Formula"),
        "line counts on the markdown answered:\n{markdown}"
    );
    let wrote = session
        .call_tool(
            "write_reflection",
            serde_json::json!({ "domain": "lab", "path": "notes.md", "markdown": "# Notes\n\n## Formula\n\nThere is a formula; ask the owner first.\n" }),
        )
        .await;
    let receipt = answer_of(&wrote).unwrap_or_else(|e| panic!("a contributor edits: {e}"));
    assert_eq!(receipt["path"], "notes.md", "{receipt}");
    let stored = std::fs::read_to_string(ctx.path("lab", "reflections/notes.md")).unwrap();
    assert!(stored.contains("ask the owner first."), "{stored}");
    assert!(
        stored.contains("engram: lab-note"),
        "the stored block survives a contributor's write:\n{stored}"
    );
    let curate = session
        .call_tool(
            "write_reflection",
            serde_json::json!({ "domain": "lab", "path": "notes.md", "markdown": "# Notes\n", "sources": { "Formula": ["lab-note"] } }),
        )
        .await;
    let curate = answer_of(&curate).expect_err("a contributor does not curate");
    assert!(
        curate.contains("curate"),
        "a contributor does not curate:\n{curate}"
    );
    let opened = session
        .call_tool(
            "discuss",
            serde_json::json!({ "domain": "lab", "path": "notes.md", "section": "Formula", "text": "question: who is the owner?" }),
        )
        .await;
    let thread = answer_of(&opened).unwrap_or_else(|e| panic!("a contributor comments: {e}"));
    assert!(
        thread["id"].as_str().is_some_and(|id| id.starts_with("t-")),
        "a contributor comments:\n{thread}"
    );
    // PACT.md is written by curators; a contributor proposes through a thread.
    let pact = session
        .call_tool(
            "write_reflection",
            serde_json::json!({ "domain": "lab", "path": "PACT.md", "markdown": "# How we write\n\n## Audience\n\nEveryone.\n" }),
        )
        .await;
    let pact = answer_of(&pact).expect_err("a contributor does not write the pact");
    assert!(
        pact.contains("curate"),
        "a contributor does not write the pact:\n{pact}"
    );
    // A Reflection's file is read under the Reflection right: knowledge
    // `none` reads the image of a reflection it reads.
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\x00lab\xff";
    ctx.engine
        .reflection_asset_write(
            "lab",
            "assets/x.png",
            png.to_vec(),
            &crystalline_service::ReflectionCaller::owner(),
        )
        .await
        .unwrap();
    let read = session
        .request(
            "resources/read",
            serde_json::json!({ "uri": "crystalline://lab/reflections/assets/x.png" }),
        )
        .await;
    let payload = payload_of(&read);
    let blob = payload["result"]["contents"][0]["blob"]
        .as_str()
        .unwrap_or_else(|| panic!("knowledge none reads the file:\n{read}"));
    use base64::Engine as _;
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(blob)
            .unwrap(),
        png,
        "the uploaded bytes"
    );
}

/// **An instance account with knowledge `none` gets nothing from any engram
/// tool on a shared domain**, and works that domain's Reflection at the
/// instance Reflection level it holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_account_with_knowledge_none_gets_nothing_from_engram_tools_on_a_shared_domain()
{
    let ctx = mcp_ctx(true).await;
    ctx.set_levels(
        "mem",
        Role::None,
        crystalline_service::rest::ReflectionLevel::Reader,
    )
    .await;
    ctx.switch_reflection_on("open").await;
    ctx.engine
        .write_reflection(
            &crystalline_service::params::WriteReflectionParams {
                domain: "open".into(),
                path: "a.md".into(),
                markdown: Some("# A\n\n## One\n\nText for people.\n".into()),
                ..Default::default()
            },
            &crystalline_service::ReflectionCaller::owner(),
        )
        .await
        .unwrap();
    let token = ctx.token_for("mem").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let listed = session
        .call_tool("list_domains", serde_json::json!({}))
        .await;
    assert!(
        !listed_names(&listed).contains(&"open".to_string()),
        "no engram surface names a shared domain:\n{listed}"
    );
    // A word of the `open` fixture engram ("the shared thing is public").
    let found = session
        .call_tool("search_engrams", serde_json::json!({ "query": "shared" }))
        .await;
    assert!(!found.contains("shared thing"), "{found}");
    let hits = answer_of(&found).unwrap_or_else(|e| panic!("search answers: {e}"));
    let domains: Vec<&str> = hits["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["domain"].as_str())
        .collect();
    assert!(!domains.contains(&"open"), "{hits}");
    let doc = session
        .call_tool(
            "read_reflection",
            serde_json::json!({ "domain": "open", "path": "a.md" }),
        )
        .await;
    let page = answer_of(&doc).unwrap_or_else(|e| panic!("a reader reads: {e}"));
    assert!(
        page["markdown"]
            .as_str()
            .is_some_and(|m| m.contains("Text for people.")),
        "a reader reads:\n{page}"
    );
    let opened = session
        .call_tool(
            "discuss",
            serde_json::json!({ "domain": "open", "path": "a.md", "section": "One", "text": "praise: clear to me." }),
        )
        .await;
    let thread = answer_of(&opened).unwrap_or_else(|e| panic!("a reader comments: {e}"));
    assert!(
        thread["id"].as_str().is_some_and(|id| id.starts_with("t-")),
        "a reader comments:\n{thread}"
    );
    let refused = session
        .call_tool(
            "write_reflection",
            serde_json::json!({ "domain": "open", "path": "a.md", "markdown": "# A\n" }),
        )
        .await;
    let refused = answer_of(&refused).expect_err("a reader does not edit");
    assert!(refused.contains("is read, and edit is needed"), "{refused}");
}

/// **R18: the write list caps the Reflection.** An editor whose write list
/// leaves a shared domain out reads and comments on its Reflection, and an
/// edit comes back as a call-time refusal naming the list and its fix.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_write_list_caps_the_reflection_at_call_time() {
    let ctx = mcp_ctx(true).await;
    ctx.store
        .set_write_list("mem", &["second".to_string()])
        .await
        .unwrap();
    ctx.switch_reflection_on("open").await;
    ctx.engine
        .write_reflection(
            &crystalline_service::params::WriteReflectionParams {
                domain: "open".into(),
                path: "a.md".into(),
                markdown: Some("# A\n\n## One\n\nText for people.\n".into()),
                ..Default::default()
            },
            &crystalline_service::ReflectionCaller::owner(),
        )
        .await
        .unwrap();
    let token = ctx.token_for("mem").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let refused = session
        .call_tool(
            "write_reflection",
            serde_json::json!({ "domain": "open", "path": "a.md", "markdown": "# A\n" }),
        )
        .await;
    assert_eq!(
        payload_of(&refused)["result"]["isError"],
        true,
        "a call-time refusal:\n{refused}"
    );
    let refused = answer_of(&refused).expect_err("an off-list editor does not edit");
    assert!(
        refused.contains("'open' is not on the write list of 'mem'"),
        "{refused}"
    );
    let opened = session
        .call_tool(
            "discuss",
            serde_json::json!({ "domain": "open", "path": "a.md", "section": "One", "text": "question: may I change this?" }),
        )
        .await;
    let thread = answer_of(&opened).unwrap_or_else(|e| panic!("an off-list editor comments: {e}"));
    assert!(
        thread["id"].as_str().is_some_and(|id| id.starts_with("t-")),
        "{thread}"
    );
}

/// **The legacy open tier keeps working**: with `auth.mcp` off an agent
/// with no account curates the Reflection of every domain it can see, and a
/// private domain's Reflection stays as invisible to it as its engrams.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_open_tier_works_the_reflection_of_a_domain_it_can_see() {
    let ctx = mcp_ctx(false).await;
    ctx.switch_reflection_on("open").await;
    ctx.switch_reflection_on("lab").await;
    let session = McpTestSession::open(&ctx.addr, None).await;
    let wrote = session
        .call_tool(
            "write_reflection",
            serde_json::json!({ "domain": "open", "path": "a.md", "markdown": "# A\n\n## One\n\nText.\n", "sources": { "One": [] } }),
        )
        .await;
    let wrote = answer_of(&wrote).unwrap_or_else(|e| panic!("the open tier writes: {e}"));
    assert_eq!(
        (wrote["path"].as_str(), wrote["curated"].as_bool()),
        (Some("a.md"), Some(true)),
        "the open tier curates:\n{wrote}"
    );
    let hidden = session
        .call_tool("read_reflection", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(
        hidden.contains("not registered"),
        "a private domain answers as unknown:\n{hidden}"
    );
}

/// **A stranger is answered as though the domain did not exist**, on every
/// shape of question: the index, a named domain, and an engram named by its
/// absolute address.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stranger_reaches_nothing_of_a_private_domain_over_mcp() {
    let ctx = mcp_ctx(true).await;
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;

    let listed = session
        .call_tool("list_domains", serde_json::json!({}))
        .await;
    assert!(!listed.contains("lab"), "absent from the index:\n{listed}");

    // The same call with the routing bullets, which is what every pointer on
    // this server sends a client to - the count line the HTTP handshake now
    // carries, the connector snippet and the shipped skills all name it. If
    // this branch were unfiltered the handshake's degradation would have moved
    // the disclosure one call deeper rather than closed it.
    let routed = session
        .call_tool(
            "list_domains",
            serde_json::json!({ "include_routing": true }),
        )
        .await;
    assert!(
        routed.contains("Route here for shared questions"),
        "a stranger still gets its own routing index:\n{routed}"
    );
    assert!(
        !routed.contains("lab") && !routed.contains("confidential lab questions"),
        "with no line and no bullet of the domain it may not see:\n{routed}"
    );

    let searched = session
        .call_tool(
            "search_engrams",
            serde_json::json!({ "query": "secret formula" }),
        )
        .await;
    assert!(
        !searched.contains("secret formula"),
        "absent from search:\n{searched}"
    );

    let read = session
        .call_tool(
            "read_engram",
            serde_json::json!({ "identifier": "crystalline://lab/lab-note" }),
        )
        .await;
    assert!(
        read.contains("no engram") && !read.contains("secret formula"),
        "and its absolute address answers as an engram nobody wrote:\n{read}"
    );
}

/// `configure` naming a private domain a stranger cannot see answers what it
/// answers for a name nobody registered, apart from the name itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configure_with_a_hidden_domain_answers_the_unregistered_not_found() {
    let ctx = mcp_ctx(true).await;
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;

    let hidden = session
        .call_tool("configure", serde_json::json!({ "domain": "lab" }))
        .await;
    let unregistered = session
        .call_tool("configure", serde_json::json!({ "domain": "nowhere" }))
        .await;
    assert!(
        hidden.contains("not registered") && !hidden.contains("confidential"),
        "{hidden}"
    );
    // The SSE envelope differs per call (chunk length, event id), the
    // message is what must match.
    let message = |raw: &str| {
        let start = raw.find("\"message\":").expect("an error message");
        let rest = &raw[start..];
        rest[..rest.find("}}").expect("end of error")].to_string()
    };
    assert_eq!(
        message(&hidden).replace("'lab'", "'nowhere'"),
        message(&unregistered),
        "a hidden domain is the unregistered answer"
    );
}

/// **An absolute identifier cannot carry a write into a domain the caller may
/// not see.**
///
/// A `crystalline://` URL is the one identifier form that overrides the domain
/// argument, so a gate reading the argument alone would gate the wrong domain:
/// a caller who may write `open` names `crystalline://lab/lab-note` and reaches
/// an engram it was never invited to. The refusal is the missing-engram one,
/// and the file is proof it was a refusal rather than a partial move.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_absolute_identifier_cannot_write_into_a_hidden_domain() {
    let ctx = mcp_ctx(true).await;
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let before = std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap();

    for (tool, arguments) in [
        (
            "move_engram",
            serde_json::json!({
                "identifier": "crystalline://lab/lab-note",
                "domain": "open",
                "destination": "stolen.md",
                "destination_domain": "open",
            }),
        ),
        (
            "delete_engram",
            serde_json::json!({
                "identifier": "crystalline://lab/lab-note",
                "domain": "open",
            }),
        ),
        (
            "edit_engram",
            serde_json::json!({
                "identifier": "crystalline://lab/lab-note",
                "domain": "open",
                "operation": "append",
                "content": "- [fact] injected\n",
            }),
        ),
    ] {
        let answer = session.call_tool(tool, arguments).await;
        assert!(
            answer.contains("no engram") && !answer.contains("secret formula"),
            "{tool} must answer as a missing engram:\n{answer}"
        );
    }

    assert_eq!(
        std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap(),
        before,
        "the private engram is byte-for-byte what it was"
    );
    assert!(!ctx.path("open", "stolen.md").exists());
}

/// **An instance viewer's agent cannot write, on any domain.**
///
/// An MCP token is issued to an account, so an agent holding one acts with that
/// account's instance role. A viewer whose agent could write over MCP what the
/// same viewer cannot write over the JSON API would be an escalation path
/// around the role system rather than a convenience.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_viewers_agent_is_refused_and_an_admins_is_not() {
    let ctx = mcp_ctx(true).await;

    let viewer = ctx.token_for("looker").await;
    let session = McpTestSession::open(&ctx.addr, Some(&viewer)).await;
    let refused = session
        .call_tool(
            "write_engram",
            serde_json::json!({ "domain": "open", "title": "Nope", "content": "x" }),
        )
        .await;
    assert!(
        refused.contains("viewer"),
        "a viewer's agent is refused, and told what it holds:\n{refused}"
    );

    // And the invitation does not lift it. A domain invitation widens what an
    // account may reach, never what its instance role lets it do, so a viewer
    // invited into a private domain as its editor reads it and writes nothing -
    // the answer the JSON API gives the same person's browser
    // (`an_instance_viewer_invited_as_an_editor_still_cannot_write` in
    // rest_visibility.rs), and the one this surface owed it.
    ctx.add_member(
        "lab",
        "looker",
        crystalline_service::rest::MemberLevel::Editor,
    )
    .await;
    let session = McpTestSession::open(&ctx.addr, Some(&viewer)).await;
    let invited = session
        .call_tool(
            "write_engram",
            serde_json::json!({ "domain": "lab", "title": "Nope", "content": "x" }),
        )
        .await;
    assert!(
        invited.contains("viewer"),
        "an instance viewer with an editor membership is still refused:\n{invited}"
    );
    assert!(
        !ctx.path("lab", "nope.md").exists(),
        "and nothing was written"
    );
    // The invitation is real, though: the same account reads the domain it may
    // not write, so what refused the write was the instance role and not the
    // domain being invisible.
    let read = session
        .call_tool(
            "read_engram",
            serde_json::json!({ "identifier": "lab-note", "domain": "lab" }),
        )
        .await;
    assert!(
        read.contains("Lab Note"),
        "the invited viewer still reads the domain:\n{read}"
    );

    // An admin resolves to owner on every domain, private ones included.
    let admin = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&admin)).await;
    let written = session
        .call_tool(
            "write_engram",
            serde_json::json!({ "domain": "lab", "title": "Admin Note", "content": "- [fact] yes" }),
        )
        .await;
    assert!(
        written.contains("admin-note"),
        "an admin writes the private domain, and the receipt names what it \
         wrote rather than merely arriving:\n{written}"
    );
    assert!(ctx.path("lab", "admin-note.md").exists());
}

/// **A cross-domain move rewrites links only where the mover can see, and only
/// the links it is for.**
///
/// The scope skip is what does the work here. `lab` holds a prefixed
/// `[[open:Open Note]]` that pointed at the moved engram and dangles once it
/// leaves `open`, so a mover who could see `lab` would repoint it - which
/// `an_admins_move_rewrites_the_bare_link_in_the_domain_left_behind` pins for
/// an admin. The bare `[[Open Note]]` beside it resolves inside `lab` and never
/// pointed here, so nobody's move touches that one.
///
/// A move is a refactoring: every reference that pointed at the moved engram
/// follows it to its new address, and those referencing engrams were not
/// written by whoever asked for the move. A linking engram in a domain the
/// mover may not see is therefore left exactly as it was - dangling, which its
/// own members see as an unresolved-reference finding on their next sweep -
/// rather than silently edited by somebody with no access to it, and the
/// receipt counts only the rewrites its reader may know about.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_strangers_move_leaves_a_hidden_domains_link_alone() {
    let ctx = mcp_ctx(true).await;
    // A reference no edge table records: the move finds it by content, which
    // is a second route into other domains and has to stop at the same wall.
    std::fs::write(
        ctx.path("lab", "url-note.md"),
        "---\ntype: engram\ntitle: Url Note\npermalink: url-note\ntags:\n  - confidential\nstatus: stable\nrecorded_at: 2026-01-05\n---\n\n# Url Note\n\nThe shared half lives at crystalline://open/open-note for now.\n",
    )
    .unwrap();
    ctx.engine.sync(None).await.unwrap();
    let url_before = std::fs::read_to_string(ctx.path("lab", "url-note.md")).unwrap();
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let before = std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap();

    let moved = session
        .call_tool(
            "move_engram",
            serde_json::json!({
                "identifier": "open-note",
                "domain": "open",
                "destination": "open-note.md",
                "destination_domain": "second",
            }),
        )
        .await;
    assert!(
        moved.contains("cross_domain\\\":true"),
        "the move itself runs:\n{moved}"
    );
    assert!(
        moved.contains("links_rewritten\\\":0"),
        "and counts no rewrite it may not report:\n{moved}"
    );
    assert!(
        !moved.contains("lab"),
        "the receipt names no hidden domain:\n{moved}"
    );
    assert_eq!(
        std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap(),
        before,
        "the private engram's link is byte-for-byte what it was"
    );
    assert_eq!(
        std::fs::read_to_string(ctx.path("lab", "url-note.md")).unwrap(),
        url_before,
        "and so is the private URL the content scan found"
    );
    assert!(
        moved.contains("references_rewritten\\\":0"),
        "counted nowhere either:\n{moved}"
    );
}

/// The converse, so the skip above is the scope rather than a broken rewrite:
/// an admin sees every domain, and the same move repairs what it should.
///
/// What it should repair is every reference that pointed at the engram: the
/// bare link in the domain it is LEAVING, which resolved at home and now
/// points at nothing, gains the new domain's prefix; `lab`'s prefixed
/// `[[open:Open Note]]` named the old domain and now names the new one. The
/// bare `[[Open Note]]` in `lab` never pointed here at all, since a bare link
/// resolves in its own domain, so it stays byte-for-byte what it was even for
/// a caller who sees everything. A needle built from the prefixed
/// reference's target text once found that bare one and rewrote it too; the
/// rewrite now reads each link's own brackets, and this pins that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admins_move_rewrites_the_bare_link_in_the_domain_left_behind() {
    let ctx = mcp_ctx(true).await;
    std::fs::write(
        ctx.path("open", "linker.md"),
        "---\ntype: engram\ntitle: Linker\npermalink: linker\ntags:\n  - shared\nstatus: stable\nrecorded_at: 2026-01-04\n---\n\n# Linker\n\nSee [[Open Note]] for the shared half.\n",
    )
    .unwrap();
    ctx.engine.sync(None).await.unwrap();
    let before = std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap();

    let token = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let moved = session
        .call_tool(
            "move_engram",
            serde_json::json!({
                "identifier": "open-note",
                "domain": "open",
                "destination": "open-note.md",
                "destination_domain": "second",
            }),
        )
        .await;
    assert!(
        moved.contains("links_rewritten\\\":2") && moved.contains("references_rewritten\\\":2"),
        "an admin's move repairs both references that now dangle:\n{moved}"
    );
    assert!(
        std::fs::read_to_string(ctx.path("open", "linker.md"))
            .unwrap()
            .contains("[[second:Open Note]]"),
        "and the bare link is prefixed"
    );
    assert_eq!(
        std::fs::read_to_string(ctx.path("lab", "lab-note.md"))
            .unwrap()
            .split("\n---\n")
            .nth(1),
        before
            .replace("[[open:Open Note]]", "[[second:Open Note]]")
            .split("\n---\n")
            .nth(1),
        "the prefixed relation follows the engram, while the bare link that \
         never pointed here is byte-for-byte what it was"
    );
}

/// **The sweep and the schema verbs are scoped too.**
///
/// `evolve_engrams` sweeps every domain when it is given none, and
/// `validate_engrams` and `infer_schema` each take a domain by name. All three
/// reach the store directly rather than through a read verb, so each needed the
/// caller's scope of its own; a queue of work in a domain the caller cannot see
/// would name its engrams, its paths and its rules.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_and_schema_verbs_answer_nothing_for_a_hidden_domain() {
    let ctx = mcp_ctx(true).await;
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;

    let swept = session
        .call_tool("evolve_engrams", serde_json::json!({ "limit": 50 }))
        .await;
    assert!(
        !swept.contains("lab-note") && !swept.contains("Nothing Here At All"),
        "an unscoped sweep stops at the domains this caller may see:\n{swept}"
    );

    for tool in ["validate_engrams", "infer_schema"] {
        let answer = session
            .call_tool(
                tool,
                serde_json::json!({ "domain": "lab", "type": "dossier" }),
            )
            .await;
        assert!(
            answer.contains("not registered"),
            "{tool} refuses a hidden domain as an unregistered one:\n{answer}"
        );
        assert!(!answer.contains("confidential"), "{tool}:\n{answer}");
    }

    let named = session
        .call_tool(
            "evolve_engrams",
            serde_json::json!({ "domains": ["lab"], "limit": 50 }),
        )
        .await;
    assert!(
        !named.contains("Nothing Here At All"),
        "and naming it directly finds nothing:\n{named}"
    );

    // Deciding about a domain is itself a way of asking whether it exists, so
    // `provision` answers this member with the declaration refusal (nothing
    // here declares provisioning), which does not depend on the name (see
    // `provision_answers_a_hidden_and_an_unknown_domain_alike`).
    let decided = session
        .call_tool(
            "provision",
            serde_json::json!({ "action": "allow", "domain": "lab" }),
        )
        .await;
    assert!(
        decided.contains("Provisioning") && !decided.contains("not registered"),
        "provision refuses before it looks at the name:\n{decided}"
    );
}

/// The JSON-RPC answer inside one raw response (its `data:` line, without the
/// transport framing around it, whose event id and length differ per call),
/// with the quoted domain name taken out, so the answer for a hidden name and
/// the answer for an unknown one can be compared byte for byte.
fn without_name(raw: &str, name: &str) -> String {
    let answer = raw
        .lines()
        .find(|line| line.starts_with("data: "))
        .unwrap_or(raw);
    answer.replace(&format!("'{name}'"), "'NAME'")
}

/// **Every collaboration verb answers a hidden domain and an unknown one with
/// the same bytes, and neither lists a domain the caller may not see.**
///
/// The four verbs that take a domain by name and act on its origin used to let
/// an unregistered name through to an unscoped lookup, whose refusal listed
/// every registered domain, private ones included. So a typo read back the
/// name of `lab`, which this caller is not shown anywhere else. `origin_status`
/// and `update_domain` are pinned beside them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_collaboration_verbs_answer_a_hidden_and_an_unknown_domain_alike() {
    let ctx = mcp_team_ctx().await;
    let stranger = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&stranger)).await;

    for (tool, extra) in [
        ("share_changes", serde_json::json!({})),
        ("withdraw_proposal", serde_json::json!({})),
        (
            "resolve_conflict",
            serde_json::json!({ "path": "lab-note.md" }),
        ),
        (
            "discard_changes",
            serde_json::json!({ "paths": ["lab-note.md"] }),
        ),
        ("origin_status", serde_json::json!({})),
        ("update_domain", serde_json::json!({})),
    ] {
        let ask = |name: &str| {
            let mut arguments = extra.clone();
            arguments["domain"] = serde_json::json!(name);
            arguments
        };
        let hidden = session.call_tool(tool, ask("lab")).await;
        let unknown = session.call_tool(tool, ask("nope")).await;
        assert!(
            unknown.contains("not registered") && unknown.contains("[open, second]"),
            "{tool} refuses an unknown name with the visible set:\n{unknown}"
        );
        assert!(
            !unknown.contains("lab"),
            "{tool} names no domain this caller may not see:\n{unknown}"
        );
        assert_eq!(
            without_name(&hidden, "lab"),
            without_name(&unknown, "nope"),
            "{tool} answers a hidden name exactly like an unknown one"
        );
    }
}

/// Give `lab` an origin state with one open proposal carrying a reviewer's
/// comment, checked at a fixed time: what a pull leaves behind.
fn seed_lab_feedback(ctx: &VisibilityCtx) {
    let mut state = crystalline_remote::state::OriginState::new("acme/lab", "main");
    state.last_checked = Some(
        crystalline_core::time::parse_rfc3339("2026-11-01T09:30:00Z")
            .unwrap()
            .stamp(),
    );
    state.proposals.push(
        serde_json::from_value(serde_json::json!({
            "number": 7,
            "url": "https://github.com/acme/lab/pull/7",
            "branch": "crystalline/share-7",
            "title": "Share lab notes",
            "created_at": "2026-10-30T08:00:00Z",
            "status": "Open",
            "files": [],
            "review_state": "changes_requested",
            "feedback": [{
                "author": "ana",
                "body": "needs a source",
                "path": null,
                "line": null,
                "submitted_at": "2026-10-31T10:00:00Z",
                "kind": "comment"
            }]
        }))
        .unwrap(),
    );
    state
        .save(&ctx.tmp.path().join("origins").join("lab"))
        .unwrap();
}

/// **`update_domain` hands review feedback to a reader, and only an admin's
/// or a domain manager's call starts a pull.** `POST
/// /api/v1/domains/{domain}/sync` is open to an instance admin and a manager
/// of the domain, so an editor's or a viewer's agent may not start the same
/// pull over MCP. It still gets the reviewers' comments: the call reads what
/// the last pull stored, says nothing was pulled and when the repository was
/// last checked, and never reaches the forge. An admin's call pulls, and so
/// does a manager's call that names the domain; a manager's call for every
/// domain stays the stored feedback.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_domain_shows_a_reader_the_feedback_and_pulls_only_for_an_admin_or_manager() {
    let ctx = mcp_team_ctx_with_forge().await;
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Editor)
        .await;
    ctx.add_member(
        "lab",
        "looker",
        crystalline_service::rest::MemberLevel::Viewer,
    )
    .await;
    seed_lab_feedback(&ctx);
    let before = std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap();
    for who in ["mem", "looker"] {
        let session = McpTestSession::open(&ctx.addr, Some(&ctx.token_for(who).await)).await;
        for args in [
            serde_json::json!({ "domain": "lab" }),
            serde_json::json!({}),
        ] {
            let answer = session.call_tool("update_domain", args.clone()).await;
            assert!(
                answer.contains("needs a source"),
                "{who} {args}: the comment text is there:\n{answer}"
            );
            assert!(
                answer.contains(
                    "only an instance admin or a manager of this domain can start a new pull"
                ) && answer.contains("2026-11-01T09:30:00Z"),
                "{who} {args}: the answer says nothing was pulled, and since when:\n{answer}"
            );
            // A pull would have gone to the forge double, which holds no
            // repository, and come back as an error row (see the admin below).
            assert!(
                !answer.contains("Could not find the GitHub repository"),
                "{who} {args}: no pull was started:\n{answer}"
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap(),
        before,
        "nothing was pulled into the folder"
    );

    // A caller that may not read the domain is answered as before: a hidden
    // name is an unregistered one.
    let out = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("out").await)).await;
    let hidden = out
        .call_tool("update_domain", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(hidden.contains("not registered"), "{hidden}");
    assert!(!hidden.contains("needs a source"), "{hidden}");

    // The admin's call starts the pull.
    let boss = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("boss").await)).await;
    let pulled = boss
        .call_tool("update_domain", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(!pulled.contains("can start a new pull"), "{pulled}");
    // The forge double holds no repository, so the pull it started comes
    // back as that domain's error row: proof the call went to the forge.
    assert!(
        pulled.contains("Could not find the GitHub repository acme/lab"),
        "the admin's call started a pull: {pulled}"
    );

    // A manager of the domain starts the pull of that domain too, but not a
    // pull of every domain: that call reads the stored feedback. An instance
    // editor, so the right comes from the membership alone.
    ctx.store
        .add_user("minder", "minder", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    ctx.add_member(
        "lab",
        "minder",
        crystalline_service::rest::MemberLevel::Manager,
    )
    .await;
    let minder = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("minder").await)).await;
    let pulled = minder
        .call_tool("update_domain", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(!pulled.contains("can start a new pull"), "{pulled}");
    assert!(
        pulled.contains("Could not find the GitHub repository acme/lab"),
        "the manager's call started a pull: {pulled}"
    );
    let every = minder
        .call_tool("update_domain", serde_json::json!({}))
        .await;
    assert!(
        every.contains("only an instance admin or a manager of this domain can start a new pull"),
        "{every}"
    );
    assert!(
        !every.contains("Could not find the GitHub repository"),
        "a pull of every domain stays an admin's: {every}"
    );
}

/// **`provision` allow and deny never tell a hidden domain from an unknown
/// one.** The checks that do not depend on the name (the instance admin gate
/// for `apply`, the nothing-declared gate) answer first and the same whatever
/// name was passed; only then is the name checked, and a hidden name and an
/// unknown one get the same bytes there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_answers_a_hidden_and_an_unknown_domain_alike() {
    let decide = |name: &str| serde_json::json!({ "action": "allow", "domain": name });

    // A signed-in member decides for itself, so it passes the role gate and
    // meets the declaration gate, for every name.
    let ctx = mcp_ctx(true).await;
    let stranger = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&stranger)).await;
    let hidden = session.call_tool("provision", decide("lab")).await;
    let unknown = session.call_tool("provision", decide("nope")).await;
    let visible = session.call_tool("provision", decide("open")).await;
    assert!(hidden.contains("Provisioning"), "{hidden}");
    assert_eq!(
        without_name(&hidden, "lab"),
        without_name(&unknown, "nope"),
        "hidden and unknown answer alike"
    );
    assert_eq!(
        without_name(&hidden, "lab"),
        without_name(&visible, "open"),
        "and a visible name answers the same"
    );

    // An admin sees every domain, so its answers are the same too.
    let boss = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&boss)).await;
    let hidden = session.call_tool("provision", decide("lab")).await;
    let unknown = session.call_tool("provision", decide("nope")).await;
    assert_eq!(
        without_name(&hidden, "lab"),
        without_name(&unknown, "nope"),
        "an admin is answered by the gate that does not depend on the name"
    );

    // The open tier: nothing declares provisioning here, so that gate answers
    // for every name.
    let ctx = mcp_ctx(false).await;
    let session = McpTestSession::open(&ctx.addr, None).await;
    let hidden = session.call_tool("provision", decide("lab")).await;
    let unknown = session.call_tool("provision", decide("nope")).await;
    assert!(hidden.contains("Provisioning"), "{hidden}");
    assert_eq!(
        without_name(&hidden, "lab"),
        without_name(&unknown, "nope"),
        "the open tier answers alike too"
    );
}

/// The one folder skill `open` ships in [`provisioning_ctx`].
const TIDE_SKILL: &[u8] =
    b"---\nname: tide-tables\ndescription: Reads the harbor's tide tables.\n---\n\n# tide-tables\n";

/// [`mcp_ctx`] with `auth.mcp` on, where `open` declares `## Provisioning`
/// and ships one folder skill, `tide-tables`, and claude-code is onboarded in
/// the scratch state directory `state` redirects to. A reconcile on this
/// machine then lands under the scratch home, never in the developer's own,
/// and a test can see whether one happened.
async fn provisioning_ctx(state: &crate::support::ScratchStateDir) -> VisibilityCtx {
    let receipt = crystalline_core::config::state_dir()
        .unwrap()
        .join("installs.json");
    assert!(receipt.starts_with(state.home()), "{}", receipt.display());
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(
        &receipt,
        serde_json::json!({
            "format": 1,
            "installs": [{
                "harness": "claude-code",
                "scope": "user",
                "version": "0.0.0",
                "parts": { "mcp": true, "hooks": true, "skills": true },
                "skills": []
            }]
        })
        .to_string(),
    )
    .unwrap();
    let ctx = mcp_ctx(true).await;
    crate::support::write_provisioned_skill(
        &ctx.tmp.path().join("open"),
        "tide-tables",
        &[("SKILL.md", TIDE_SKILL)],
    );
    ctx.engine.sync(None).await.unwrap();
    ctx
}

/// Serializes the tests that look into the scratch harness folder. Under
/// plain `cargo test` the tests of this binary share one scratch home, so an
/// admin's install would otherwise show up in a member's "nothing is
/// installed" check. Under nextest each test owns its process and this lock
/// is free.
///
/// The rule: every test in this binary that acquires
/// [`crate::support::ScratchStateDir`] takes this lock first and holds it to
/// its end. A test that held a scratch handle without it would keep the
/// shared home, and an earlier test's install in it, alive across the
/// others.
static HARNESS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The `decision` an answered `provision` `status` reports for `domain`.
fn status_decision(raw: &str, domain: &str) -> serde_json::Value {
    let status = answer_of(raw).unwrap_or_else(|e| panic!("status answers: {e}"));
    status["domains"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["domain"] == domain))
        .map(|row| row["decision"].clone())
        .unwrap_or_else(|| panic!("status names {domain}:\n{status}"))
}

/// **A signed-in member decides for itself over HTTP, and `apply` stays with
/// the admin.** The member's allow is kept on its own account: `config.yaml`
/// keeps every byte, nothing is installed on the server's machine, and the
/// server serves the member the domain's skill from then on. Another member
/// who decided nothing is served nothing. Hidden and unknown names still get
/// the same bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_decides_for_itself_over_http_and_apply_stays_admin_only() {
    let _harness = HARNESS_LOCK.lock().await;
    let state = crate::support::ScratchStateDir::acquire();
    let ctx = provisioning_ctx(&state).await;
    let config_path = ctx.tmp.path().join("config.yaml");
    let config_before = std::fs::read(&config_path).unwrap();
    let installed = state.home().join(".claude/skills/tide-tables");
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;

    let listed = session.request("skills/list", serde_json::json!({})).await;
    assert!(
        listed.contains("crystalline-routing") && !listed.contains("tide-tables"),
        "an undecided domain serves the member no skill:\n{listed}"
    );

    let decided = session
        .call_tool(
            "provision",
            serde_json::json!({ "action": "allow", "domain": "open" }),
        )
        .await;
    assert!(
        decided.contains("decided") && decided.contains("kept on your account"),
        "{decided}"
    );
    assert_eq!(
        std::fs::read(&config_path).unwrap(),
        config_before,
        "a member's decision leaves config.yaml as it was"
    );
    assert_eq!(
        ctx.store.account_provision("out", "open").await.unwrap(),
        Some(crystalline_core::config::Provision::all()),
        "it is kept on the member's account"
    );
    assert!(
        !installed.exists(),
        "and nothing is installed on the server's machine"
    );

    let status = session
        .call_tool("provision", serde_json::json!({ "action": "status" }))
        .await;
    assert_eq!(status_decision(&status, "open"), "allowed", "{status}");

    let listed = session.request("skills/list", serde_json::json!({})).await;
    assert!(
        listed.contains("tide-tables"),
        "the member is served the skill it allowed:\n{listed}"
    );
    let other = ctx.token_for("mem").await;
    let listed = McpTestSession::open(&ctx.addr, Some(&other))
        .await
        .request("skills/list", serde_json::json!({}))
        .await;
    assert!(
        !listed.contains("tide-tables"),
        "another member's decision is its own:\n{listed}"
    );

    let applied = session
        .call_tool("provision", serde_json::json!({ "action": "apply" }))
        .await;
    assert!(applied.contains("instance admin"), "{applied}");
    assert!(!installed.exists(), "{applied}");

    let decide = |name: &str| serde_json::json!({ "action": "allow", "domain": name });
    let hidden = session.call_tool("provision", decide("lab")).await;
    let unknown = session.call_tool("provision", decide("nope")).await;
    assert_eq!(
        without_name(&hidden, "lab"),
        without_name(&unknown, "nope"),
        "a hidden name and an unknown one answer alike"
    );
    assert!(!hidden.contains("confidential"), "{hidden}");
    assert_eq!(
        ctx.store.account_provisions("out").await.unwrap().len(),
        1,
        "and neither is recorded"
    );

    let denied = session
        .call_tool(
            "provision",
            serde_json::json!({ "action": "deny", "domain": "open" }),
        )
        .await;
    assert!(denied.contains("kept on your account"), "{denied}");
    assert_eq!(
        ctx.store.account_provision("out", "open").await.unwrap(),
        Some(crystalline_core::config::Provision::Deny)
    );
    let listed = session.request("skills/list", serde_json::json!({})).await;
    assert!(!listed.contains("tide-tables"), "{listed}");
    assert_eq!(std::fs::read(&config_path).unwrap(), config_before);
}

/// **An admin over HTTP decides for this machine, in `config.yaml`, the same
/// as the terminal.** No account row is written, the admin is served the
/// skill, the skill is installed into this machine's onboarded harness, and
/// `apply` is not refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_over_http_decides_in_config_yaml() {
    let _harness = HARNESS_LOCK.lock().await;
    let state = crate::support::ScratchStateDir::acquire();
    let ctx = provisioning_ctx(&state).await;
    let token = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;

    let decided = session
        .call_tool(
            "provision",
            serde_json::json!({ "action": "allow", "domain": "open" }),
        )
        .await;
    assert!(
        decided.contains("decided") && !decided.contains("kept on your account"),
        "{decided}"
    );
    let saved: GlobalConfig =
        crystalline_core::config::load_yaml(&ctx.tmp.path().join("config.yaml")).unwrap();
    assert_eq!(
        saved.domains["open"].provision,
        Some(crystalline_core::config::Provision::all()),
        "the admin's decision is the machine's"
    );
    assert!(
        ctx.store
            .account_provisions("boss")
            .await
            .unwrap()
            .is_empty(),
        "and no account row is written"
    );
    assert!(
        state.home().join(".claude/skills/tide-tables").exists(),
        "the skill is installed into this machine's harness"
    );

    let listed = session.request("skills/list", serde_json::json!({})).await;
    assert!(
        listed.contains("tide-tables"),
        "the admin is served what config.yaml selects:\n{listed}"
    );

    let applied = session
        .call_tool("provision", serde_json::json!({ "action": "apply" }))
        .await;
    assert!(
        !applied.contains("instance admin") && answer_of(&applied).is_ok(),
        "{applied}"
    );
}

/// **A `## Provisioning` section in a domain a member may not see offers that
/// member nothing.** Only `lab`, which `out` cannot see, declares here, so
/// `out`'s allow meets the nothing-declared refusal for a visible name and an
/// unknown one alike, and the tool tells it nothing about `lab`. A member of
/// `lab` and an admin get past that gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_domains_declaration_offers_a_member_nothing() {
    let _harness = HARNESS_LOCK.lock().await;
    // The admin's deny reconciles this machine: keep it in a scratch home.
    let _state = crate::support::ScratchStateDir::acquire();
    let ctx = mcp_ctx(true).await;
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Viewer)
        .await;
    crate::support::write_provisioned_skill(
        &ctx.tmp.path().join("lab"),
        "lab-tool",
        &[(
            "SKILL.md",
            b"---\nname: lab-tool\ndescription: A lab tool.\n---\n\n# lab-tool\n",
        )],
    );
    ctx.engine.sync(None).await.unwrap();
    let decide = |name: &str| serde_json::json!({ "action": "allow", "domain": name });

    let stranger = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&stranger)).await;
    let visible = session.call_tool("provision", decide("open")).await;
    let hidden = session.call_tool("provision", decide("lab")).await;
    let unknown = session.call_tool("provision", decide("nope")).await;
    assert!(visible.contains("## Provisioning"), "{visible}");
    assert_eq!(
        without_name(&visible, "open"),
        without_name(&hidden, "lab"),
        "{hidden}"
    );
    assert_eq!(
        without_name(&visible, "open"),
        without_name(&unknown, "nope"),
        "{unknown}"
    );

    for who in ["mem", "boss"] {
        let token = ctx.token_for(who).await;
        let answer = McpTestSession::open(&ctx.addr, Some(&token))
            .await
            .call_tool(
                "provision",
                serde_json::json!({ "action": "deny", "domain": "lab" }),
            )
            .await;
        assert!(
            !answer.contains("## Provisioning") && answer.contains("decided"),
            "{who} may see lab, so its declaration counts:\n{answer}"
        );
    }
}

/// **When what a member may see cannot be read, nothing is offered.** The
/// visibility table is broken, so the declaration in `open` cannot be
/// weighed for this member: the gate fails closed and answers the
/// nothing-declared refusal instead of letting a declaration it cannot
/// place count.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_is_offered_nothing_when_its_visibility_cannot_be_read() {
    let ctx = mcp_ctx_with(true, Some(Fault::Visibility), false).await;
    crate::support::write_provisioned_skill(
        &ctx.tmp.path().join("open"),
        "tide-tables",
        &[("SKILL.md", TIDE_SKILL)],
    );
    let token = ctx.token_for("out").await;
    let answer = McpTestSession::open(&ctx.addr, Some(&token))
        .await
        .call_tool(
            "provision",
            serde_json::json!({ "action": "allow", "domain": "open" }),
        )
        .await;
    assert!(answer.contains("## Provisioning"), "{answer}");
    assert_eq!(ctx.store.account_provisions("out").await.unwrap(), vec![]);
}

/// **An attachment is reachable only inside a domain the caller may see.**
///
/// `resources/read` is the one attachment path a caller reaches cold: the uri
/// names its domain outright and nothing had to be read first to learn the
/// name, so a client can ask for any domain's file without ever touching a
/// scoped verb.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attachment_in_a_hidden_domain_is_not_readable() {
    let ctx = mcp_ctx(true).await;
    let uri = "crystalline://lab/assets/secret.txt";

    let stranger = ctx.token_for("out").await;
    let refused = era_post(
        &ctx.addr,
        1,
        "resources/read",
        serde_json::json!({ "uri": uri }),
        Some(&stranger),
    )
    .await;
    assert!(
        !refused.contains("nobody outside lab"),
        "a stranger never gets the bytes:\n{refused}"
    );
    assert!(
        refused.contains("not registered"),
        "and is answered as though the domain were not registered:\n{refused}"
    );

    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Viewer)
        .await;
    let member = ctx.token_for("mem").await;
    let served = era_post(
        &ctx.addr,
        2,
        "resources/read",
        serde_json::json!({ "uri": uri }),
        Some(&member),
    )
    .await;
    assert!(
        served.contains("nobody outside lab"),
        "a member does:\n{served}"
    );
    assert!(
        served.contains("\\\"cacheScope\\\":\\\"private\\\"")
            || served.contains("\"cacheScope\":\"private\""),
        "and the answer is cached per caller rather than shared, since it \
         depends on who asked:\n{served}"
    );
}

/// **`server/discover` hands each modern peer its own index.**
///
/// The era deletes `initialize` outright and moves `instructions` to
/// `DiscoverResult`, so this is the modern client's only onboarding channel -
/// and unlike the legacy handshake it carries a request context, so it is
/// scoped per caller rather than degraded for everybody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discover_onboards_each_caller_with_the_domains_it_may_see() {
    let ctx = mcp_ctx(true).await;
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Viewer)
        .await;

    let stranger = ctx.token_for("out").await;
    let theirs = era_post(
        &ctx.addr,
        1,
        "server/discover",
        serde_json::json!({}),
        Some(&stranger),
    )
    .await;
    assert!(
        theirs.contains("CRYSTALLINE KNOWLEDGE ROUTING") && theirs.contains("- open:"),
        "a stranger is still onboarded:\n{theirs}"
    );
    assert!(
        !theirs.contains("- lab:") && !theirs.contains("confidential lab questions"),
        "with no bullet of the domain it may not see:\n{theirs}"
    );

    let member = ctx.token_for("mem").await;
    let mine = era_post(
        &ctx.addr,
        2,
        "server/discover",
        serde_json::json!({}),
        Some(&member),
    )
    .await;
    assert!(
        mine.contains("confidential lab questions"),
        "a member is onboarded into it:\n{mine}"
    );

    // The `onboarding` prompt is the same block by another channel, and it
    // carries a request context too, so it is scoped rather than degraded.
    let prompted = era_post(
        &ctx.addr,
        3,
        "prompts/get",
        serde_json::json!({ "name": "onboarding" }),
        Some(&stranger),
    )
    .await;
    assert!(
        prompted.contains("CRYSTALLINE KNOWLEDGE ROUTING"),
        "the prompt answers:\n{prompted}"
    );
    assert!(
        !prompted.contains("confidential lab questions"),
        "and drops the bullets of a domain this caller may not see:\n{prompted}"
    );
}

/// **The legacy handshake over HTTP names the domains the caller may read,
/// and only those.**
///
/// `initialize` carries a request context, so the gate's identity is known
/// before the block is rendered. Each caller gets the block over its own
/// scope: a stranger and an instance viewer see the two shared domains, a
/// member of the private `lab` and an instance admin see `lab` as well. The
/// positive legs matter as much as the negative ones: a handshake that lost
/// the identity and fell back to the anonymous scope would hide `lab` from
/// everybody and pass every negative check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_http_handshake_names_exactly_the_domains_the_caller_may_read() {
    let ctx = mcp_ctx(true).await;
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Viewer)
        .await;

    for (who, sees_lab) in [
        ("out", false),
        ("looker", false),
        ("mem", true),
        ("boss", true),
    ] {
        let token = ctx.token_for(who).await;
        let handshake = raw_post(&ctx.addr, &initialize_body(), &[], Some(&token)).await;
        assert!(
            handshake.contains("CRYSTALLINE KNOWLEDGE ROUTING")
                && handshake.contains("Search before you answer"),
            "{who} gets the rules:\n{handshake}"
        );
        // An instance viewer's rows carry the (read-only) marker.
        assert!(
            handshake.contains("- open")
                && handshake.contains("Route here for shared questions")
                && handshake.contains("- second")
                && handshake.contains("Route here for second questions"),
            "{who} sees both shared domains by name:\n{handshake}"
        );
        assert!(
            !handshake.contains("domains registered"),
            "{who} gets names, not the count line:\n{handshake}"
        );
        if sees_lab {
            assert!(
                handshake.contains("- lab")
                    && handshake.contains("Route here for confidential lab questions"),
                "{who} may read lab and sees it:\n{handshake}"
            );
        } else {
            assert!(
                !handshake.contains("- lab")
                    && !handshake.contains("lab:")
                    && !handshake.contains("confidential lab questions")
                    && !handshake.contains("The private domain"),
                "{who} may not read lab and never sees it:\n{handshake}"
            );
        }
    }
}

/// **The open tier's handshake names the shared domains only.** With
/// `auth.mcp` off a session has no identity and reads as anonymous, which
/// sees no private domain, so its block names `open` and `second` and never
/// `lab`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_open_tier_handshake_names_only_the_shared_domains() {
    let ctx = mcp_ctx(false).await;
    let handshake = raw_post(&ctx.addr, &initialize_body(), &[], None).await;
    assert!(
        handshake.contains("- open")
            && handshake.contains("Route here for shared questions")
            && handshake.contains("- second")
            && handshake.contains("Route here for second questions"),
        "the shared domains are named:\n{handshake}"
    );
    assert!(
        !handshake.contains("- lab")
            && !handshake.contains("lab:")
            && !handshake.contains("confidential lab questions"),
        "the private one is not:\n{handshake}"
    );
}

/// **A handshake whose scope cannot be read names nothing, and still
/// answers.** The visibility table is broken, so what this caller may read is
/// unanswerable. `initialize` and `server/discover` both hand out the short
/// pointer, which names and counts no domain, instead of an error that ends
/// the session or a block over every domain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handshake_whose_scope_cannot_be_read_names_no_domain() {
    let ctx = mcp_ctx_with(true, Some(Fault::Visibility), false).await;
    let token = ctx.token_for("boss").await;
    let handshake = raw_post(&ctx.addr, &initialize_body(), &[], Some(&token)).await;
    let discovered = era_post(
        &ctx.addr,
        1,
        "server/discover",
        serde_json::json!({}),
        Some(&token),
    )
    .await;
    for (path, text) in [("initialize", &handshake), ("server/discover", &discovered)] {
        assert!(
            text.contains("\"result\"") && text.contains("CRYSTALLINE KNOWLEDGE ROUTING"),
            "{path} still answers with the pointer:\n{text}"
        );
        for name in ["open", "second", "lab"] {
            assert!(
                !text.contains(&format!("- {name}")) && !text.contains(&format!("{name}:")),
                "{path} names no domain ({name}):\n{text}"
            );
        }
        assert!(
            !text.contains("registered"),
            "{path} counts no domain:\n{text}"
        );
    }
}

/// The sentence the short pointer carries, which names and counts no domain.
const POINTER: &str = "If the Crystalline knowledge routing block is not already in your context";

/// The `initialize` and the `server/discover` answers for `token`.
async fn handshakes(ctx: &VisibilityCtx, token: &str) -> [String; 2] {
    [
        raw_post(&ctx.addr, &initialize_body(), &[], Some(token)).await,
        era_post(
            &ctx.addr,
            1,
            "server/discover",
            serde_json::json!({}),
            Some(token),
        )
        .await,
    ]
}

/// **A caller who may read no domain gets the pointer, not an empty
/// index.** An account whose instance knowledge level is `none` and that is
/// a member of no private domain may read nothing, so the full block would
/// say "(no domains are registered yet)", which is false for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_who_may_read_no_domain_gets_the_pointer() {
    let ctx = mcp_ctx(true).await;
    ctx.store.set_role("out", Role::None).await.unwrap();
    let token = ctx.token_for("out").await;
    for answer in handshakes(&ctx, &token).await {
        assert!(answer.contains(POINTER), "the pointer:\n{answer}");
        assert!(
            !answer.contains("no domains are registered") && !answer.contains("- open"),
            "no empty index and no name:\n{answer}"
        );
    }
}

/// **A handshake whose leases cannot be read gets the pointer.** Without the
/// leases the read limit hides every domain, so the full block would say
/// "(no domains are registered yet)"; the pointer is what an unreadable
/// scope gets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handshake_whose_leases_cannot_be_read_gets_the_pointer() {
    let ctx = mcp_ctx_with(true, Some(Fault::Leases), false).await;
    let token = ctx.token_for("boss").await;
    for answer in handshakes(&ctx, &token).await {
        assert!(
            answer.contains("\"result\"") && answer.contains(POINTER),
            "the pointer:\n{answer}"
        );
        assert!(
            !answer.contains("no domains are registered") && !answer.contains("- open"),
            "no empty index and no name:\n{answer}"
        );
    }
}

/// The calls on the accounts store that `work` makes, and its answer.
async fn counting<T>(store: &AuthStore, work: impl std::future::Future<Output = T>) -> (usize, T) {
    let before = store.calls();
    let answer = work.await;
    (store.calls() - before, answer)
}

/// The result of an MCP answer as text, for a comparison byte for byte.
fn result_text(raw: &str) -> String {
    let line = raw
        .lines()
        .find(|l| l.starts_with("data: "))
        .unwrap_or_else(|| panic!("no SSE data line in:\n{raw}"));
    let payload: serde_json::Value =
        serde_json::from_str(line.trim_start_matches("data: ")).unwrap();
    assert!(payload["result"].is_object(), "{payload}");
    payload["result"].to_string()
}

/// **An agent's handshake outside a run costs the same with any number of
/// domains.** Its answer is the short pointer, which names no domain, so the
/// read limit (who reads which domain, for every pair of them) is not worked
/// out for it: on a remote database that alone took longer than a client
/// waits. The answer is the pointer whatever the number of domains.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_handshake_outside_a_run_does_not_grow_with_the_domains() {
    let mut seen = Vec::new();
    for extra in [0, 9] {
        let ctx = mcp_ctx_with_many(extra).await;
        let (_, issued) = ctx
            .store
            .add_agent("nightly", None, AgentLoops::Both, "boss", "", 30 * 86_400)
            .await
            .unwrap();
        // The first use of a token stamps it; the counted ones do not.
        handshakes(&ctx, &issued.token).await;
        let (initialize, first) = counting(
            &ctx.store,
            raw_post(&ctx.addr, &initialize_body(), &[], Some(&issued.token)),
        )
        .await;
        let (discover, second) = counting(
            &ctx.store,
            era_post(
                &ctx.addr,
                1,
                "server/discover",
                serde_json::json!({}),
                Some(&issued.token),
            ),
        )
        .await;
        for answer in [&first, &second] {
            assert!(answer.contains(POINTER), "the pointer:\n{answer}");
            assert!(!answer.contains("- open"), "no name:\n{answer}");
        }
        seen.push((
            initialize,
            discover,
            result_text(&first),
            result_text(&second),
        ));
    }
    assert_eq!(seen[0], seen[1], "3 domains against 12");
}

/// **What an unattended session may read costs a few calls per domain, not
/// per pair of domains.** A session marked unattended with no lease is held
/// against every domain, the widest question there is; each domain's
/// visibility, members and collaborators are read once for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_read_limit_of_an_unattended_session_grows_with_the_domains_only() {
    let mut seen = Vec::new();
    for extra in [0, 9] {
        let ctx = mcp_ctx_with_many(extra).await;
        for i in 0..extra / 3 {
            ctx.store
                .set_domain_visibility(&format!("shared-domain-{i:02}"), true, "keeper")
                .await
                .unwrap();
        }
        let scope = Scope::User {
            account: "keeper".into(),
            admin: false,
        };
        let (calls, limit) =
            counting(&ctx.store, ctx.engine.read_limit_for(&scope, true, None)).await;
        assert!(limit.unwrap().hidden.contains("lab"));
        seen.push(calls);
    }
    assert!(
        seen[0] <= 3 * 3 + 1 && seen[1] <= 12 * 3 + 1,
        "at most three calls per domain and one for the accounts: {seen:?}"
    );
}

/// **The count tier counts only what the caller may read.** With 60 more
/// shared domains not even the bare names fit, so the block ends on the count
/// line. A stranger's count leaves the private `lab` out and nothing names
/// it; a member's count has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_count_tier_leaves_out_a_private_domain_the_caller_may_not_read() {
    let ctx = mcp_ctx_with_many(60).await;
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Viewer)
        .await;
    for (who, count) in [("out", 62), ("mem", 63)] {
        let token = ctx.token_for(who).await;
        for answer in handshakes(&ctx, &token).await {
            assert!(
                answer.contains(&format!("Domains:\\n{count} domains registered;")),
                "{who} gets the count tier with {count}:\n{answer}"
            );
            assert!(
                !answer.contains("- lab")
                    && !answer.contains("lab:")
                    && !answer.contains("confidential lab questions"),
                "{who}: the count tier names no domain:\n{answer}"
            );
        }
    }
}

/// **A resolver that cannot answer refuses; it never widens.**
///
/// Every scoped read holds one set of hidden domains for the whole call, read
/// from the accounts database. The failure mode worth testing is not the one
/// where that read says "nothing is hidden" - it is the one where it cannot
/// say anything at all, because an empty answer and an unanswerable question
/// look the same to a `unwrap_or_default`. Here the resolver's own table is
/// unreadable while the door is fine, so a call authenticates, reaches a tool,
/// and has to decide what to do with a question it cannot answer.
///
/// It answers nothing. Not the unfiltered list, not a partial one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scoped_read_refuses_when_the_resolver_cannot_answer() {
    let ctx = mcp_ctx_with(true, Some(Fault::Visibility), false).await;
    let token = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;

    for (tool, arguments) in [
        ("list_domains", serde_json::json!({})),
        ("browse_domain", serde_json::json!({ "domain": "open" })),
        ("search_engrams", serde_json::json!({ "query": "shared" })),
        (
            "read_engram",
            serde_json::json!({ "identifier": "open-note", "domain": "open" }),
        ),
    ] {
        let answer = session.call_tool(tool, arguments).await;
        assert!(
            answer.contains("\"error\""),
            "{tool} must refuse rather than answer:\n{answer}"
        );
        for leaked in ["lab", "open-note", "the shared thing is public"] {
            assert!(
                !answer.contains(leaked),
                "{tool} leaked '{leaked}' out of a read it could not scope:\n{answer}"
            );
        }
    }

    // And the engine agrees one layer down, so the refusal is the resolver's
    // rather than a happy accident of one verb's error handling.
    assert!(
        ctx.engine
            .hidden_domains(&crystalline_service::Scope::User {
                account: "boss".to_string(),
                admin: true,
            })
            .await
            .is_err(),
        "the resolver itself is what is failing, for the very scope those \
         calls were made under"
    );
}

/// A tool call over HTTP runs inside its request's span, so every line it
/// writes is found by the request id the response carries, not only the
/// failure line that names it as a field.
#[tokio::test]
async fn a_tool_call_over_http_logs_inside_its_request_span() {
    let written = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let sink = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || SpanSink(sink.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let ctx = mcp_ctx_with(true, Some(Fault::WriteList), false).await;
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let answer = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "open",
                "title": "Fresh Note",
                "content": "- [fact] a fresh fact #shared",
            }),
        )
        .await;
    let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
    let line = text
        .lines()
        .find(|line| line.contains("tool failed"))
        .unwrap_or_else(|| panic!("no failure line:\n{text}\n{answer}"));
    let id = answer
        .lines()
        .find_map(|line| line.strip_prefix("x-request-id: "))
        .unwrap_or_else(|| panic!("no request id:\n{answer}"))
        .trim();
    assert!(
        line.contains(&format!("request{{request_id={id}")),
        "the line sits in the request span: {line}"
    );
}

/// A writer into a shared buffer, for a scoped `fmt` subscriber.
struct SpanSink(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for SpanSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// B-1 item 7, the write half: a read is served without its read_only mark
/// when the write list is unreadable, but a write is not. The MCP write gate
/// asks the store and refuses on the same error, and no file is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_refuses_when_the_write_list_is_unreadable() {
    let ctx = mcp_ctx_with(true, Some(Fault::WriteList), false).await;
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let answer = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "open",
                "title": "Fresh Note",
                "content": "- [fact] a fresh fact #shared",
            }),
        )
        .await;
    // A store that cannot be read is the server's failure: the caller reads
    // the request id to report, and the store's text goes to the log only.
    assert!(
        answer.contains("Report this request id to your administrator"),
        "the write gate refuses on the unreadable write list:\n{answer}"
    );
    assert!(
        !ctx.path("open", "fresh-note.md").exists(),
        "and nothing is written"
    );
}

/// **`provision` with `action: "status"` enumerates, so it is scoped like every
/// other listing.**
///
/// `status` walks every registered domain and reports one entry per domain
/// whether or not that domain declares a `## Provisioning` section, so its
/// `domains` array is a complete list of names - the same disclosure
/// `list_domains` exists to prevent, through a verb nobody would look at twice.
/// It is a pure read and stays allowed on a read-only instance, so the answer
/// is to narrow what it may see rather than to refuse it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_status_lists_only_the_domains_a_caller_may_see() {
    let ctx = mcp_ctx(true).await;
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Viewer)
        .await;

    let status = serde_json::json!({ "action": "status" });

    let stranger = ctx.token_for("out").await;
    let theirs = McpTestSession::open(&ctx.addr, Some(&stranger))
        .await
        .call_tool("provision", status.clone())
        .await;
    assert!(
        theirs.contains("open") && theirs.contains("second"),
        "a stranger still gets a real report:\n{theirs}"
    );
    assert!(
        !theirs.contains("lab"),
        "with no entry for the domain it may not see:\n{theirs}"
    );

    for (who, token) in [
        ("mem", ctx.token_for("mem").await),
        ("boss", ctx.token_for("boss").await),
    ] {
        let mine = McpTestSession::open(&ctx.addr, Some(&token))
            .await
            .call_tool("provision", status.clone())
            .await;
        assert!(
            mine.contains("lab"),
            "{who} may see lab, so its status names it:\n{mine}"
        );
    }
}

/// The same, one tier down: with `auth.mcp` off there is nobody to be, and the
/// open tier must not be the way around the filter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_status_hides_a_private_domain_from_the_open_tier_too() {
    let ctx = mcp_ctx(false).await;
    let report = McpTestSession::open(&ctx.addr, None)
        .await
        .call_tool("provision", serde_json::json!({ "action": "status" }))
        .await;
    assert!(report.contains("open"), "the report is real:\n{report}");
    assert!(
        !report.contains("lab"),
        "and names no private domain:\n{report}"
    );
}

/// **`provision` `apply` changes this instance, so it needs the instance admin
/// role; allow and deny by a member are that member's own decision.**
///
/// `apply` runs the harness CLIs on the machine the daemon runs on, installing
/// skills, commands, agents and MCP server entries into whoever's harnesses
/// live there. That is the class `add_domain` and `configure` are gated as.
/// A member's allow, deny, take and skip are kept on that member's account
/// and change nothing on the machine, so they need no role: an editor and a
/// viewer alike pass the role gate and meet the declaration gate below it
/// (nothing here declares provisioning). An admin's decision is written into
/// `config.yaml`, which the admin role already covers.
///
/// `status` is not in the set: it is a read, and it is scoped rather than
/// refused (see `provision_status_lists_only_the_domains_a_caller_may_see`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_apply_needs_the_instance_admin_role_and_a_member_decides_for_itself() {
    let ctx = mcp_ctx(true).await;
    let decisions = [
        serde_json::json!({ "action": "allow", "domain": "open" }),
        serde_json::json!({ "action": "deny", "domain": "open" }),
    ];
    let apply = serde_json::json!({ "action": "apply" });

    for who in ["looker", "out"] {
        let token = ctx.token_for(who).await;
        let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
        let refused = session.call_tool("provision", apply.clone()).await;
        assert!(
            refused.contains("instance admin"),
            "provision apply is refused for {who}, and the refusal names the \
             role:\n{refused}"
        );
        for action in &decisions {
            let answer = session.call_tool("provision", action.clone()).await;
            assert!(
                !answer.contains("instance admin"),
                "{who} decides for itself, so {action} is not role gated:\n{answer}"
            );
            assert!(
                answer.contains("## Provisioning"),
                "and meets the declaration gate:\n{answer}"
            );
        }
    }

    // An admin passes the role gate and meets the declaration gate instead,
    // which is the next refusal down and proves the first one is behind it
    // rather than in front of everybody.
    let boss = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&boss)).await;
    for action in decisions.iter().chain([&apply]) {
        let answer = session.call_tool("provision", action.clone()).await;
        assert!(
            !answer.contains("instance admin"),
            "an admin is not refused by the role gate:\n{answer}"
        );
        assert!(
            answer.contains("## Provisioning"),
            "and reaches the declaration gate below it:\n{answer}"
        );
    }
}

/// The tier below: with `auth.mcp` off there is nobody to hold a role, and the
/// open tier keeps exactly the powers it had. The gate reads the setting that
/// creates that tier rather than the absence of an identity, so this is the
/// carve-out and not an accident of nobody being there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_is_not_role_gated_on_the_open_tier() {
    let ctx = mcp_ctx(false).await;
    let session = McpTestSession::open(&ctx.addr, None).await;
    let answer = session
        .call_tool(
            "provision",
            serde_json::json!({ "action": "allow", "domain": "open" }),
        )
        .await;
    assert!(
        !answer.contains("instance admin"),
        "the open tier is not role gated:\n{answer}"
    );
    assert!(
        answer.contains("## Provisioning"),
        "and meets the declaration gate as it always did:\n{answer}"
    );
}

/// **The aggregate collaboration verbs answer over the caller's own domains.**
///
/// `origin_status` and `update_domain` both take an optional domain, and with
/// none they sweep every registered domain that carries an origin. That
/// aggregate form is where a private team domain's name, its open proposals and
/// its conflicts would reach a stranger - and `update_domain` would go further
/// and pull into it, a write inside a domain the caller is not a member of.
///
/// Only `lab` carries an origin here, so a caller that may not see it has an
/// empty target list: nothing resolves a provider and nothing reaches the
/// network, which is also what keeps this test offline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_aggregate_origin_verbs_answer_over_visible_domains_only() {
    let ctx = mcp_team_ctx().await;
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Viewer)
        .await;
    let before = std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap();

    let stranger = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&stranger)).await;
    let status = session
        .call_tool("origin_status", serde_json::json!({}))
        .await;
    assert!(
        status.contains("connection"),
        "the verb answers rather than refusing:\n{status}"
    );
    assert!(
        !status.contains("lab") && !status.contains("acme"),
        "and names no team domain this caller may not see:\n{status}"
    );

    let pulled = session
        .call_tool("update_domain", serde_json::json!({}))
        .await;
    assert!(
        !pulled.contains("lab"),
        "the sweep pull names none of it either:\n{pulled}"
    );
    assert_eq!(
        std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap(),
        before,
        "and nothing was pulled into a domain the caller is no member of"
    );

    // Naming it directly is answered as an unregistered domain, and the
    // registered set the error names is filtered too.
    let named = session
        .call_tool("origin_status", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(
        named.contains("not registered") && !named.contains("acme"),
        "a named hidden team domain is refused as unregistered:\n{named}"
    );

    for (who, token) in [
        ("mem", ctx.token_for("mem").await),
        ("boss", ctx.token_for("boss").await),
    ] {
        let mine = McpTestSession::open(&ctx.addr, Some(&token))
            .await
            .call_tool("origin_status", serde_json::json!({}))
            .await;
        assert!(
            mine.contains("lab"),
            "{who} may see lab, so the sweep reports it:\n{mine}"
        );
    }
}

/// **A call whose two halves disagree is refused before it can name anything.**
///
/// An absolute `crystalline://` identifier and a different `domain` argument
/// used to send the gate and the engine to two different domains: the gate
/// checked the identifier's, the engine used the argument's, and the argument
/// was never checked at all. Reaching the unscoped source lookup behind it
/// answers with the whole registered set, private domains included - a full
/// enumeration out of a write the caller was never entitled to make.
///
/// Both halves are now the named domain, and the engine refuses the mismatch
/// itself, so neither the registered set nor a path inside a hidden domain
/// comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mismatched_identifier_and_domain_names_no_other_domain() {
    let ctx = mcp_ctx(true).await;
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;

    // An unregistered domain argument: the error must not enumerate.
    let ghost = session
        .call_tool(
            "move_engram",
            serde_json::json!({
                "identifier": "crystalline://open/open-note",
                "domain": "ghost",
                "destination": "y.md",
            }),
        )
        .await;
    assert!(
        ghost.contains("not registered"),
        "the call is refused at the domain check rather than somewhere earlier, \
         which is what makes the assertion below say anything:\n{ghost}"
    );
    assert!(
        !ghost.contains("lab"),
        "and the registered set it names is the caller's own:\n{ghost}"
    );

    // A hidden domain argument: answered as an unregistered one, with no
    // path-existence oracle inside it.
    let hidden = session
        .call_tool(
            "move_engram",
            serde_json::json!({
                "identifier": "crystalline://open/open-note",
                "domain": "lab",
                "destination": "lab-note.md",
            }),
        )
        .await;
    assert!(
        hidden.contains("not registered"),
        "a hidden domain argument is the unregistered answer:\n{hidden}"
    );
    assert!(
        !hidden.contains("already exists"),
        "and never a report about what is inside it:\n{hidden}"
    );
    assert!(
        std::fs::read_to_string(ctx.path("open", "open-note.md")).is_ok(),
        "nothing moved"
    );
}

/// **A padded domain name is the same call, and it is answered the same way.**
///
/// `destination_domain` is a plain string with no normalizer between the
/// surface and the verb, so `"open "` and `"open"` are two different domains as
/// far as the engine is concerned and one of them is registered. A gate that
/// trimmed it would pass the call (the trimmed spelling is a domain this caller
/// may write) and hand the untrimmed one to a lookup that answers with every
/// registered domain on the instance, private ones included - a full
/// enumeration out of one trailing space.
///
/// The gate reads the field the way the verb reads it, and the lookup behind it
/// is scoped, so the answer is the ordinary unregistered-domain answer over the
/// caller's own visible set.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_padded_destination_domain_is_answered_like_a_missing_one() {
    let ctx = mcp_ctx(true).await;
    // A stranger with nothing but its instance role: it may write `open`, and
    // `lab` does not exist for it.
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;

    let padded = session
        .call_tool(
            "move_engram",
            serde_json::json!({
                "identifier": "open-note",
                "domain": "open",
                "destination": "y.md",
                "destination_domain": "open ",
            }),
        )
        .await;

    // The control: a name nobody registered, asked by the same caller in the
    // same session. The padded spelling has to answer exactly this.
    let missing = session
        .call_tool(
            "move_engram",
            serde_json::json!({
                "identifier": "open-note",
                "domain": "open",
                "destination": "y.md",
                "destination_domain": "ghost",
            }),
        )
        .await;
    assert!(
        missing.contains("not registered") && !missing.contains("lab"),
        "the control is the unregistered answer over the visible set:\n{missing}"
    );

    assert!(
        padded.contains("not registered"),
        "a padded name is refused as unregistered:\n{padded}"
    );
    assert!(
        !padded.contains("lab"),
        "and never names the domain this caller may not see:\n{padded}"
    );
    // And the whole of it, not only the two strings the assertions above pick
    // out: the JSON-RPC payload of the padded call is the payload of the
    // missing-name call with the name substituted, so there is nothing else in
    // it either. The payload rather than the raw response, because the frame
    // around it carries a per-response SSE event id that is not what this test
    // is about.
    let payload = |raw: &str| {
        raw.lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap_or_else(|| panic!("no JSON-RPC payload in:\n{raw}"))
            .to_string()
    };
    assert_eq!(
        payload(&padded).replace("open ", "ghost"),
        payload(&missing),
        "a padded name is answered exactly as a name nobody registered"
    );
    assert!(
        std::fs::read_to_string(ctx.path("open", "open-note.md")).is_ok()
            && !ctx.path("open", "y.md").exists(),
        "and nothing moved"
    );
}

/// The auth-off leg of
/// [`the_aggregate_origin_verbs_answer_over_visible_domains_only`]: with
/// `auth.mcp` off there is nobody to be, and the tier that has no accounts is
/// the one where a filter regression is least likely to be noticed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_aggregate_origin_verbs_hide_a_private_team_domain_from_the_open_tier() {
    let ctx = mcp_ctx_with(false, None, true).await;
    let before = std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap();
    let session = McpTestSession::open(&ctx.addr, None).await;

    let status = session
        .call_tool("origin_status", serde_json::json!({}))
        .await;
    assert!(
        status.contains("connection"),
        "the verb answers rather than refusing:\n{status}"
    );
    assert!(
        !status.contains("lab") && !status.contains("acme"),
        "and names no private team domain:\n{status}"
    );

    let pulled = session
        .call_tool("update_domain", serde_json::json!({}))
        .await;
    assert!(
        !pulled.contains("lab"),
        "the sweep pull names none of it either:\n{pulled}"
    );
    assert_eq!(
        std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap(),
        before,
        "and nothing was pulled into it"
    );
}

/// The forward-auth headers open no door here. `auth.mcp` is the locked rule
/// that every HTTP agent connection authenticates like a human user, and
/// `auth.proxy_headers` is a browser-facing mode: the gate resolves personal
/// MCP tokens and reads nothing else, so a handshake carrying the whole
/// quartet is refused in the identical words a bare one is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_headers_are_no_way_past_the_mcp_gate() {
    let (addr, _tmp, _store) = serve_with_mcp_auth_and(true, true, Some(false)).await;
    let refused = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{addr}/"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("Remote-User", "ada")
        .header("Remote-Name", "Ada Lovelace")
        .header("Remote-Email", "ada@example.test")
        .header("Remote-Groups", "admins")
        .body(initialize_body())
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 401, "an agent still authenticates");
    assert_eq!(refused.headers()["www-authenticate"], "Bearer");

    let bare = post_initialize(&addr, None).await;
    assert_eq!(bare.status(), 401);
    assert_eq!(
        refused.text().await.unwrap(),
        bare.text().await.unwrap(),
        "and is told the same thing a caller with no header at all is"
    );
}

// --- removing a domain, and the instance-state gate around it ---------------

/// The JSON-RPC payload out of one raw SSE response.
fn payload_of(raw: &str) -> serde_json::Value {
    let line = raw
        .lines()
        .find(|l| l.starts_with("data: "))
        .unwrap_or_else(|| panic!("no SSE data line in:\n{raw}"));
    serde_json::from_str(line.trim_start_matches("data: ")).unwrap()
}

/// Assert that `raw` carries a refusal the CLIENT renders - a `CallToolResult`
/// with `isError` - rather than a JSON-RPC protocol error, which rmcp's own
/// guidance says clients render opaquely.
///
/// This is the assertion the text-only checks beside it cannot make: the raw
/// frame carries the message in either shape, so `contains("admin")` passes
/// whichever one the handler chose. It matters because the whole content of
/// this refusal is teaching text naming who can end the domain, and both
/// shipped skills tell an agent to relay it rather than retry.
fn refusal_is_readable(raw: &str, label: &str) {
    let payload = payload_of(raw);
    assert_eq!(
        payload["result"]["isError"],
        serde_json::json!(true),
        "{label} must come back as a tool error the model reads, not a protocol error:\n{raw}"
    );
}

/// Whether `answer` still lists `domain` for the machine owner.
///
/// Read through the engine rather than through a second MCP call, so the
/// assertion is about what the instance holds rather than about what one scope
/// is shown.
async fn still_registered(ctx: &VisibilityCtx, domain: &str) -> bool {
    ctx.engine
        .list_domains(
            &crystalline_service::params::ListDomainsParams::default(),
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap()
        .to_string()
        .contains(&format!("\"{domain}\""))
}

/// **A private domain's owner unregisters it; a manager does not.**
///
/// The spec's locked rule, at the rung it is decided on: the owner of a private
/// domain and an instance admin may remove it, and every level below - manager
/// included - is refused with text naming who can. A manager may invite people
/// into the domain and may write it; ending the domain is not a membership
/// decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_private_domains_owner_removes_it_and_a_manager_cannot() {
    let ctx = mcp_ctx(true).await;
    ctx.add_member(
        "lab",
        "mem",
        crystalline_service::rest::MemberLevel::Manager,
    )
    .await;

    let manager = ctx.token_for("mem").await;
    let session = McpTestSession::open(&ctx.addr, Some(&manager)).await;
    let refused = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(
        refused.contains("admin") && refused.contains("owner"),
        "the refusal names who can remove it:\n{refused}"
    );
    refusal_is_readable(&refused, "a manager's removal refusal");
    assert!(
        still_registered(&ctx, "lab").await,
        "and the manager removed nothing"
    );

    let owner = ctx.token_for("keeper").await;
    let session = McpTestSession::open(&ctx.addr, Some(&owner)).await;
    let removed = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(
        removed.contains("unregistered"),
        "the owner's removal lands:\n{removed}"
    );
    assert!(
        !still_registered(&ctx, "lab").await,
        "and the domain is gone"
    );
    assert!(
        ctx.path("lab", "lab-note.md").exists(),
        "a file domain's files stay on disk"
    );
}

/// **A shared domain is an admin's to remove and nobody else's.**
///
/// There is no owner concept on a shared domain and none is invented here: the
/// same account that owns `lab` is an ordinary instance editor on `open`, and
/// is refused there. The admin is allowed, which is what keeps the refusal from
/// passing vacuously.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_domain_is_removed_by_an_admin_and_by_nobody_else() {
    let ctx = mcp_ctx(true).await;

    let editor = ctx.token_for("keeper").await;
    let session = McpTestSession::open(&ctx.addr, Some(&editor)).await;
    let refused = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "open" }))
        .await;
    assert!(
        refused.contains("admin"),
        "an editor on a shared domain is refused, naming who can:\n{refused}"
    );
    refusal_is_readable(&refused, "an editor's removal refusal on a shared domain");
    assert!(still_registered(&ctx, "open").await, "nothing was removed");

    let boss = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&boss)).await;
    let removed = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "open" }))
        .await;
    assert!(
        removed.contains("unregistered"),
        "an instance admin removes it:\n{removed}"
    );
    assert!(!still_registered(&ctx, "open").await, "and it is gone");
}

/// **A domain this caller may not see is not removable, and the refusal says
/// only that it is not registered.**
///
/// The gate would otherwise be an existence oracle: "you may not remove that"
/// tells a stranger the domain is there. The two answers are compared against
/// each other, so a later change that words one of them differently fails here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_hidden_domain_answers_exactly_as_removing_an_absent_one() {
    let ctx = mcp_ctx(true).await;
    let stranger = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&stranger)).await;

    let hidden = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(
        hidden.contains("not registered"),
        "a hidden domain is answered as an unregistered one:\n{hidden}"
    );
    let absent = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "nowhere" }))
        .await;
    // Compared as the JSON-RPC error message rather than as whole responses:
    // the SSE frame around it carries a per-connection event id and a chunk
    // length, which differ between two separate requests and say nothing about
    // what either caller was told.
    let message = |raw: &str| {
        payload_of(raw)["error"]["message"]
            .as_str()
            .unwrap_or_default()
            // The quoted name only: a bare substring swap would silently
            // mangle the comparison the day a fixture domain contains "lab".
            .replace("'lab'", "'nowhere'")
    };
    assert_eq!(
        message(&hidden),
        message(&absent),
        "the two refusals differ only in the name that was asked for"
    );
    assert!(
        still_registered(&ctx, "lab").await,
        "and the private domain is untouched"
    );
}

/// **The open tier removes nothing.**
///
/// With `auth.mcp` off an HTTP agent is nobody in particular, and unregistering
/// a domain is not something nobody in particular does. This is the one place
/// the open tier's carve-out does NOT apply: `add_domain` and `configure` keep
/// answering it exactly as they always did (the next test), because that is
/// what a default install already relies on, while removal is new and arrives
/// closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_open_tier_cannot_remove_a_domain() {
    let ctx = mcp_ctx(false).await;
    let session = McpTestSession::open(&ctx.addr, None).await;
    let refused = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "open" }))
        .await;
    assert!(
        refused.contains("admin"),
        "the open tier is refused, naming who can:\n{refused}"
    );
    refusal_is_readable(&refused, "the open tier's removal refusal");
    assert!(still_registered(&ctx, "open").await, "nothing was removed");
}

/// **Instance-state changes over MCP are an admin's, once agents authenticate.**
///
/// `add_domain` and `configure`'s mutating half write instance state, which the
/// JSON API has always gated admin-only; before this they were open to any
/// account whose agent held a token. A viewer and an editor are both refused;
/// an admin is not, which is what keeps the refusals from passing vacuously.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instance_state_changes_over_mcp_are_admin_only() {
    let ctx = mcp_ctx(true).await;

    for account in ["looker", "keeper"] {
        let token = ctx.token_for(account).await;
        let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
        let added = session
            .call_tool(
                "add_domain",
                serde_json::json!({ "domain": "spare", "virtual": true }),
            )
            .await;
        assert!(
            added.contains("admin"),
            "{account} may not create a domain over MCP:\n{added}"
        );
        // The same shape the removal refusal owes, asserted here so the two
        // gates on one surface cannot disagree about whether their teaching
        // text reaches the model at all.
        refusal_is_readable(&added, "an add_domain refusal");
        let configured = session
            .call_tool(
                "configure",
                serde_json::json!({ "set": { "github.enabled": "true" } }),
            )
            .await;
        assert!(
            configured.contains("admin"),
            "{account} may not change settings over MCP:\n{configured}"
        );
        refusal_is_readable(&configured, "a configure refusal");
        let shown = session.call_tool("configure", serde_json::json!({})).await;
        assert!(
            !shown.contains("\"error\""),
            "but reading the settings is not a change:\n{shown}"
        );
    }
    assert!(
        !still_registered(&ctx, "spare").await,
        "nothing was created"
    );

    let boss = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&boss)).await;
    let added = session
        .call_tool(
            "add_domain",
            serde_json::json!({ "domain": "spare", "virtual": true }),
        )
        .await;
    assert!(
        added.contains("spare") && !added.contains("admin"),
        "an admin creates one:\n{added}"
    );
}

/// **An admin's agent over HTTP is refused an operator setting too.**
///
/// The admin role decides who may change this instance's ordinary settings;
/// the network, the database and sign-in are the operator's, set with the
/// crystalline CLI on the server. A call that mixes one with an ordinary
/// key applies neither, and the refusal carries no value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_over_http_cannot_change_an_operator_setting() {
    let ctx = mcp_ctx(true).await;
    let config_path = ctx.tmp.path().join("config.yaml");
    let before = std::fs::read_to_string(&config_path).unwrap();
    let boss = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&boss)).await;

    let refused = session
        .call_tool(
            "configure",
            serde_json::json!({ "set": { "auth.mcp": "false", "recall.limit": "4" } }),
        )
        .await;
    refusal_is_readable(&refused, "an operator setting refusal");
    assert_eq!(
        payload_of(&refused)["result"]["content"][0]["text"],
        serde_json::json!("This setting is changed only with the crystalline CLI."),
        "{refused}"
    );
    // The file carries the proof for the operator key: the running state
    // would answer the same whatever the call wrote.
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), before);

    let shown = session.call_tool("configure", serde_json::json!({})).await;
    assert!(
        !shown.contains("auth.mcp"),
        "and the key is not listed:\n{shown}"
    );
    // A valid ordinary key in the same call was not applied either.
    let snapshot: serde_json::Value = serde_json::from_str(
        payload_of(&shown)["result"]["content"][0]["text"]
            .as_str()
            .expect("configure answers with text"),
    )
    .unwrap();
    let limit = snapshot["settings"]
        .as_array()
        .and_then(|s| s.iter().find(|v| v["key"] == "recall.limit"))
        .cloned()
        .expect("recall.limit is an agent setting");
    assert_ne!(
        limit["value"],
        serde_json::json!("4"),
        "the ordinary key in the refused call was not applied: {limit}"
    );
}

/// **The open tier keeps exactly the instance-state powers it had.**
///
/// The carve-out that keeps a default install unchanged: with `auth.mcp` off
/// there are no accounts to hold a role, and refusing here would take away what
/// every single-user install already does on every session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_open_tier_still_creates_domains_and_configures() {
    let ctx = mcp_ctx(false).await;
    let session = McpTestSession::open(&ctx.addr, None).await;
    let added = session
        .call_tool(
            "add_domain",
            serde_json::json!({ "domain": "spare", "virtual": true }),
        )
        .await;
    assert!(
        added.contains("spare") && !added.contains("admin"),
        "the open tier still creates a domain:\n{added}"
    );
    let configured = session
        .call_tool(
            "configure",
            serde_json::json!({ "set": { "search.salience_weight": "0.2" } }),
        )
        .await;
    // Asserted as the setting having actually moved rather than as the absence
    // of a word: the settings snapshot this answers with documents every key
    // an agent may change, and several of those doc strings say "admin" for reasons of their own.
    assert!(
        configured.contains("\\\"value\\\":\\\"0.2\\\""),
        "and still changes settings:\n{configured}"
    );

    // But never an operator setting: the open tier is refused one with the
    // same sentence as an admin, and a mixed call applies nothing.
    let config_path = ctx.tmp.path().join("config.yaml");
    let before = std::fs::read_to_string(&config_path).unwrap();
    let refused = session
        .call_tool(
            "configure",
            serde_json::json!({ "set": { "service.http": "0.0.0.0:7411", "recall.limit": "7" } }),
        )
        .await;
    refusal_is_readable(&refused, "an operator setting refusal on the open tier");
    assert_eq!(
        payload_of(&refused)["result"]["content"][0]["text"],
        serde_json::json!("This setting is changed only with the crystalline CLI."),
        "{refused}"
    );
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), before);
}

/// A policy change came back as a tool result that is not an error, never as
/// a protocol error: `result` is absent from a protocol error, so its
/// `isError` alone would read as null and pass.
fn changed_ok(raw: &str) {
    let payload = payload_of(raw);
    assert!(
        payload["result"].is_object(),
        "a tool result, not a protocol error:\n{raw}"
    );
    assert_ne!(
        payload["result"]["isError"],
        serde_json::json!(true),
        "{raw}"
    );
}

/// **Domain policies over MCP follow the owner rule; the open tier follows
/// edit_engram's.**
///
/// An editor of a shared domain may edit its MANIFEST but not change its
/// policies; the owner of a private domain and an instance admin may. A
/// domain the caller cannot see is the not-found a domain tool gives for it,
/// and a change to it is the same not-found.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domain_policies_over_mcp_follow_the_owner_rule() {
    let ctx = mcp_ctx(true).await;
    let set_sharing =
        |domain: &str| serde_json::json!({ "domain": domain, "set": { "sharing": "direct" } });
    let keeper = ctx.token_for("keeper").await;
    let session = McpTestSession::open(&ctx.addr, Some(&keeper)).await;
    let refused = session.call_tool("configure", set_sharing("open")).await;
    refusal_is_readable(&refused, "a domain policy refusal");
    assert!(refused.contains("only a manager of 'open'"), "{refused}");
    let open = std::fs::read_to_string(ctx.tmp.path().join("open/MANIFEST.md")).unwrap();
    assert!(
        !open.contains("sharing:"),
        "the refusal wrote nothing: {open}"
    );
    // A rule override passes the same gate as a policy key.
    let rule = session
        .call_tool(
            "configure",
            serde_json::json!({ "domain": "open", "set": { "rules.E007": "off" } }),
        )
        .await;
    refusal_is_readable(&rule, "a rule override refusal");
    assert!(rule.contains("only a manager of 'open'"), "{rule}");
    let yaml_path = ctx.tmp.path().join("open/.crystalline.yaml");
    assert!(!yaml_path.exists(), "the refused override wrote no file");
    // The gate comes before the file is read, so a caller who may not change
    // the domain learns nothing about it.
    std::fs::write(&yaml_path, "verify: [unclosed\n").unwrap();
    let rule = session
        .call_tool(
            "configure",
            serde_json::json!({ "domain": "open", "set": { "rules.E007": "off" } }),
        )
        .await;
    refusal_is_readable(&rule, "a rule override refusal over a broken file");
    assert!(
        rule.contains("only a manager of 'open'") && !rule.contains("does not parse"),
        "{rule}"
    );
    std::fs::remove_file(&yaml_path).unwrap();
    let owned = session.call_tool("configure", set_sharing("lab")).await;
    changed_ok(&owned);
    let lab = std::fs::read_to_string(ctx.tmp.path().join("lab/MANIFEST.md")).unwrap();
    assert!(lab.contains("\nsharing: direct\n"), "{lab}");

    let boss = ctx.token_for("boss").await;
    let admin = McpTestSession::open(&ctx.addr, Some(&boss)).await;
    let changed = admin.call_tool("configure", set_sharing("open")).await;
    changed_ok(&changed);
    let open = std::fs::read_to_string(ctx.tmp.path().join("open/MANIFEST.md")).unwrap();
    assert!(open.contains("\nsharing: direct\n"), "{open}");

    let looker = ctx.token_for("looker").await;
    let stranger = McpTestSession::open(&ctx.addr, Some(&looker)).await;
    let hidden = stranger
        .call_tool("configure", serde_json::json!({ "domain": "lab" }))
        .await;
    let hidden_set = stranger.call_tool("configure", set_sharing("lab")).await;
    let browsed = stranger
        .call_tool("browse_domain", serde_json::json!({ "domain": "lab" }))
        .await;
    let not_found = &payload_of(&browsed)["error"]["message"];
    assert!(not_found.is_string(), "{browsed}");
    assert_eq!(
        &payload_of(&hidden)["error"]["message"],
        not_found,
        "{hidden}"
    );
    assert_eq!(
        &payload_of(&hidden_set)["error"]["message"],
        not_found,
        "{hidden_set}"
    );
}

/// The open tier changes a shared domain's policies, as it edits its MANIFEST.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_open_tier_changes_domain_policies_where_it_edits() {
    let ctx = mcp_ctx(false).await;
    let session = McpTestSession::open(&ctx.addr, None).await;
    let changed = session
        .call_tool(
            "configure",
            serde_json::json!({ "domain": "open", "set": { "sharing": "direct", "rules.E007": "off" } }),
        )
        .await;
    changed_ok(&changed);
    let open = std::fs::read_to_string(ctx.tmp.path().join("open/MANIFEST.md")).unwrap();
    assert!(open.contains("\nsharing: direct\n"), "{open}");
    let yaml = std::fs::read_to_string(ctx.tmp.path().join("open/.crystalline.yaml")).unwrap();
    assert!(yaml.contains("E007: off"), "{yaml}");
}

/// **A team domain is unregistered locally and nothing of the team's is
/// touched.**
///
/// The kind whose description makes the loudest promise: the local folder stays
/// (so `files_kept` is true and the markdown is still there), the origin state
/// this instance keeps is left alone, and the GitHub repository is never
/// reached at all - nothing here resolves a provider, which is also what keeps
/// this test offline. The question says "team" rather than "file", because
/// re-adding the folder would register a plain local domain and drop the team
/// connection, and telling somebody that inside a destructive confirmation is
/// telling them the wrong recovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_team_domain_is_unregistered_and_its_repository_is_untouched() {
    let ctx = mcp_team_ctx().await;
    let note = ctx.path("lab", "lab-note.md");
    let before = std::fs::read_to_string(&note).unwrap();
    let origin_before = ctx
        .engine
        .domain_has_origin("lab")
        .expect("the fixture's lab carries an origin");
    assert!(origin_before, "the fixture must make this a team domain");

    let preview = ctx
        .engine
        .domain_remove_preview("lab", &crystalline_service::Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert_eq!(
        preview["kind"],
        serde_json::json!("team"),
        "a domain carrying an origin is its own kind: {preview}"
    );

    let owner = ctx.token_for("keeper").await;
    let session = McpTestSession::open(&ctx.addr, Some(&owner)).await;
    let removed = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "lab" }))
        .await;
    assert!(
        removed.contains("unregistered"),
        "the owner's removal lands:\n{removed}"
    );
    assert!(
        payload_of(&removed)["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("\"files_kept\":true"),
        "a team domain's files are kept:\n{removed}"
    );
    assert_eq!(
        std::fs::read_to_string(&note).unwrap(),
        before,
        "the local folder is left byte-identical: a removal deletes no file, and \
         a team domain's is the one somebody would re-connect from"
    );
    assert!(
        ctx.path("lab", "MANIFEST.md").exists(),
        "manifest included, so the folder is still a domain to re-connect"
    );
}

/// **A virtual domain holding engrams is not removed without `purge`, whichever
/// surface asks**, and the refusal names the flag.
///
/// The rule lives in the engine rather than in one handler, because this route
/// is reachable by a private domain's owner now, not only by an admin: a
/// virtual domain's engrams are the rows, so the confirmation cannot be left to
/// whichever client happens to be asking.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_virtual_domain_needs_purge_over_mcp_and_the_refusal_names_it() {
    let ctx = mcp_ctx(true).await;
    let boss = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&boss)).await;
    session
        .call_tool(
            "add_domain",
            serde_json::json!({ "domain": "mind", "virtual": true }),
        )
        .await;
    session
        .call_tool(
            "write_engram",
            serde_json::json!({ "domain": "mind", "title": "Only Copy", "content": "Nowhere else" }),
        )
        .await;

    let refused = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "mind" }))
        .await;
    assert!(
        refused.contains("purge"),
        "the refusal names the flag:\n{refused}"
    );
    refusal_is_readable(&refused, "a virtual domain's purge refusal");
    assert!(
        still_registered(&ctx, "mind").await,
        "and nothing was removed"
    );

    let removed = session
        .call_tool(
            "remove_domain",
            serde_json::json!({ "domain": "mind", "purge": true }),
        )
        .await;
    assert!(
        removed.contains("unregistered"),
        "with purge it lands:\n{removed}"
    );
    assert!(!still_registered(&ctx, "mind").await);
}

// --- OAuth access tokens at the same door --------------------------------
//
// With `auth.oauth` on, a hosted MCP client reaches this instance without a
// person pasting a token into it: it discovers the two well-known documents,
// registers, is consented to and from then on presents an access token this
// server minted. The gate is where that token is checked, and it is checked
// the way a personal MCP token is - one lookup, one identity, one refusal -
// with one addition the resource-server rules require: the token has to have
// been minted for the origin this request arrived at.

/// A registration and one live grant for `user`, bound to `resource`. The
/// registration's redirect uri is the address Claude's hosted surfaces use, so
/// the fixture looks like the client this exists for.
async fn oauth_grant_for(
    store: &AuthStore,
    user: &str,
    resource: &str,
) -> crystalline_service::rest::IssuedOauthGrant {
    let client = store
        .register_oauth_client(
            "a hosted client",
            None,
            &["https://claude.ai/api/mcp/auth_callback".to_string()],
        )
        .await
        .unwrap();
    store
        .issue_oauth_grant(user, &client.client_id, resource)
        .await
        .unwrap()
}

/// The origin an ordinary request to `addr` arrives at, which is what a grant
/// has to be minted for: loopback, so the scheme is plain `http`, and the port
/// is part of it because the `Host` header carries it.
fn origin_of(addr: &std::net::SocketAddr) -> String {
    format!("http://{addr}")
}

/// Wind a grant's access token past its expiry, through a second connection to
/// the same accounts database.
///
/// There is no API for it and there should not be: an hour is not a thing a
/// caller sets. The store's own suite does this the same way against its own
/// connection; here the daemon holds the file open, which is what the shared
/// WAL coordination this builder asks for is for.
async fn expire_access_token(path: &std::path::Path, grant: i64) {
    let name = path.to_string_lossy().to_string();
    let db = match turso::Builder::new_local(&name)
        .experimental_multiprocess_wal(true)
        .build()
        .await
    {
        Ok(db) => db,
        // Narrowed to the one error the store itself falls back on: any other
        // failure - a lock held by the daemon's own connection above all - must
        // surface here rather than be retried in a mode that cannot see the
        // daemon's writes.
        Err(err)
            if err
                .to_string()
                .contains("experimental multiprocess WAL is not supported") =>
        {
            turso::Builder::new_local(&name).build().await.unwrap()
        }
        Err(err) => panic!("cannot open the accounts database to age a grant: {err}"),
    };
    let conn = db.connect().unwrap();
    let touched = conn
        .execute(
            "UPDATE oauth_grant_token SET access_expires_at = 1
             WHERE grant_id = ?1 AND rotated_at IS NULL",
            vec![turso::Value::Integer(grant)],
        )
        .await
        .unwrap();
    // A write that reached no row would leave a live token where the caller
    // expects an expired one, and the refusal it then asserts would be proving
    // nothing.
    assert_eq!(touched, 1, "the grant to age must be there to age");
}

/// GET a path on the endpoint with `accept`, which is the whole of what
/// decides who answers an unknown path: the UI's SPA rung claims `text/html`
/// and the transport is behind everything else.
async fn get_with_accept(
    addr: &std::net::SocketAddr,
    path: &str,
    accept: Option<&str>,
) -> reqwest::Response {
    let mut request = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{addr}{path}"));
    if let Some(accept) = accept {
        request = request.header("accept", accept);
    }
    request.send().await.unwrap()
}

/// **An OAuth access token opens a session as the account that consented**,
/// and the session belongs to that account rather than to the credential kind.
///
/// The last part is the whole reason the binding is stated in terms of the
/// account: ada's browser consented once and her harness holds an OAuth token,
/// but ada is still ada, so her personal MCP token continues the session her
/// OAuth token opened. Bob's perfectly good token does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oauth_access_token_opens_a_session_as_its_account() {
    let (addr, _guard, store) = serve_with_oauth().await;
    let (ada_mcp, bob_mcp) = two_agents(&store).await;
    let grant = oauth_grant_for(&store, "ada", &origin_of(&addr)).await;

    let handshake = post_initialize_with_token(&addr, Some(&grant.access_token)).await;
    assert_eq!(handshake.status(), 200, "an OAuth token opens a session");
    let session = minted_session(&handshake);
    drop(handshake);

    let continued = post_on_session(&addr, &session, &grant.access_token).await;
    assert!(
        continued.status().is_success(),
        "and goes on using it: {}",
        continued.status()
    );
    drop(continued);

    let same_account = post_on_session(&addr, &session, &ada_mcp).await;
    assert!(
        same_account.status().is_success(),
        "the binding is on the account, not on which credential opened it: {}",
        same_account.status()
    );
    drop(same_account);

    let other_account = post_on_session(&addr, &session, &bob_mcp).await;
    assert_eq!(
        other_account.status(),
        403,
        "and it is still a binding: another account may not borrow the session"
    );
}

/// **Every refused OAuth presentation gets the identical refusal**, the same
/// property the personal tokens have and for the same reason: a refusal that
/// told an unknown token from a wrong-audience one would say whether a stolen
/// credential was minted here.
///
/// The audience case is the one this wave adds. A token minted for another
/// deployment of this server is a live, unexpired, unrevoked credential of a
/// real account - and it is refused here in the bytes an invented one gets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_revoked_or_foreign_audience_oauth_token_gets_the_identical_refusal() {
    let (addr, guard, store) = serve_with_oauth().await;
    let origin = origin_of(&addr);
    for (name, display) in [("ada", "Ada"), ("bob", "Bob")] {
        store
            .add_user(name, display, None, Role::Editor, "pw12345678")
            .await
            .unwrap();
    }

    // Every case below is refused by its OWN property, one at a time, on a live
    // account: ada stays enabled throughout, and the disabled case is bob's, so
    // nothing here can be refused by a second reason it happens to also carry.
    // The audience check in particular is the one new rule in this task, and a
    // disabled account would refuse its token whatever the audience said.
    //
    // Minted for another deployment: live, unexpired, unrevoked, ada's own.
    let foreign = oauth_grant_for(&store, "ada", "https://knowledge.example").await;
    // Revoked after the fact, the way a person revokes a connected client.
    let revoked = oauth_grant_for(&store, "ada", &origin).await;
    assert!(store.revoke_oauth_grant("ada", revoked.id).await.unwrap());
    // Past its hour, and nothing else.
    let expired = oauth_grant_for(&store, "ada", &origin).await;
    expire_access_token(&guard.path().join("web-auth.db"), expired.id).await;
    // A live grant of a live account, for this very origin, whose account is
    // then disabled: the only thing wrong with it.
    let disabled = oauth_grant_for(&store, "bob", &origin).await;
    store.set_disabled("bob", true).await.unwrap();

    // A token with nothing wrong with it at all, proving the instance is
    // serving and that every refusal below is the presentation rather than the
    // state of the server.
    let live = oauth_grant_for(&store, "ada", &origin).await;
    let ok = post_initialize_with_token(&addr, Some(&live.access_token)).await;
    assert_eq!(
        ok.status(),
        200,
        "ada is live and this origin is the audience"
    );
    drop(ok);

    let baseline = post_initialize(&addr, None).await;
    assert_eq!(baseline.status(), 401);
    let challenge = baseline.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .to_string();
    let baseline = baseline.text().await.unwrap();

    let presentations = [
        (
            "a foreign audience",
            format!("Bearer {}", foreign.access_token),
        ),
        (
            "a revoked grant",
            format!("Bearer {}", revoked.access_token),
        ),
        (
            "an expired access token",
            format!("Bearer {}", expired.access_token),
        ),
        (
            "a disabled account",
            format!("Bearer {}", disabled.access_token),
        ),
        (
            "an access token nothing ever issued",
            format!("Bearer coa_{}", "0".repeat(64)),
        ),
        // The reverse of the prefix routing: an MCP token's shape carrying
        // something no MCP token ever was.
        (
            "an MCP token nothing ever issued",
            format!("Bearer cmt_{}", "0".repeat(64)),
        ),
    ];
    for (what, presentation) in presentations {
        let resp = post_initialize(&addr, Some(&presentation)).await;
        assert_eq!(resp.status(), 401, "{what} must be refused");
        assert_eq!(
            resp.headers()["www-authenticate"].to_str().unwrap(),
            challenge,
            "{what} gets the same challenge as a bare request"
        );
        assert_eq!(
            resp.text().await.unwrap(),
            baseline,
            "{what} must be byte-identical to the no-header refusal"
        );
    }

    // Ada's own token is still good after all of that, so no refusal above was
    // the instance having stopped serving anybody.
    let still = post_initialize_with_token(&addr, Some(&live.access_token)).await;
    assert_eq!(still.status(), 200);
    drop(still);

    // And re-enabling hands bob's connection back, so the disabled refusal was
    // not the grant being quietly destroyed.
    store.set_disabled("bob", false).await.unwrap();
    let back = post_initialize_with_token(&addr, Some(&disabled.access_token)).await;
    assert_eq!(back.status(), 200);
}

/// **With `auth.oauth` on the refusal points at the protected-resource
/// document**, which is how a hosted client discovers there is an
/// authorization server to talk to at all; with it off the challenge is the
/// bare `Bearer` it always was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_oauth_on_the_refusal_points_at_the_resource_metadata() {
    let (addr, _guard, _store) = serve_with_oauth().await;
    let refused = post_initialize(&addr, None).await;
    assert_eq!(refused.status(), 401);
    assert_eq!(
        refused.headers()["www-authenticate"].to_str().unwrap(),
        format!("Bearer resource_metadata=\"http://{addr}/.well-known/oauth-protected-resource\""),
        "the challenge names the document on this origin"
    );
    let body: serde_json::Value = refused.json().await.unwrap();
    let text = body["error"].as_str().unwrap();
    assert!(
        text.contains("Agent access"),
        "the token remedy is still taught: {text}"
    );
    assert!(
        text.contains("OAuth"),
        "and so is the one this wave adds: {text}"
    );

    let (addr, _guard, _store) = serve_with_mcp_auth(true).await;
    let refused = post_initialize(&addr, None).await;
    assert_eq!(refused.status(), 401);
    assert_eq!(
        refused.headers()["www-authenticate"],
        "Bearer",
        "with OAuth off nothing points at metadata that is not served"
    );
    let body: serde_json::Value = refused.json().await.unwrap();
    assert!(
        !body["error"].as_str().unwrap().contains("OAuth"),
        "and the teaching text does not offer a door that is closed"
    );
}

/// **At the root the challenge spells the origin as the request did**, as in
/// 0.23.0: a host in mixed case and a default port stay as they arrived, so
/// the pointer names the address the document is read at and agrees with the
/// `resource` that document publishes for the same request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_the_root_the_challenge_keeps_the_host_as_the_request_spelled_it() {
    let (addr, _guard, _store) = serve_with_oauth().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for host in ["Knowledge.Example", "kb.example:443"] {
        let refused = client
            .post(format!("http://{addr}/"))
            .header("host", host)
            .header("x-forwarded-proto", "https")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(initialize_body())
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), 401, "{host}");
        let challenge = refused.headers()["www-authenticate"]
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(
            challenge,
            format!(
                "Bearer resource_metadata=\"https://{host}/.well-known/oauth-protected-resource\""
            ),
            "the 0.23.0 spelling for {host}"
        );
        let document: serde_json::Value = client
            .get(format!(
                "http://{addr}/.well-known/oauth-protected-resource"
            ))
            .header("host", host)
            .header("x-forwarded-proto", "https")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let resource = document["resource"].as_str().unwrap();
        assert_eq!(
            challenge,
            format!("Bearer resource_metadata=\"{resource}/.well-known/oauth-protected-resource\""),
            "the pointer and the document agree for {host}"
        );
    }
}

/// **A followed `auth.oauth` answers the same challenge an explicit one does.**
///
/// The configuration `docs/deployment.md` recommends for a shared instance is
/// `auth.mcp` on and nothing else, which leaves `auth.oauth` unset and derives
/// it on. So the challenge that instance sends is the OAuth one, not the bare
/// `Bearer` the token tier answers with, and the docs say so on the `auth.mcp`
/// row as well as in the OAuth section.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_derived_oauth_value_answers_the_oauth_challenge() {
    let (addr, _guard, _store) = serve_with_derived_oauth().await;
    let refused = post_initialize(&addr, None).await;
    assert_eq!(refused.status(), 401);
    assert_eq!(
        refused.headers()["www-authenticate"].to_str().unwrap(),
        format!("Bearer resource_metadata=\"http://{addr}/.well-known/oauth-protected-resource\""),
        "a derived value arms the same challenge an explicit true does"
    );
    drop(refused);

    // And the document that challenge names is served, so the derivation
    // reaches the well-known routes and the gate alike rather than one of
    // them: a client told to read metadata that answers 404 is worse off than
    // one that was never told about it.
    let resource = get_with_accept(&addr, "/.well-known/oauth-protected-resource", None).await;
    assert_eq!(resource.status(), 200);
}

/// **An OAuth access token is refused while `auth.oauth` is off**, and the
/// personal token beside it still works.
///
/// The store can hold a grant whatever the setting says - the setting is read
/// when the HTTP surface starts, and turning OAuth off must stop the tokens it
/// issued from resolving without anybody having to sweep the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oauth_token_is_refused_while_oauth_is_off() {
    let (addr, _guard, store) = serve_with_mcp_auth(true).await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let grant = oauth_grant_for(&store, "ada", &origin_of(&addr)).await;
    let mcp = store.issue_mcp_token("ada", "agent").await.unwrap().token;

    let refused = post_initialize_with_token(&addr, Some(&grant.access_token)).await;
    assert_eq!(
        refused.status(),
        401,
        "a coa_ token is not a credential on an instance that serves no OAuth"
    );
    assert_eq!(refused.headers()["www-authenticate"], "Bearer");
    drop(refused);

    let ok = post_initialize_with_token(&addr, Some(&mcp)).await;
    assert_eq!(ok.status(), 200, "and the personal token is untouched");
}

/// **Both well-known documents name this origin, and neither exists while
/// `auth.oauth` is off.**
///
/// The 404 is asserted for a browser's `Accept` as well as an API client's,
/// because those are answered by different rungs of the router: with the paths
/// declared unconditionally neither the SPA shell nor the MCP gate can claim
/// them, and "there is no OAuth here" is one answer whoever asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_well_known_documents_name_this_origin_and_vanish_when_off() {
    let (addr, _guard, _store) = serve_with_oauth().await;
    let origin = origin_of(&addr);

    let resource = get_with_accept(&addr, "/.well-known/oauth-protected-resource", None).await;
    assert_eq!(resource.status(), 200);
    let resource: serde_json::Value = resource.json().await.unwrap();
    assert_eq!(
        resource,
        serde_json::json!({
            "resource": origin,
            "authorization_servers": [origin],
            "bearer_methods_supported": ["header"],
            "resource_name": "Crystalline",
        }),
        "the protected-resource document is exactly these four members"
    );

    let server = get_with_accept(&addr, "/.well-known/oauth-authorization-server", None).await;
    assert_eq!(server.status(), 200);
    let server: serde_json::Value = server.json().await.unwrap();
    assert_eq!(
        server,
        serde_json::json!({
            "issuer": origin,
            // The three endpoints live under the API mount, so the document
            // has to spell that prefix: a client sent to the origin root would
            // land on the MCP transport.
            "authorization_endpoint": format!("{origin}/api/v1/oauth/authorize"),
            "token_endpoint": format!("{origin}/api/v1/oauth/token"),
            "registration_endpoint": format!("{origin}/api/v1/oauth/register"),
            "revocation_endpoint": format!("{origin}/api/v1/oauth/revoke"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "authorization_response_iss_parameter_supported": true,
        }),
        "the authorization-server document is exactly these members"
    );

    let (addr, _guard, _store) = serve_with_mcp_auth(true).await;
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-authorization-server",
    ] {
        for accept in [None, Some("application/json"), Some("text/html")] {
            let resp = get_with_accept(&addr, path, accept).await;
            assert_eq!(
                resp.status(),
                404,
                "{path} must not exist with auth.oauth off, whatever {accept:?} asks for"
            );
        }
    }
}

/// **The `auth.oidc.redirect_uri` override names the resource**, in both
/// documents and in the audience the gate checks.
///
/// That key is the one place an operator behind a Host-rewriting proxy has
/// already written this instance's public address, so a deployment whose `Host`
/// arrives as the upstream's `127.0.0.1:port` still publishes - and mints
/// tokens for - the address a person types into their client.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_configured_public_address_is_the_resource_a_token_is_minted_for() {
    let (addr, _guard, store) = serve_with(
        true,
        false,
        Some(true),
        Some("https://knowledge.example/api/v1/auth/oidc/callback"),
    )
    .await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();

    let resource = get_with_accept(&addr, "/.well-known/oauth-protected-resource", None).await;
    let resource: serde_json::Value = resource.json().await.unwrap();
    assert_eq!(resource["resource"], "https://knowledge.example");
    assert_eq!(
        resource["authorization_servers"],
        serde_json::json!(["https://knowledge.example"])
    );
    let server = get_with_accept(&addr, "/.well-known/oauth-authorization-server", None).await;
    let server: serde_json::Value = server.json().await.unwrap();
    assert_eq!(server["issuer"], "https://knowledge.example");
    assert_eq!(
        server["authorization_endpoint"],
        "https://knowledge.example/api/v1/oauth/authorize"
    );

    // The challenge follows the same rule, so a client reads the metadata off
    // the public address rather than off the upstream's.
    let refused = post_initialize(&addr, None).await;
    assert_eq!(
        refused.headers()["www-authenticate"].to_str().unwrap(),
        "Bearer resource_metadata=\"https://knowledge.example/.well-known/oauth-protected-resource\""
    );
    drop(refused);

    // And the audience is that address: a token minted for the address the
    // request literally arrived at is refused, one minted for the configured
    // origin is served, and one trailing slash is not a different resource.
    let derived = oauth_grant_for(&store, "ada", &origin_of(&addr)).await;
    let refused = post_initialize_with_token(&addr, Some(&derived.access_token)).await;
    assert_eq!(refused.status(), 401, "the Host is not the audience here");
    drop(refused);

    let configured = oauth_grant_for(&store, "ada", "https://knowledge.example/").await;
    let ok = post_initialize_with_token(&addr, Some(&configured.access_token)).await;
    assert_eq!(ok.status(), 200, "and the configured origin is");
}

/// **A write by an OAuth-authenticated agent records the account that
/// consented**, in the same `<client>-for-<account>` shape a personal token
/// produces.
///
/// The composition is not told which credential opened the session: both arms
/// of the gate resolve to one `McpIdentity`, which is what makes the provenance
/// on disk mean "this person's agent wrote it" whichever way the person
/// connected their harness.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oauth_authenticated_agents_write_records_the_account_it_acts_for() {
    let (addr, guard, store) = serve_with_oauth().await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    // `raw_post` sends `Host: 127.0.0.1` with no port, which is the origin this
    // conversation arrives at and therefore the audience its token needs.
    let grant = oauth_grant_for(&store, "ada", "http://127.0.0.1").await;

    let session = McpTestSession::open(&addr, Some(&grant.access_token)).await;
    let answer = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "Oauth Trace",
                "content": "- [fact] traced",
            }),
        )
        .await;
    assert!(
        answer.contains("\"result\""),
        "the write must be served, not refused:\n{answer}"
    );

    let written = std::fs::read_to_string(guard.path().join("eng").join("oauth-trace.md")).unwrap();
    assert!(
        written.contains("for-ada"),
        "generated.by names the account that consented: {written}"
    );
    assert!(
        written.contains("mcp-auth-test"),
        "and still names the client that asked: {written}"
    );
}

// --- the nudges a write receipt carries ---------------------------------------
//
// The Stop hook gives a person two asks at the end of a session: share what the
// team has not seen, and run the maintenance sweep when it is due. An agent over
// MCP never meets a Stop hook, so the same asks ride along on its write
// receipts - once per cooldown per identity, so two agents on one daemon each
// keep their own clock.
//
// The maintenance ask is armed here the way a person's write through Fluid arms
// it, by putting a domain on the backlog in the file the daemon and the hook
// share. Under test that file lives in the engine's own temporary state
// directory, so nothing here reaches the developer's machine.

/// Put `eng` on the maintenance backlog, which is the pending arm of the
/// maintenance ask: a human wrote to a domain and no sweep has looked at it.
fn arm_the_maintenance_ask(root: &std::path::Path) {
    let path = root.join("state").join("hooks").join("maintenance.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::json!({
            "v": 1,
            "pending_domains": ["eng"],
            "pending_since": "2026-09-01T09:00:00Z",
        })
        .to_string(),
    )
    .unwrap();
}

/// How many nudge lines a response carries. The prefix is what marks the
/// knowledge base's own voice inside a receipt, and at most one ever appears.
fn nudge_lines(raw: &str) -> usize {
    raw.matches(crystalline_service::nudge::MCP_NUDGE_PREFIX)
        .count()
}

/// Ada's first write carries the ask; her second, inside the cooldown, does
/// not. One line, never two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adas_write_carries_one_trailer_and_her_next_is_throttled() {
    let (addr, guard, store) = serve_with_mcp_auth(true).await;
    arm_the_maintenance_ask(guard.path());
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let token = store.issue_mcp_token("ada", "t").await.unwrap().token;
    let session = McpTestSession::open(&addr, Some(&token)).await;

    let first = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "First Capture",
                "content": "- [fact] one",
            }),
        )
        .await;
    assert!(
        first.contains(crystalline_service::nudge::MCP_EVOLVE_NUDGE),
        "the maintenance ask rides along on the receipt:\n{first}"
    );
    assert_eq!(
        nudge_lines(&first),
        1,
        "one ask per receipt and never two:\n{first}"
    );
    // The separator is part of the contract, not a detail of the formatting: a
    // caller that re-parses a receipt cuts at this rule, so it is pinned here
    // rather than left to the first client that notices it moved. Escaped
    // exactly as the JSON-RPC frame carries it.
    assert!(
        first.contains("\\n\\n---\\n[crystalline] "),
        "the ask follows the payload after a rule on its own line:\n{first}"
    );

    let second = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "Second Capture",
                "content": "- [fact] two",
            }),
        )
        .await;
    assert_eq!(
        nudge_lines(&second),
        0,
        "the same ask inside the cooldown is silent:\n{second}"
    );
}

/// Bob has his own clock: ada's ask does not spend his quiet hours.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bobs_cadence_is_independent_of_adas() {
    let (addr, guard, store) = serve_with_mcp_auth(true).await;
    arm_the_maintenance_ask(guard.path());
    let (ada, bob) = two_agents(&store).await;

    let hers = McpTestSession::open(&addr, Some(&ada)).await;
    let answer = hers
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "Ada Capture",
                "content": "- [fact] ada wrote this",
            }),
        )
        .await;
    assert_eq!(nudge_lines(&answer), 1, "ada is asked once:\n{answer}");

    let his = McpTestSession::open(&addr, Some(&bob)).await;
    let answer = his
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "Bob Capture",
                "content": "- [fact] bob wrote this",
            }),
        )
        .await;
    assert!(
        answer.contains(crystalline_service::nudge::MCP_EVOLVE_NUDGE),
        "and so is bob, on his own clock:\n{answer}"
    );
}

/// A read never carries an ask. The trailer belongs to the write verbs, and a
/// search that met one would neither have earned it nor been able to act on it
/// - and it must not spend the cadence the next write is owed either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_result_never_carries_a_trailer() {
    let (addr, guard, store) = serve_with_mcp_auth(true).await;
    arm_the_maintenance_ask(guard.path());
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let token = store.issue_mcp_token("ada", "t").await.unwrap().token;
    let session = McpTestSession::open(&addr, Some(&token)).await;

    let found = session
        .call_tool("search_engrams", serde_json::json!({ "query": "anything" }))
        .await;
    assert_eq!(
        nudge_lines(&found),
        0,
        "a search result carries no ask:\n{found}"
    );

    let written = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "After The Search",
                "content": "- [fact] still owed",
            }),
        )
        .await;
    assert_eq!(
        nudge_lines(&written),
        1,
        "and the search did not spend what the next write was owed:\n{written}"
    );
}

/// Every write verb carries it, split included: the trailer is attached after
/// the receipt each verb builds for itself, not inside one of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_split_receipt_carries_the_trailer_too() {
    let (addr, guard, store) = serve_with_mcp_auth(true).await;
    arm_the_maintenance_ask(guard.path());
    let (ada, bob) = two_agents(&store).await;

    // Ada writes the bundle, which spends her own cadence and nobody else's.
    let hers = McpTestSession::open(&addr, Some(&ada)).await;
    let seeded = hers
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "Coolant Bundle",
                "content": "- [fact] the loop purges before a mix swap\n- [fact] the pump is rated for 12 bar\n- [fact] the mix is checked weekly\n\n## Extra\n\nThe purge log lives in the ops binder.\n",
            }),
        )
        .await;
    assert!(
        seeded.contains("\"result\""),
        "the bundle must be written:\n{seeded}"
    );

    let his = McpTestSession::open(&addr, Some(&bob)).await;
    let split = his
        .call_tool(
            "split_engram",
            serde_json::json!({
                "domain": "eng",
                "identifier": "coolant-bundle",
                "title": "Purge Log",
                "sections": ["## Extra"],
            }),
        )
        .await;
    assert!(
        split.contains("purge-log"),
        "the split must be served, not refused:\n{split}"
    );
    assert!(
        split.contains(crystalline_service::nudge::MCP_EVOLVE_NUDGE),
        "a split receipt carries the ask like every other write:\n{split}"
    );
}

/// Nothing due, nothing said: an install with no backlog, no sweep overdue and
/// no team domain owing anything meets a bare receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_due_means_no_trailer() {
    let (addr, _guard, store) = serve_with_mcp_auth(true).await;
    store
        .add_user("ada", "Ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let token = store.issue_mcp_token("ada", "t").await.unwrap().token;
    let session = McpTestSession::open(&addr, Some(&token)).await;

    let answer = session
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": "Quiet Capture",
                "content": "- [fact] nothing is owed",
            }),
        )
        .await;
    assert!(
        answer.contains("\"result\""),
        "the write must be served:\n{answer}"
    );
    assert_eq!(
        nudge_lines(&answer),
        0,
        "with nothing due the receipt says nothing:\n{answer}"
    );
}

const OFF_LIST_OPEN_OUT: &str = "'open' is not on the write list of 'out'; an instance admin changes it with crystalline users writes";

fn listed(entries: &[&str]) -> Vec<String> {
    entries.iter().map(|e| e.to_string()).collect()
}

/// An editor with a write list writes the domain the list names and is
/// refused everywhere else with the list's sentence; it still reads there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_editor_with_a_write_list_writes_its_own_domain_and_nowhere_else() {
    let ctx = mcp_ctx(true).await;
    ctx.store
        .set_write_list("out", &listed(&["second"]))
        .await
        .unwrap();
    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let written = session
        .call_tool(
            "write_engram",
            serde_json::json!({ "domain": "second", "title": "Mine", "content": "- [fact] yes" }),
        )
        .await;
    assert!(written.contains("mine"), "{written}");
    assert!(ctx.path("second", "mine.md").exists());

    let refused = session
        .call_tool(
            "write_engram",
            serde_json::json!({ "domain": "open", "title": "Theirs", "content": "x" }),
        )
        .await;
    assert!(refused.contains(OFF_LIST_OPEN_OUT), "{refused}");
    assert!(!ctx.path("open", "theirs.md").exists());
    for (tool, args) in [
        (
            "edit_engram",
            serde_json::json!({ "domain": "open", "identifier": "open-note", "operation": "append", "content": "x" }),
        ),
        (
            "delete_engram",
            serde_json::json!({ "domain": "open", "identifier": "open-note" }),
        ),
        (
            "move_engram",
            serde_json::json!({ "domain": "second", "identifier": "mine", "destination": "mine.md", "destination_domain": "open" }),
        ),
    ] {
        let refused = session.call_tool(tool, args).await;
        assert!(refused.contains(OFF_LIST_OPEN_OUT), "{tool}: {refused}");
    }
    let read = session
        .call_tool(
            "read_engram",
            serde_json::json!({ "identifier": "open-note", "domain": "open" }),
        )
        .await;
    assert!(read.contains("Open Note"), "reads are unchanged: {read}");
}

/// The bytes of every file under `dir`, so "nothing moved" is a byte claim.
fn folder_bytes(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = walkdir::WalkDir::new(dir)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            (
                e.path().strip_prefix(dir).unwrap().display().to_string(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    out.sort();
    out
}

/// An account whose write list names only `second` cannot move an engram
/// into `open` nor out of it: both directions are refused with the list's
/// sentence before anything is written, and both folders stay byte-identical.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_between_a_listed_and_an_unlisted_domain_moves_nothing() {
    let ctx = mcp_ctx(true).await;
    // An admin with no list puts an engram in `second`, so both ends hold one.
    let boss = ctx.token_for("boss").await;
    let admin = McpTestSession::open(&ctx.addr, Some(&boss)).await;
    let written = admin
        .call_tool(
            "write_engram",
            serde_json::json!({ "domain": "second", "title": "Mine", "content": "- [fact] yes" }),
        )
        .await;
    assert!(written.contains("mine"), "{written}");
    ctx.store
        .set_write_list("out", &listed(&["second"]))
        .await
        .unwrap();
    let open_dir = ctx
        .path("open", "MANIFEST.md")
        .parent()
        .unwrap()
        .to_path_buf();
    let second_dir = ctx
        .path("second", "MANIFEST.md")
        .parent()
        .unwrap()
        .to_path_buf();
    let open_before = folder_bytes(&open_dir);
    let second_before = folder_bytes(&second_dir);

    let token = ctx.token_for("out").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    for (from, identifier, to) in [("second", "mine", "open"), ("open", "open-note", "second")] {
        let refused = session
            .call_tool(
                "move_engram",
                serde_json::json!({
                    "domain": from,
                    "identifier": identifier,
                    "destination": "moved.md",
                    "destination_domain": to,
                }),
            )
            .await;
        assert!(
            refused.contains(OFF_LIST_OPEN_OUT),
            "{from} -> {to}: {refused}"
        );
        assert_eq!(folder_bytes(&open_dir), open_before, "{from} -> {to}: open");
        assert_eq!(
            folder_bytes(&second_dir),
            second_before,
            "{from} -> {to}: second"
        );
    }
}

/// A viewer with a list keeps today's sentence: its role is the reason, and
/// the list would not change the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewer_with_a_write_list_keeps_the_viewer_sentence() {
    let ctx = mcp_ctx(true).await;
    ctx.store
        .set_write_list("looker", &listed(&["second"]))
        .await
        .unwrap();
    let token = ctx.token_for("looker").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let refused = session
        .call_tool(
            "write_engram",
            serde_json::json!({ "domain": "open", "title": "Nope", "content": "x" }),
        )
        .await;
    assert!(
        refused.contains(
            "your access to 'open' is viewer, and editor access is required to change it"
        ),
        "{refused}"
    );
    assert!(!refused.contains("write list"), "{refused}");
}

/// An admin off its list cannot change the domain's policies through
/// configure: the owner gate reads the capped right and names the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_off_its_write_list_cannot_configure_the_domain() {
    let ctx = mcp_ctx(true).await;
    ctx.store
        .set_write_list("boss", &listed(&["second"]))
        .await
        .unwrap();
    let before = std::fs::read_to_string(ctx.path("open", "MANIFEST.md")).unwrap();
    let token = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let refused = session
        .call_tool(
            "configure",
            serde_json::json!({ "domain": "open", "set": { "sharing": "direct" } }),
        )
        .await;
    assert!(
        refused.contains(
            "'open' is not on the write list of 'boss'; an instance admin changes it with crystalline users writes"
        ),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(ctx.path("open", "MANIFEST.md")).unwrap(),
        before,
        "nothing was written"
    );
    let removed = session
        .call_tool("remove_domain", serde_json::json!({ "domain": "open" }))
        .await;
    assert!(
        removed.contains("not on the write list of 'boss'"),
        "{removed}"
    );
    // An instance editor off its list on a shared domain keeps the owner
    // sentence: the list is not why it may not change the policy.
    ctx.store
        .set_write_list("out", &listed(&["second"]))
        .await
        .unwrap();
    let out_token = ctx.token_for("out").await;
    let out = McpTestSession::open(&ctx.addr, Some(&out_token)).await;
    let owner_rule = out
        .call_tool(
            "configure",
            serde_json::json!({ "domain": "open", "set": { "sharing": "direct" } }),
        )
        .await;
    assert!(
        owner_rule.contains(
            "only a manager of 'open', its owner or an instance admin may change `sharing`"
        ),
        "{owner_rule}"
    );
    assert!(!owner_rule.contains("write list"), "{owner_rule}");
    // A private domain's owner who is an instance editor, off its list, is
    // told the list is the reason.
    ctx.store
        .set_write_list("keeper", &listed(&["x"]))
        .await
        .unwrap();
    let keeper_token = ctx.token_for("keeper").await;
    let keeper = McpTestSession::open(&ctx.addr, Some(&keeper_token)).await;
    let listed_out = keeper
        .call_tool(
            "configure",
            serde_json::json!({ "domain": "lab", "set": { "sharing": "direct" } }),
        )
        .await;
    assert!(
        listed_out.contains("'lab' is not on the write list of 'keeper'"),
        "{listed_out}"
    );
    // On the domain its list names it is still the admin.
    let set = session
        .call_tool(
            "configure",
            serde_json::json!({ "domain": "second", "set": { "sharing": "direct" } }),
        )
        .await;
    assert!(!set.contains("write list"), "{set}");
}

/// A manager of a private domain manages it whatever their instance role:
/// an instance viewer who manages `lab` switches its Reflection on over MCP
/// `configure`, as REST lets them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_viewer_who_manages_a_domain_configures_it_over_mcp() {
    let ctx = mcp_ctx(true).await;
    ctx.add_member(
        "lab",
        "looker",
        crystalline_service::rest::MemberLevel::Manager,
    )
    .await;
    let token = ctx.token_for("looker").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let set = session
        .call_tool(
            "configure",
            serde_json::json!({ "domain": "lab", "set": { "reflection": "on" } }),
        )
        .await;
    tool_receipt(&set);
    assert!(
        std::fs::read_to_string(ctx.path("lab", "MANIFEST.md"))
            .unwrap()
            .contains("reflection: on\n"),
        "{set}"
    );
}

/// The same manager edits the MANIFEST over MCP, its routing and a policy
/// key, through `edit_engram`. An instance viewer
/// who is only an editor member of `lab` is still refused with the viewer
/// sentence, and neither touches any other engram of the domain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_viewer_who_manages_a_domain_edits_its_manifest_over_mcp() {
    use crystalline_service::rest::MemberLevel;
    let ctx = mcp_ctx(true).await;
    ctx.store
        .add_user("vmem", "vmem", None, Role::Viewer, "pw12345678")
        .await
        .unwrap();
    ctx.add_member("lab", "looker", MemberLevel::Manager).await;
    ctx.add_member("lab", "vmem", MemberLevel::Editor).await;
    let manager = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("looker").await)).await;
    let edited = manager
        .call_tool(
            "edit_engram",
            serde_json::json!({
                "domain": "lab",
                "identifier": "manifest",
                "operation": "append",
                "content": "\n- Route here for bench notes too\n",
            }),
        )
        .await;
    tool_receipt(&edited);
    let path = ctx.path("lab", "MANIFEST.md");
    let manifest = std::fs::read_to_string(&path).unwrap();
    assert!(manifest.contains("bench notes too"), "{edited}");
    let rewritten = manager
        .call_tool(
            "edit_engram",
            serde_json::json!({
                "domain": "lab",
                "identifier": "manifest",
                "operation": "find_replace",
                "find_text": "status: stable\n",
                "content": "status: stable\nsharing: direct\n",
            }),
        )
        .await;
    tool_receipt(&rewritten);
    let manifest = std::fs::read_to_string(&path).unwrap();
    assert!(manifest.contains("sharing: direct\n"), "{rewritten}");
    // A manager of `lab` is no editor of anything else in it over MCP
    // beyond what it was: the MANIFEST is the manager's file.
    let note = manager
        .call_tool(
            "edit_engram",
            serde_json::json!({
                "domain": "lab",
                "identifier": "lab-note",
                "operation": "append",
                "content": "x",
            }),
        )
        .await;
    assert_eq!(
        tool_refusal(&note),
        "your access to 'lab' is viewer, and editor access is required to change it"
    );

    let member = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("vmem").await)).await;
    let refused = member
        .call_tool(
            "edit_engram",
            serde_json::json!({
                "domain": "lab",
                "identifier": "manifest",
                "operation": "append",
                "content": "\n- An editor member's line\n",
            }),
        )
        .await;
    assert!(
        refused
            .contains("your access to 'lab' is viewer, and editor access is required to change it"),
        "{refused}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), manifest);
}

impl VisibilityCtx {
    /// A virtual domain `scratch`, private under `keeper`, whose MANIFEST
    /// declares `sharing: direct`, so removing it resets a policy. `looker`
    /// (instance viewer) manages it, `vmem` (instance viewer) is an editor
    /// member and `mem` (instance editor) a viewer member.
    async fn virtual_scratch(&self) {
        use crystalline_service::rest::MemberLevel;
        self.engine.domain_add_virtual("scratch").await.unwrap();
        self.store
            .set_domain_visibility("scratch", true, "keeper")
            .await
            .unwrap();
        self.store
            .add_user("vmem", "vmem", None, Role::Viewer, "pw12345678")
            .await
            .unwrap();
        self.add_member("scratch", "looker", MemberLevel::Manager)
            .await;
        self.add_member("scratch", "vmem", MemberLevel::Editor)
            .await;
        self.add_member("scratch", "mem", MemberLevel::Viewer).await;
        self.engine
            .write_engram_as(
                &scratch_manifest("- Route here for scratch work"),
                None,
                &crystalline_service::Scope::Unrestricted,
            )
            .await
            .expect("the machine owner writes the MANIFEST");
    }

    async fn scratch_manifest_text(&self) -> String {
        self.engine.manifest_markdown("scratch").await.unwrap()
    }
}

/// A capture of `scratch`'s MANIFEST with `routing` as its When to Use
/// bullet and `sharing: direct`.
fn scratch_manifest(routing: &str) -> crystalline_service::params::WriteParams {
    crystalline_service::params::WriteParams {
        path: None,
        base64: None,
        domain: "scratch".into(),
        title: "MANIFEST".into(),
        content: Some(format!("## Scope\n\n- x\n\n## When to Use\n\n{routing}\n")),
        folder: None,
        engram_type: Some("manifest".into()),
        tags: vec!["manifest".into()],
        status: None,
        metadata: Some(serde_json::json!({ "sharing": "direct" })),
        overwrite: true,
        model: None,
        share_link: None,
        expected_checksum: None,
    }
}

const SCRATCH_VIEWER: &str =
    "your access to 'scratch' is viewer, and editor access is required to change it";

/// The result of one MCP tool call out of its event-stream answer.
fn tool_result(raw: &str) -> serde_json::Value {
    let data = raw
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap_or_else(|| panic!("no data line: {raw}"));
    let answer: serde_json::Value = serde_json::from_str(data).unwrap();
    answer["result"].clone()
}

/// The receipt a successful tool call answered, its first text block read
/// as JSON. Panics on a refusal or a protocol error.
fn tool_receipt(raw: &str) -> serde_json::Value {
    let result = tool_result(raw);
    assert_ne!(result["isError"], true, "{raw}");
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text block: {raw}"));
    serde_json::from_str(text).unwrap()
}

/// The sentence a refused tool call answered, exactly.
fn tool_refusal(raw: &str) -> String {
    let result = tool_result(raw);
    assert_eq!(result["isError"], true, "{raw}");
    result["content"][0]["text"].as_str().unwrap().to_string()
}

/// The verbs hold a write the manager fallback admitted to the MANIFEST
/// they resolve themselves, whatever the gate saw: an edit, a save, a
/// delete and an overwriting capture that resolve to `lab-note` are refused
/// inside `manager_write::admitted`, and the note stays as it was. The same
/// edit of the MANIFEST passes. This is the check a title changed between
/// the gate and the verb meets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_the_manager_fallback_admitted_resolves_to_the_manifest_or_nothing() {
    use crystalline_engine::manager_write::admitted;
    use crystalline_service::params::{DeleteParams, EditParams, SaveParams};
    let ctx = mcp_ctx(true).await;
    let owner = crystalline_service::Scope::Unrestricted;
    let note_path = ctx.path("lab", "lab-note.md");
    let note = std::fs::read_to_string(&note_path).unwrap();
    let refusal = "as a manager of 'lab' without editor access you may change only its \
                   MANIFEST, and 'lab-note.md' is not it";
    let append = |identifier: &str| EditParams {
        identifier: identifier.into(),
        domain: "lab".into(),
        operation: "append".into(),
        content: Some("\n- one more line\n".into()),
        ..Default::default()
    };
    let edited = admitted(
        true,
        ctx.engine.edit_engram_as(&append("lab-note"), None, &owner),
    )
    .await
    .unwrap_err();
    assert_eq!(edited.to_string(), refusal);
    let saved = admitted(
        true,
        ctx.engine.save_engram_joined(
            &SaveParams {
                domain: "lab".into(),
                identifier: "lab-note".into(),
                content: format!("{note}\n- saved\n"),
                expected_checksum: "any".into(),
            },
            &owner,
            None,
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(saved.to_string(), refusal);
    let deleted = admitted(
        true,
        ctx.engine.delete_engram_as(
            &DeleteParams {
                identifier: "lab-note".into(),
                domain: "lab".into(),
                expected_checksum: None,
            },
            None,
            &owner,
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(deleted.to_string(), refusal);
    let captured = admitted(
        true,
        ctx.engine.write_engram_as(
            &crystalline_service::params::WriteParams {
                path: None,
                base64: None,
                domain: "lab".into(),
                title: "Lab Note".into(),
                content: Some("replaced".into()),
                folder: None,
                engram_type: None,
                tags: vec![],
                status: None,
                metadata: None,
                overwrite: true,
                model: None,
                share_link: None,
                expected_checksum: None,
            },
            None,
            &owner,
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(
        captured.to_string(),
        "as a manager of 'lab' without editor access you may change only its MANIFEST, and \
         this capture would land on another engram"
    );
    assert_eq!(std::fs::read_to_string(&note_path).unwrap(), note);

    admitted(
        true,
        ctx.engine.edit_engram_as(&append("manifest"), None, &owner),
    )
    .await
    .expect("the MANIFEST itself passes");
    assert!(
        std::fs::read_to_string(ctx.path("lab", "MANIFEST.md"))
            .unwrap()
            .contains("one more line")
    );
}

/// The MCP `edit_engram` and `delete_engram` handlers run the verb under
/// the manager fallback's flag. An instance viewer who manages `lab` names
/// `manifest`; between the handler's gate and the verb the machine owner
/// gives that permalink to `lab-note`, so the verb resolves `lab-note.md`.
/// Only the flag refuses it there, so a handler that passed `false` would
/// write the note and go red here. The `write_engram` capture is the third
/// handler with the flag, held the same way in
/// `the_mcp_capture_holds_a_manager_to_the_manifest_it_lands_on`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mcp_edit_and_delete_hold_a_manager_to_the_manifest_the_verb_resolves() {
    use crystalline_service::rest::MemberLevel;
    let ctx = mcp_ctx(true).await;
    ctx.add_member("lab", "looker", MemberLevel::Manager).await;
    let manager = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("looker").await)).await;
    let note_path = ctx.path("lab", "lab-note.md");
    let refusal = "as a manager of 'lab' without editor access you may change only its \
                   MANIFEST, and 'lab-note.md' is not it";
    let calls = [
        (
            "edit_engram",
            serde_json::json!({
                "domain": "lab",
                "identifier": "manifest",
                "operation": "append",
                "content": "\n- one more line\n",
            }),
        ),
        (
            "delete_engram",
            serde_json::json!({ "domain": "lab", "identifier": "manifest" }),
        ),
    ];
    for (round, (tool, args)) in calls.into_iter().enumerate() {
        // Each round starts with the MANIFEST holding `manifest` again.
        if round > 0 {
            give_the_lab_manifest_permalink_back(&ctx).await;
        }
        let (entered, release) = ctx.engine.hold_next_manager_admission_until();
        let call = manager.call_tool(tool, args);
        let swap = async {
            entered.notified().await;
            give_the_lab_manifest_permalink_to_the_note(&ctx).await;
            release.notify_one();
        };
        let before = async {
            swap.await;
            std::fs::read_to_string(&note_path).unwrap()
        };
        let (answer, before) = tokio::join!(call, before);
        assert!(before.contains("permalink: manifest"), "{tool}: {before}");
        // A Forbidden from the verb is a JSON-RPC error carrying the sentence.
        assert!(answer.contains(refusal), "{tool}: {answer}");
        assert_eq!(
            std::fs::read_to_string(&note_path).unwrap(),
            before,
            "{tool} left the note as it was"
        );
    }
}

/// The MCP `write_engram` capture runs the verb under the manager
/// fallback's flag. An instance viewer who manages the virtual `scratch`
/// captures "MANIFEST" with `overwrite`; between the handler's gate and the
/// verb the machine owner gives the permalink `manifest` to a note, so the
/// capture would land on the note. Only the flag refuses it there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mcp_capture_holds_a_manager_to_the_manifest_it_lands_on() {
    use crystalline_service::params::{EditParams, ReadParams};
    let ctx = mcp_ctx(true).await;
    ctx.virtual_scratch().await;
    let owner = crystalline_service::Scope::Unrestricted;
    let mut note = scratch_manifest("- unused");
    note.title = "Hidden Page".into();
    note.content = Some("- kept as it is".into());
    note.engram_type = None;
    note.tags = vec![];
    note.metadata = None;
    ctx.engine
        .write_engram_as(&note, None, &owner)
        .await
        .expect("the machine owner writes a note");
    let manager = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("looker").await)).await;
    let (entered, release) = ctx.engine.hold_next_manager_admission_until();
    let call = manager.call_tool(
        "write_engram",
        serde_json::json!({
            "domain": "scratch",
            "title": "MANIFEST",
            "content": "- replaced",
            "overwrite": true,
        }),
    );
    let swap = async {
        entered.notified().await;
        for (identifier, from, to) in [
            ("manifest", "permalink: manifest", "permalink: elsewhere"),
            (
                "hidden-page",
                "permalink: hidden-page",
                "permalink: manifest",
            ),
        ] {
            ctx.engine
                .edit_engram_as(
                    &EditParams {
                        identifier: identifier.into(),
                        domain: "scratch".into(),
                        operation: "find_replace".into(),
                        find_text: Some(from.into()),
                        content: Some(to.into()),
                        ..Default::default()
                    },
                    None,
                    &owner,
                )
                .await
                .expect("the machine owner moves the permalink");
        }
        release.notify_one();
    };
    let (answer, ()) = tokio::join!(call, swap);
    assert!(
        answer.contains(
            "as a manager of 'scratch' without editor access you may change only its \
             MANIFEST, and this capture would land on another engram"
        ),
        "{answer}"
    );
    let read = ctx
        .engine
        .read_engram(
            &ReadParams {
                identifier: "manifest".into(),
                domain: Some("scratch".into()),
                ..Default::default()
            },
            &owner,
        )
        .await
        .unwrap()
        .to_string();
    assert!(read.contains("kept as it is"), "{read}");
    assert!(!read.contains("replaced"), "{read}");
}

/// Give the permalink `manifest` in `lab` to `lab-note`, as the machine
/// owner: the MANIFEST answers to `elsewhere` then.
async fn give_the_lab_manifest_permalink_to_the_note(ctx: &VisibilityCtx) {
    swap_lab_permalinks(
        ctx,
        [
            ("manifest", "permalink: manifest", "permalink: elsewhere"),
            ("lab-note", "permalink: lab-note", "permalink: manifest"),
        ],
    )
    .await;
}

/// Undo [`give_the_lab_manifest_permalink_to_the_note`].
async fn give_the_lab_manifest_permalink_back(ctx: &VisibilityCtx) {
    swap_lab_permalinks(
        ctx,
        [
            ("manifest", "permalink: manifest", "permalink: lab-note"),
            ("elsewhere", "permalink: elsewhere", "permalink: manifest"),
        ],
    )
    .await;
}

async fn swap_lab_permalinks(ctx: &VisibilityCtx, steps: [(&str, &str, &str); 2]) {
    for (identifier, from, into) in steps {
        ctx.engine
            .edit_engram_as(
                &crystalline_service::params::EditParams {
                    identifier: identifier.into(),
                    domain: "lab".into(),
                    operation: "find_replace".into(),
                    find_text: Some(from.into()),
                    content: Some(into.into()),
                    ..Default::default()
                },
                None,
                &crystalline_service::Scope::Unrestricted,
            )
            .await
            .expect("the machine owner moves the permalink");
    }
}

/// The capture fallback asks what holds the permalink `manifest`, as the
/// capture's landing does: once the MANIFEST answers to another permalink
/// (its title still "MANIFEST"), a capture titled MANIFEST would land on a
/// new engram, so the manager is refused and nothing is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capture_after_the_manifest_moved_its_permalink_is_refused() {
    let ctx = mcp_ctx(true).await;
    ctx.virtual_scratch().await;
    let text = ctx.scratch_manifest_text().await;
    assert!(text.contains("title: MANIFEST"), "{text}");
    ctx.engine
        .edit_engram_as(
            &crystalline_service::params::EditParams {
                identifier: "manifest".into(),
                domain: "scratch".into(),
                operation: "find_replace".into(),
                find_text: Some("permalink: manifest".into()),
                content: Some("permalink: elsewhere".into()),
                ..Default::default()
            },
            None,
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .expect("the machine owner moves the permalink");
    assert!(
        ctx.scratch_manifest_text()
            .await
            .contains("permalink: elsewhere")
    );
    let manager = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("looker").await)).await;
    let refused = manager
        .call_tool(
            "write_engram",
            serde_json::json!({
                "domain": "scratch",
                "title": "MANIFEST",
                "content": "- a new engram",
                "overwrite": true,
            }),
        )
        .await;
    assert_eq!(tool_refusal(&refused), SCRATCH_VIEWER);
    assert!(
        ctx.engine
            .read_engram(
                &crystalline_service::params::ReadParams {
                    identifier: "manifest".into(),
                    domain: Some("scratch".into()),
                    ..Default::default()
                },
                &crystalline_service::Scope::Unrestricted
            )
            .await
            .map(|v| !v.to_string().contains("a new engram"))
            .unwrap_or(true),
        "no new engram"
    );
}

const MANIFEST_NO_SKILL: &str = "a MANIFEST cannot be a skill engram: keep `type: manifest` and \
                                 write the skill as an engram of its own";

/// A MANIFEST that is a skill engram owns a folder under `assets/skills/`,
/// and renaming or deleting it moves or deletes that folder's files. So no
/// write makes a MANIFEST a skill, whoever writes it: the machine owner's
/// edit, save and capture are refused, and a folder left behind under the
/// name they ask for stays where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_write_makes_the_manifest_a_skill() {
    use crystalline_service::params::{EditParams, SaveParams};
    let ctx = mcp_ctx(true).await;
    let owner = crystalline_service::Scope::Unrestricted;
    let left = ctx.path("lab", "assets/skills/orphan/run.sh");
    std::fs::create_dir_all(left.parent().unwrap()).unwrap();
    std::fs::write(&left, "echo left behind\n").unwrap();
    let manifest_path = ctx.path("lab", "MANIFEST.md");
    let manifest = std::fs::read_to_string(&manifest_path).unwrap();
    let skill = "type: skill\nname: orphan\ndescription: Runs the lab checks.";

    let edited = ctx
        .engine
        .edit_engram_as(
            &EditParams {
                identifier: "manifest".into(),
                domain: "lab".into(),
                operation: "find_replace".into(),
                find_text: Some("type: manifest".into()),
                content: Some(skill.into()),
                ..Default::default()
            },
            None,
            &owner,
        )
        .await
        .unwrap_err();
    assert_eq!(edited.to_string(), MANIFEST_NO_SKILL);
    let saved = ctx
        .engine
        .save_engram_joined(
            &SaveParams {
                domain: "lab".into(),
                identifier: "manifest".into(),
                content: manifest.replace("type: manifest", skill),
                expected_checksum: crate::support::sha256_hex(manifest.as_bytes()),
            },
            &owner,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(saved.to_string(), MANIFEST_NO_SKILL);
    assert_eq!(std::fs::read_to_string(&manifest_path).unwrap(), manifest);
    // A capture over the MANIFEST is a virtual domain's: a file domain
    // refuses it for everyone.
    ctx.virtual_scratch().await;
    let scratch = ctx.scratch_manifest_text().await;
    let mut skill = scratch_manifest("- Route here for scratch work");
    skill.engram_type = Some("skill".into());
    skill.metadata = Some(serde_json::json!({
        "sharing": "direct",
        "name": "orphan",
        "description": "Runs the scratch checks.",
    }));
    let captured = ctx
        .engine
        .write_engram_as(&skill, None, &owner)
        .await
        .unwrap_err();
    assert_eq!(captured.to_string(), MANIFEST_NO_SKILL);
    assert_eq!(ctx.scratch_manifest_text().await, scratch);
    assert_eq!(
        std::fs::read_to_string(&left).unwrap(),
        "echo left behind\n"
    );
}

/// The other writers of MANIFEST text refuse a skill engram too: a restore
/// of a skill text at `MANIFEST.md`, a move of a skill engram onto a missing
/// virtual MANIFEST and an import whose `MANIFEST.md` is a skill, each by
/// the machine owner, and nothing lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_a_move_and_an_import_never_make_the_manifest_a_skill() {
    use crystalline_service::params::{DeleteParams, MoveParams, WriteParams};
    let ctx = mcp_ctx(true).await;
    ctx.virtual_scratch().await;
    let owner = crystalline_service::Scope::Unrestricted;
    let manifest = ctx.scratch_manifest_text().await;
    let skilled = manifest.replace(
        "type: manifest",
        "type: skill\nname: scratch-checks\ndescription: Runs the scratch checks.",
    );
    assert_ne!(skilled, manifest);

    let restored = ctx
        .engine
        .restore_engram("scratch", "MANIFEST.md", &skilled, &owner)
        .await
        .unwrap_err();
    assert_eq!(restored.to_string(), MANIFEST_NO_SKILL);
    assert_eq!(ctx.scratch_manifest_text().await, manifest);

    let src = tempfile::tempdir().unwrap();
    std::fs::write(src.path().join("MANIFEST.md"), &skilled).unwrap();
    let imported = ctx
        .engine
        .import_domain("scratch", src.path(), true, false)
        .await
        .unwrap_err();
    assert_eq!(imported.to_string(), MANIFEST_NO_SKILL);
    assert_eq!(ctx.scratch_manifest_text().await, manifest);

    ctx.engine
        .write_engram_as(
            &WriteParams {
                path: None,
                base64: None,
                domain: "scratch".into(),
                title: "Scratch Checks".into(),
                content: Some("- run the checks".into()),
                folder: Some("agent-skills".into()),
                engram_type: Some("skill".into()),
                tags: vec![],
                status: None,
                metadata: Some(serde_json::json!({
                    "name": "scratch-checks",
                    "description": "Runs the scratch checks.",
                })),
                overwrite: false,
                model: None,
                share_link: None,
                expected_checksum: None,
            },
            None,
            &owner,
        )
        .await
        .expect("the machine owner writes a skill");
    ctx.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "manifest".into(),
                domain: "scratch".into(),
                expected_checksum: None,
            },
            None,
            &owner,
        )
        .await
        .expect("the machine owner deletes the virtual MANIFEST");
    let moved = ctx
        .engine
        .move_engram(
            &serde_json::from_value::<MoveParams>(serde_json::json!({
                "identifier": "agent-skills/scratch-checks",
                "domain": "scratch",
                "destination": "MANIFEST.md",
            }))
            .unwrap(),
            &owner,
        )
        .await
        .unwrap_err();
    assert_eq!(moved.to_string(), MANIFEST_NO_SKILL);
    assert!(ctx.engine.manifest_markdown("scratch").await.is_err());
}

/// A MANIFEST that is a skill engram from before writes refused it keeps
/// its folder: renaming the skill, which would move the folder, is refused
/// for everyone, and a delete the manager fallback admitted, which would
/// cascade to the folder, is refused too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_manager_fallback_never_renames_or_deletes_a_skill_manifest() {
    use crystalline_engine::manager_write::admitted;
    use crystalline_service::params::{DeleteParams, EditParams};
    let ctx = mcp_ctx(true).await;
    ctx.virtual_scratch().await;
    let owner = crystalline_service::Scope::Unrestricted;
    // A MANIFEST that became a skill before any write refused it: stored
    // straight into the index, as data from an older version would be.
    let current = ctx.scratch_manifest_text().await;
    let skilled = current.replace(
        "type: manifest",
        "type: skill\nname: old\ndescription: Runs the scratch checks.",
    );
    {
        let store = ctx.engine.store();
        let store = store.lock().await;
        let domain = store.domain_id("scratch").await.unwrap().unwrap();
        let engram = crystalline_core::parse_engram(&skilled).unwrap();
        let mut record = crystalline_index::EngramRecord::from_engram(
            &engram,
            "MANIFEST.md",
            crystalline_index::FileStamp {
                mtime: 1_700_000_000,
                size: skilled.len() as u64,
                sha256: crate::support::sha256_hex(skilled.as_bytes()),
            },
        );
        record.content = skilled.clone();
        store.upsert_engram(domain, &record).await.unwrap();
    }
    ctx.engine
        .attachment_write_as(
            "scratch",
            "assets/skills/old/run.sh",
            b"echo old\n".to_vec(),
            &owner,
        )
        .await
        .expect("the machine owner gives the skill a file");
    let text = ctx.scratch_manifest_text().await;
    assert!(text.contains("type: skill"), "{text}");
    assert!(text.contains("name: old"), "{text}");

    let renamed = admitted(
        true,
        ctx.engine.edit_engram_as(
            &EditParams {
                identifier: "manifest".into(),
                domain: "scratch".into(),
                operation: "find_replace".into(),
                find_text: Some("name: old".into()),
                content: Some("name: new".into()),
                ..Default::default()
            },
            None,
            &owner,
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(renamed.to_string(), MANIFEST_NO_SKILL);
    let deleted = admitted(
        true,
        ctx.engine.delete_engram_as(
            &DeleteParams {
                identifier: "manifest".into(),
                domain: "scratch".into(),
                expected_checksum: None,
            },
            None,
            &owner,
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(
        deleted.to_string(),
        "as a manager of 'scratch' without editor access you may not delete its MANIFEST \
         while it is a skill"
    );
    assert_eq!(ctx.scratch_manifest_text().await, text);
    let (bytes, _) = ctx
        .engine
        .attachment_read("scratch", "assets/skills/old/run.sh")
        .await
        .expect("the skill's file stays");
    assert_eq!(bytes, b"echo old\n");
    assert!(
        ctx.engine
            .attachment_read("scratch", "assets/skills/new/run.sh")
            .await
            .is_err()
    );
}

/// A capture the manager fallback admitted that would land on another
/// engram than the MANIFEST is refused without naming where it would land:
/// the landing can come from a draft the caller never saw. In the virtual
/// `scratch` the owner moves the MANIFEST's permalink away and gives
/// `manifest` to a note, so a capture titled MANIFEST lands on the note.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_manager_fallback_capture_that_lands_elsewhere_names_no_landing() {
    use crystalline_engine::manager_write::admitted;
    use crystalline_service::params::{EditParams, ReadParams, WriteParams};
    let ctx = mcp_ctx(true).await;
    ctx.virtual_scratch().await;
    let owner = crystalline_service::Scope::Unrestricted;
    let capture = |title: &str, content: &str| WriteParams {
        path: None,
        base64: None,
        domain: "scratch".into(),
        title: title.into(),
        content: Some(content.into()),
        folder: None,
        engram_type: None,
        tags: vec![],
        status: None,
        metadata: None,
        overwrite: true,
        model: None,
        share_link: None,
        expected_checksum: None,
    };
    ctx.engine
        .write_engram_as(&capture("Hidden Page", "- kept as it is"), None, &owner)
        .await
        .expect("the machine owner writes a note");
    for (identifier, from, to) in [
        ("manifest", "permalink: manifest", "permalink: elsewhere"),
        (
            "hidden-page",
            "permalink: hidden-page",
            "permalink: manifest",
        ),
    ] {
        ctx.engine
            .edit_engram_as(
                &EditParams {
                    identifier: identifier.into(),
                    domain: "scratch".into(),
                    operation: "find_replace".into(),
                    find_text: Some(from.into()),
                    content: Some(to.into()),
                    ..Default::default()
                },
                None,
                &owner,
            )
            .await
            .expect("the machine owner moves the permalink");
    }
    let read = || async {
        ctx.engine
            .read_engram(
                &ReadParams {
                    identifier: "manifest".into(),
                    domain: Some("scratch".into()),
                    ..Default::default()
                },
                &owner,
            )
            .await
            .unwrap()
            .to_string()
    };
    let note = read().await;
    assert!(note.contains("kept as it is"), "{note}");
    let refused = admitted(
        true,
        ctx.engine
            .write_engram_as(&capture("MANIFEST", "- replaced"), None, &owner),
    )
    .await
    .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "as a manager of 'scratch' without editor access you may change only its MANIFEST, \
         and this capture would land on another engram"
    );
    assert_eq!(read().await, note);
}

/// A move into or out of another domain is never the manager fallback's:
/// an instance viewer who manages `scratch` and `lab` is refused moving the
/// MANIFEST or a note across, over MCP.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_manager_moves_nothing_across_domains_over_mcp() {
    let ctx = mcp_ctx(true).await;
    ctx.virtual_scratch().await;
    ctx.add_member(
        "lab",
        "looker",
        crystalline_service::rest::MemberLevel::Manager,
    )
    .await;
    let manager = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("looker").await)).await;
    for (from, identifier, to) in [
        ("scratch", "manifest", "lab"),
        ("lab", "lab-note", "scratch"),
        ("lab", "manifest", "scratch"),
    ] {
        let refused = manager
            .call_tool(
                "move_engram",
                serde_json::json!({
                    "domain": from,
                    "identifier": identifier,
                    "destination": "moved",
                    "destination_domain": to,
                }),
            )
            .await;
        assert_eq!(
            tool_refusal(&refused),
            format!(
                "your access to '{from}' is viewer, and editor access is required to change it"
            ),
            "{from}:{identifier} -> {to}"
        );
    }
}

/// A capture over a virtual domain's MANIFEST is its manager's whatever
/// their instance role: an instance viewer who manages `scratch` replaces
/// its MANIFEST with `write_engram`. Only the MANIFEST at the root counts:
/// a capture titled after it in a folder, or one that does not overwrite,
/// keeps the plain gate. An editor member who is an instance viewer and a
/// viewer member are refused, and the MANIFEST stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_viewer_who_manages_a_virtual_domain_captures_its_manifest_over_mcp() {
    let ctx = mcp_ctx(true).await;
    ctx.virtual_scratch().await;
    let args = |routing: &str| {
        let p = scratch_manifest(routing);
        serde_json::json!({
            "domain": p.domain,
            "title": p.title,
            "content": p.content,
            "type": "manifest",
            "tags": p.tags,
            "metadata": p.metadata,
            "overwrite": true,
        })
    };
    let before = ctx.scratch_manifest_text().await;
    for who in ["vmem", "mem"] {
        let session = McpTestSession::open(&ctx.addr, Some(&ctx.token_for(who).await)).await;
        let refused = session
            .call_tool("write_engram", args("- An outsider's line"))
            .await;
        assert_eq!(tool_refusal(&refused), SCRATCH_VIEWER, "{who}");
        assert_eq!(ctx.scratch_manifest_text().await, before, "{who}");
    }
    let manager = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("looker").await)).await;
    let mut in_folder = args("- In a folder");
    in_folder["folder"] = serde_json::json!("sub");
    let mut no_overwrite = args("- Not an overwrite");
    no_overwrite["overwrite"] = serde_json::json!(false);
    for (case, call) in [("folder", in_folder), ("no overwrite", no_overwrite)] {
        let refused = manager.call_tool("write_engram", call).await;
        assert_eq!(tool_refusal(&refused), SCRATCH_VIEWER, "{case}");
    }
    assert_eq!(ctx.scratch_manifest_text().await, before);
    let written = manager
        .call_tool("write_engram", args("- Route here for the manager's bench"))
        .await;
    let receipt = tool_receipt(&written);
    assert_eq!(receipt["permalink"], "manifest", "{written}");
    assert!(
        ctx.scratch_manifest_text()
            .await
            .contains("the manager's bench"),
        "{written}"
    );
}

/// The manager's right covers the MANIFEST in place and its delete, never a
/// move and never another engram: an instance viewer who manages `scratch`
/// is refused moving the MANIFEST away, moving an ordinary engram onto it
/// and editing that engram, and deletes the MANIFEST (which holds a policy,
/// so the reset rule applies). The editor member and the viewer member are
/// refused the delete and the move.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_viewer_who_manages_a_virtual_domain_deletes_its_manifest_and_moves_nothing() {
    let ctx = mcp_ctx(true).await;
    ctx.virtual_scratch().await;
    let mut note = scratch_manifest("- unused");
    note.title = "Bench Note".into();
    note.content = Some("A note in scratch.".into());
    note.engram_type = Some("engram".into());
    note.tags = vec![];
    note.metadata = None;
    note.overwrite = false;
    ctx.engine
        .write_engram_as(&note, None, &crystalline_service::Scope::Unrestricted)
        .await
        .expect("the machine owner writes a note");
    let before = ctx.scratch_manifest_text().await;
    let delete = serde_json::json!({ "domain": "scratch", "identifier": "manifest" });
    let away = serde_json::json!({
        "domain": "scratch",
        "identifier": "manifest",
        "destination": "old-manifest",
    });
    let onto = serde_json::json!({
        "domain": "scratch",
        "identifier": "bench-note",
        "destination": "MANIFEST",
        "permalink": "keep",
    });
    for who in ["vmem", "mem"] {
        let session = McpTestSession::open(&ctx.addr, Some(&ctx.token_for(who).await)).await;
        for (tool, args) in [("delete_engram", &delete), ("move_engram", &away)] {
            let refused = session.call_tool(tool, args.clone()).await;
            assert_eq!(tool_refusal(&refused), SCRATCH_VIEWER, "{who} {tool}");
        }
        assert_eq!(ctx.scratch_manifest_text().await, before, "{who}");
    }
    let manager = McpTestSession::open(&ctx.addr, Some(&ctx.token_for("looker").await)).await;
    let edit_note = serde_json::json!({
        "domain": "scratch",
        "identifier": "bench-note",
        "operation": "append",
        "content": "x",
    });
    for (case, tool, args) in [
        ("the MANIFEST away", "move_engram", &away),
        ("a note onto the MANIFEST", "move_engram", &onto),
        ("a note's edit", "edit_engram", &edit_note),
    ] {
        let refused = manager.call_tool(tool, args.clone()).await;
        assert_eq!(tool_refusal(&refused), SCRATCH_VIEWER, "{case}");
    }
    assert_eq!(ctx.scratch_manifest_text().await, before);
    let deleted = manager.call_tool("delete_engram", delete).await;
    let receipt = tool_receipt(&deleted);
    assert_eq!(receipt["domain"], "scratch", "{deleted}");
    assert!(
        ctx.engine.manifest_markdown("scratch").await.is_err(),
        "the MANIFEST is gone: {deleted}"
    );
}

/// Below Manage nobody changes a policy over MCP `configure`: an editor
/// member and a viewer member of `lab`, whatever their instance role, are
/// refused with the manager rule as the whole answer, and the MANIFEST stays
/// as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_editor_member_and_a_viewer_member_cannot_configure_a_domain_over_mcp() {
    use crystalline_service::rest::MemberLevel;
    let ctx = mcp_ctx(true).await;
    ctx.store
        .add_user("vmem", "vmem", None, Role::Viewer, "pw12345678")
        .await
        .unwrap();
    ctx.add_member("lab", "mem", MemberLevel::Editor).await;
    ctx.add_member("lab", "vmem", MemberLevel::Editor).await;
    ctx.add_member("lab", "looker", MemberLevel::Viewer).await;
    let before = std::fs::read_to_string(ctx.path("lab", "MANIFEST.md")).unwrap();
    let rule =
        "\"only a manager of 'lab', its owner or an instance admin may change `reflection`\"";
    for who in ["mem", "vmem", "looker"] {
        let token = ctx.token_for(who).await;
        let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
        let refused = session
            .call_tool(
                "configure",
                serde_json::json!({ "domain": "lab", "set": { "reflection": "on" } }),
            )
            .await;
        assert!(refused.contains("\"isError\":true"), "{who}: {refused}");
        assert!(refused.contains(rule), "{who}: {refused}");
        assert_eq!(
            std::fs::read_to_string(ctx.path("lab", "MANIFEST.md")).unwrap(),
            before,
            "{who}: nothing was written"
        );
    }
}

/// The collaboration verbs that write a domain read the same gate as their
/// REST twins, so an off-list account is refused before any network call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_collaboration_writes_are_refused_off_the_write_list() {
    let ctx = mcp_team_ctx().await;
    ctx.store
        .set_write_list("boss", &listed(&["open"]))
        .await
        .unwrap();
    let token = ctx.token_for("boss").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    for (tool, args) in [
        ("share_changes", serde_json::json!({ "domain": "lab" })),
        (
            "resolve_conflict",
            serde_json::json!({ "domain": "lab", "path": "lab-note.md", "resolution": "mine" }),
        ),
        (
            "withdraw_proposal",
            serde_json::json!({ "domain": "lab", "proposal": 1 }),
        ),
        (
            "discard_changes",
            serde_json::json!({ "domain": "lab", "paths": ["lab-note.md"] }),
        ),
    ] {
        let refused = session.call_tool(tool, args).await;
        assert!(
            refused.contains("'lab' is not on the write list of 'boss'"),
            "{tool}: {refused}"
        );
    }
}

/// The engine's answer names each reason, lock first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_block_names_each_reason() {
    use crystalline_service::{Scope, WriteBlock};
    let ctx = mcp_ctx(true).await;
    ctx.store
        .set_write_list("out", &listed(&["second"]))
        .await
        .unwrap();
    let out = Scope::User {
        account: "out".into(),
        admin: false,
    };
    let looker = Scope::User {
        account: "looker".into(),
        admin: false,
    };
    let block = |scope: Scope, domain: &'static str| {
        let engine = ctx.engine.clone();
        async move { engine.write_block(&scope, domain).await.unwrap() }
    };
    assert_eq!(block(Scope::Unrestricted, "open").await, None);
    assert_eq!(block(out.clone(), "second").await, None);
    assert_eq!(
        block(out.clone(), "open").await,
        Some(WriteBlock::WriteList {
            account: "out".into()
        })
    );
    assert_eq!(block(looker.clone(), "open").await, Some(WriteBlock::Role));
    assert_eq!(
        block(Scope::Anonymous, "open").await,
        Some(WriteBlock::Role),
        "auth.mcp is on"
    );
    // Lock beats list: a domain the list names refuses once it is locked.
    let manifest = std::fs::read_to_string(ctx.path("second", "MANIFEST.md")).unwrap();
    assert!(manifest.contains("status: stable\n"));
    std::fs::write(
        ctx.path("second", "MANIFEST.md"),
        manifest.replacen("status: stable\n", "status: stable\nread_only: on\n", 1),
    )
    .unwrap();
    ctx.engine.sync(None).await.unwrap();
    assert_eq!(
        block(out.clone(), "second").await,
        Some(WriteBlock::DomainLocked)
    );
    // The access part never names the lock: it answers the role and the
    // list alone, which is what the MCP write gate asks.
    let access = |scope: Scope| {
        let engine = ctx.engine.clone();
        async move { engine.write_access_block(&scope, "second").await.unwrap() }
    };
    assert_eq!(access(looker).await, Some(WriteBlock::Role));
    assert_eq!(access(Scope::Unrestricted).await, None);
    assert_eq!(access(out).await, None);
    assert_eq!(
        WriteBlock::WriteList {
            account: "out".into()
        }
        .sentence("open"),
        OFF_LIST_OPEN_OUT
    );
    assert_eq!(
        WriteBlock::Role.sentence("open"),
        "your access to 'open' is viewer, and editor access is required to change it"
    );
    assert_eq!(
        WriteBlock::Reviewing.sentence("open"),
        crystalline_service::OVERLAY_NEEDS_IDENTITY
    );
}

/// The open tier is answered by the domain alone: nothing on a direct
/// domain, whatever any account's list says. The control: the same list
/// does block the account it belongs to, so the open tier's `None` is not
/// an engine that ignores lists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_open_tier_has_no_write_list() {
    use crystalline_service::{Scope, WriteBlock};
    let ctx = mcp_ctx(false).await;
    ctx.store
        .set_write_list("out", &listed(&["second"]))
        .await
        .unwrap();
    let out = Scope::User {
        account: "out".into(),
        admin: false,
    };
    assert_eq!(
        ctx.engine.write_block(&out, "open").await.unwrap(),
        Some(WriteBlock::WriteList {
            account: "out".into()
        }),
        "the list is in force for its account"
    );
    assert_eq!(
        ctx.engine
            .write_block(&Scope::Anonymous, "open")
            .await
            .unwrap(),
        None,
        "and the open tier does not read it"
    );
}

/// A non-owner who sets `read_only: on` over MCP `configure` on a domain that
/// is already locked is refused with the owner sentence, and the MANIFEST is
/// byte-identical afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_owner_cannot_restate_read_only_on_a_locked_domain_over_mcp() {
    let ctx = mcp_team_ctx().await;
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Editor)
        .await;
    let manifest = std::fs::read_to_string(ctx.path("lab", "MANIFEST.md")).unwrap();
    assert!(manifest.contains("status: stable\n"));
    std::fs::write(
        ctx.path("lab", "MANIFEST.md"),
        manifest.replacen("status: stable\n", "status: stable\nread_only: on\n", 1),
    )
    .unwrap();
    ctx.engine.sync(None).await.unwrap();
    assert!(ctx.engine.domain_is_read_only("lab").await);
    let locked = std::fs::read_to_string(ctx.path("lab", "MANIFEST.md")).unwrap();

    let token = ctx.token_for("mem").await;
    let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
    let refused = session
        .call_tool(
            "configure",
            serde_json::json!({ "domain": "lab", "set": { "read_only": "on" } }),
        )
        .await;
    assert!(
        refused.contains(
            "only a manager of 'lab', its owner or an instance admin may change `read_only`"
        ),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(ctx.path("lab", "MANIFEST.md")).unwrap(),
        locked,
        "the MANIFEST is byte-identical"
    );
}

/// A locked domain does not open the MCP write gate: the collaboration verbs,
/// whose origin paths do not read the lock, still ask the role and the write
/// list first, so a viewer and an off-list editor are refused with their own
/// sentences, as REST refuses them, and nothing is shared or discarded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_domain_still_refuses_a_viewer_and_an_off_list_editor_over_mcp() {
    let ctx = mcp_team_ctx_with_forge().await;
    let mock = ctx.mock.clone().expect("the forge double");
    let calls_before = mock.calls();
    ctx.add_member("lab", "mem", crystalline_service::rest::MemberLevel::Viewer)
        .await;
    ctx.store
        .set_write_list("keeper", &listed(&["open"]))
        .await
        .unwrap();
    let manifest = std::fs::read_to_string(ctx.path("lab", "MANIFEST.md")).unwrap();
    assert!(manifest.contains("status: stable\n"));
    std::fs::write(
        ctx.path("lab", "MANIFEST.md"),
        manifest.replacen("status: stable\n", "status: stable\nread_only: on\n", 1),
    )
    .unwrap();
    ctx.engine.sync(None).await.unwrap();
    assert!(ctx.engine.domain_is_read_only("lab").await);
    let note = std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap();

    let viewer_sentence =
        "your access to 'lab' is viewer, and editor access is required to change it";
    let list_sentence = "'lab' is not on the write list of 'keeper'; an instance admin changes it with crystalline users writes";
    for (account, sentence) in [("mem", viewer_sentence), ("keeper", list_sentence)] {
        let token = ctx.token_for(account).await;
        let session = McpTestSession::open(&ctx.addr, Some(&token)).await;
        for (tool, args) in [
            ("share_changes", serde_json::json!({ "domain": "lab" })),
            (
                "discard_changes",
                serde_json::json!({ "domain": "lab", "paths": ["lab-note.md"] }),
            ),
            ("withdraw_proposal", serde_json::json!({ "domain": "lab" })),
            // A path other than the MANIFEST on purpose: on a locked MANIFEST
            // `resolve_conflict` answers the unlock refusal first.
            (
                "resolve_conflict",
                serde_json::json!({ "domain": "lab", "path": "lab-note.md", "resolution": "mine" }),
            ),
        ] {
            let refused = session.call_tool(tool, args).await;
            assert!(refused.contains(sentence), "{account} {tool}: {refused}");
        }
    }
    assert_eq!(
        std::fs::read_to_string(ctx.path("lab", "lab-note.md")).unwrap(),
        note,
        "nothing was discarded"
    );
    // Nothing was shared: the refusal above is the gate's own sentence, which
    // answers before `origin_share_with` and so before any network call.
    assert_eq!(
        mock.calls(),
        calls_before,
        "the forge saw no call from any refused verb"
    );
}
