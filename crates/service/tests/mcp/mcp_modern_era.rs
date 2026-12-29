//! **What a 2026-07-28 client is actually served, over both transports.**
//!
//! Every other rmcp test in this crate drives `serve_client`'s default
//! `ClientLifecycleMode::Initialize` (rmcp 3.1.2 `service/client.rs:633-649`)
//! and therefore exercises the legacy era only. That gap is what this file
//! closes, and it could not be closed before the revision was advertised:
//! `handler/server.rs:64-72` refuses any inline request whose `_meta` names a
//! version outside `supported_protocol_versions()` with `-32022`, before
//! dispatch, so until `crystalline_service::mcp::SERVED_PROTOCOL_VERSIONS`
//! carried 2026-07-28 there was no wire path to a modern
//! `RequestContext::protocol_version()` at all.
//!
//! Three obligations earlier tasks proved another way and handed here to be
//! proved on the wire:
//!
//! - **the caching MUST.** `tests/mcp/mcp_cache_hints.rs` builds a
//!   `RequestContext` directly and calls the handler methods, because no modern
//!   peer was reachable. Both transports carry the hints here, `resources/read`
//!   included, and a legacy session on the same binary still carries none.
//! - **subscriptions over HTTP.** `tests/mcp/mcp_subscriptions.rs` reaches the
//!   modern dispatch over stdio through the metadata latch
//!   (`service/server.rs:541`, the crate's only call site). Nothing arms that
//!   latch on the streamable-HTTP path, so `subscriptions/listen` was
//!   classified legacy there and answered `method not found` at every revision
//!   we advertised. This file is the first time that path runs.
//! - **identity from request metadata.** `client_actor` reads
//!   `_meta.io.modelcontextprotocol/clientInfo` first for exactly this era; a
//!   modern write now proves it reaches `generated.by`.
//!
//! **The era is sessionless by construction.** No `Mcp-Session-Id` is issued to
//! a modern peer and none is required: rmcp inserts that header at one site
//! (`tower.rs:1911`) inside the legacy session branch, and
//! `is_legacy_request` (`tower.rs:358-408`) routes anything at or above
//! 2026-07-28 past it. Asserted rather than assumed below, because it is the
//! deployment fact an operator behind a load balancer needs.

use std::sync::Arc;
use std::time::Duration;

use crate::support::MockProvider;
use crate::support::mcp_session::{ServedSession, chooses_lifecycle};
use crystalline_core::config::{
    DomainEntry, GitHubConfig, GlobalConfig, ResponseFormat, ServiceConfig,
};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::Engine;
use crystalline_service::daemon::http_router;
use crystalline_service::mcp::McpServer;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The revision this whole file is about, spelled once.
const ERA: &str = "2026-07-28";

/// The revision the legacy contrast legs use: the newest one that still has an
/// `initialize` handshake.
const LEGACY: &str = "2025-11-25";

/// Every generated folder index under `root`, as domain-relative paths.
///
/// The engine writes one per directory it holds, and they travel with a share
/// like any other file, so a fixture that wants a tree matching its origin has
/// to put them in the origin too.
fn generated_indexes(root: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if entry.path().is_dir() {
                stack.push((entry.path(), rel));
            } else if crystalline_core::is_index_file(&name) {
                found.push(rel);
            }
        }
    }
    found
}

// --- the engine, and the two wires ------------------------------------------

/// The team domain's MANIFEST: it declares no sharing policy, so a share of it
/// opens a proposal the team reviews.
const KB_MANIFEST: &str = "---\ntype: manifest\ntitle: kb\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# kb\n\n## Scope\n\n- Everything\n\n## When to Use\n\n- Always\n";

/// The same MANIFEST declaring `sharing: direct`, so a share of it commits
/// straight onto the connected branch with no review.
const KB_MANIFEST_DIRECT: &str = "---\ntype: manifest\ntitle: kb\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\nsharing: direct\n---\n\n# kb\n\n## Scope\n\n- Everything\n\n## When to Use\n\n- Always\n";

struct Harness {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    engine: Arc<Engine>,
}

impl Harness {
    async fn new() -> Harness {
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
            // The removal round sweeps the overlay journal, which is a
            // recursive delete under the state directory.
            .with_state_dir(root.join("state")),
        );
        engine.sync(None).await.unwrap();
        Harness {
            _tmp: tmp,
            root,
            engine,
        }
    }

    /// A harness whose engine has GitHub enabled, a mock forge injected and
    /// one team domain "kb" subscribed at a single-engram commit. Returns the
    /// mock so tests can read its call log and see that round one wrote
    /// nothing to the forge.
    ///
    /// No `sync` runs here: `origin_add` indexes what it downloaded itself,
    /// and every later edit these tests make is read off disk by the share
    /// path rather than out of the index.
    async fn team() -> (Harness, Arc<MockProvider>) {
        Harness::team_with_manifest(KB_MANIFEST).await
    }

    /// [`Harness::team`] with the team domain's MANIFEST chosen, which is what
    /// decides how a share of it reaches the team: [`KB_MANIFEST`] reviews a
    /// proposal, [`KB_MANIFEST_DIRECT`] commits straight to the branch.
    async fn team_with_manifest(manifest: &str) -> (Harness, Arc<MockProvider>) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let cfg = GlobalConfig {
            github: Some(GitHubConfig {
                enabled: Some(true),
                ..GitHubConfig::default()
            }),
            service: Some(ServiceConfig {
                response_format: Some(ResponseFormat::Json),
                ..ServiceConfig::default()
            }),
            ..GlobalConfig::default()
        };
        let config_path = root.join("config.yaml");
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
        let token_store = root.join("token-store");
        std::fs::create_dir_all(&token_store).unwrap();

        let mock = Arc::new(MockProvider::new());
        let mut origin_tree: std::collections::BTreeMap<String, Vec<u8>> = [
                ("MANIFEST.md".to_string(), manifest.as_bytes().to_vec()),
                ("notes/a.md".to_string(), b"---\ntype: engram\ntitle: Alpha\npermalink: notes/a\ntags:\n  - test\nstatus: current\nrecorded_at: 2026-01-01\n---\n\nalpha\n".to_vec()),
            ]
            .into_iter()
            .collect();
        let c1 = mock.add_commit(origin_tree.clone());
        mock.set_branch("main", &c1);

        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Arc::new(
            Engine::new(
                Arc::new(StoreLock::new(store)),
                cfg,
                None,
                Some(config_path),
            )
            .with_token_store_dir(token_store)
            .with_origin_provider(mock.clone())
            .with_origins_dir(root.join("origins"))
            .with_state_dir(root.join("state")),
        );
        let domain_root = root.join("kb");
        engine
            .origin_add(
                "team/knowledge",
                Some("kb"),
                None,
                None,
                Some(domain_root.to_str().unwrap()),
                None,
            )
            .await
            .unwrap();
        // Subscribing generates a folder index per directory, and those travel
        // with a share now: left as they are, this domain would stand one
        // refresh ahead of an origin that has never seen them, and "the tree
        // matches the origin" would not be true of it. So the listings the
        // generator just wrote are seeded into the origin and pulled back,
        // which is exactly what the first share after an upgrade does. From
        // here the tree really does match.
        for rel in generated_indexes(&domain_root) {
            let bytes = std::fs::read(domain_root.join(&rel)).unwrap();
            origin_tree.insert(rel, bytes);
        }
        // The same holds for the MANIFEST: connecting as `kb` wrote that
        // name into it, a change the first share would carry, so the origin
        // is seeded with it too.
        origin_tree.insert(
            "MANIFEST.md".to_string(),
            std::fs::read(domain_root.join("MANIFEST.md")).unwrap(),
        );
        let c2 = mock.add_commit(origin_tree);
        mock.set_branch("main", &c2);
        engine
            .origin_update(Some("kb"), &crystalline_service::Scope::Unrestricted)
            .await
            .unwrap();
        (
            Harness {
                _tmp: tmp,
                root,
                engine,
            },
            mock,
        )
    }

    /// Re-open this harness's instance sharing with personal GitHub
    /// identities, on a fresh engine with NO provider injected in front of it.
    ///
    /// Both halves are load-bearing. The mode is what splits the write
    /// credential off the instance one, and dropping the injected provider is
    /// what lets the split actually run: an injected mock short-circuits
    /// credential resolution for both modes (`Engine::resolve_share_provider`),
    /// so a test that kept it would never reach the token store and never see
    /// the refusal. The config, the domain registration and the origin state
    /// the mock already wrote are all on disk, so the new engine picks up the
    /// same team domain; the token-store directory is the empty one the
    /// harness created, which is what "connected nothing yet" means here and
    /// is why no keychain is ever touched.
    async fn share_personally(&mut self, agent_identity: Option<&str>) {
        let config_path = self.root.join("config.yaml");
        let mut cfg: GlobalConfig = crystalline_core::config::load_yaml(&config_path).unwrap();
        let github = cfg.github.get_or_insert_with(GitHubConfig::default);
        github.enabled = Some(true);
        github.share_identity = Some("personal".to_string());
        github.agent_identity = agent_identity.map(str::to_string);
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        self.engine = Arc::new(
            Engine::new(
                Arc::new(StoreLock::new(store)),
                cfg,
                None,
                Some(config_path),
            )
            .with_token_store_dir(self.root.join("token-store"))
            .with_origins_dir(self.root.join("origins"))
            .with_state_dir(self.root.join("state")),
        );
    }

    /// A raw newline-delimited JSON-RPC conversation over the same duplex
    /// transport the stdio bridge uses. The bytes are the subject here, so no
    /// rmcp client sits between the assertions and the wire.
    async fn stdio(&self) -> Wire {
        let (client_io, server_io) = tokio::io::duplex(1 << 18);
        let server = ServedSession::spawn(McpServer::new(self.engine.clone()), server_io);
        let (read, write) = tokio::io::split(client_io);
        Wire {
            write,
            lines: tokio::io::BufReader::new(read).lines(),
            server,
        }
    }

    /// Bind the daemon's real HTTP router on an ephemeral loopback port. The
    /// same construction `run_http` mounts, so the transport behaviour is the
    /// deployed one rather than a test-only assembly.
    async fn http(&self) -> std::net::SocketAddr {
        let auth = Arc::new(
            crystalline_service::rest::AuthStore::open(&self.root.join("web-auth.db"))
                .await
                .unwrap(),
        );
        let router = http_router(
            self.engine.clone(),
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            &[],
            auth,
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
        addr
    }
}

struct Wire {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    /// The server half, waited on once the first message that chooses the
    /// lifecycle was answered (an `initialize` or a complete modern request,
    /// never a `server/discover` on its own; see `support::mcp_session`) and
    /// kept alive for the rest of the conversation.
    server: ServedSession<McpServer>,
}

impl Wire {
    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.write.write_all(line.as_bytes()).await.unwrap();
        self.write.flush().await.unwrap();
    }

    /// The next message the server sends, or `None` if it stays silent.
    async fn recv(&mut self) -> Option<Value> {
        match tokio::time::timeout(Duration::from_millis(1500), self.lines.next_line()).await {
            Ok(Ok(Some(line))) => Some(serde_json::from_str(&line).unwrap()),
            _ => None,
        }
    }

    /// Send the session opener and read its answer.
    async fn open(&mut self, message: Value) -> Value {
        self.exchange(message, "the opener was answered").await
    }

    /// Send a request on an open session and read its answer.
    async fn call(&mut self, message: Value) -> Value {
        self.exchange(message, "the request was answered").await
    }

    /// Send `message`, read its answer, and collect the running service the
    /// start-up loop hands back once `message` chose the lifecycle.
    async fn exchange(&mut self, message: Value, answered: &str) -> Value {
        let chooses = !self.server.is_started() && chooses_lifecycle(&message);
        self.send(message).await;
        let answer = self.recv().await.expect(answered);
        if chooses {
            self.server.started().await;
        }
        answer
    }
}

/// The `_meta` a modern request carries: the two `DRAFT_REQUIRED_KEYS`
/// (rmcp 3.1.2 `model/meta.rs:400-403`) plus the optional `clientInfo` this
/// server reads for write provenance and for nothing else.
fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": ERA,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "modern-era-test", "version": "9.9.9" },
    })
}

fn request(id: u32, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// A legacy `initialize` at [`LEGACY`].
fn legacy_initialize(id: u32) -> Value {
    request(
        id,
        "initialize",
        json!({
            "protocolVersion": LEGACY,
            "capabilities": {},
            "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
        }),
    )
}

/// A modern request: the method, its parameters and the era's `_meta`.
fn modern(id: u32, method: &str, mut params: Value) -> Value {
    params["_meta"] = modern_meta();
    request(id, method, params)
}

/// [`modern_meta`] from a client that can put a question to its user: the same
/// two required keys, with an `elicitation` capability declared beside them.
///
/// Capabilities travel per request in this era rather than per session
/// (`RequestContext::client_capabilities` reads `_meta` first and reads only
/// `_meta` once the metadata latch is armed, rmcp 3.1.2 `service.rs:1243-1251`),
/// so one connection can send both shapes and the two halves of the gate are
/// testable against the same server.
fn eliciting_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": ERA,
        "io.modelcontextprotocol/clientCapabilities": { "elicitation": { "form": {} } },
        "io.modelcontextprotocol/clientInfo": { "name": "modern-era-test", "version": "9.9.9" },
    })
}

/// A modern request from an eliciting client.
fn eliciting(id: u32, method: &str, mut params: Value) -> Value {
    params["_meta"] = eliciting_meta();
    request(id, method, params)
}

/// The three fields SEP-2549 and SEP-2322 put on a complete result for a
/// modern peer. `ttlMs: 0` and `cacheScope: "public"` are what rmcp's own
/// `#[tool_handler]` emits (`rmcp-macros-3.1.2/src/tool_handler.rs:79-81`), so
/// a hand-written endpoint and a generated one are indistinguishable here.
fn assert_hinted(label: &str, result: &Value) {
    assert_eq!(
        result["resultType"],
        json!("complete"),
        "{label} carries the SEP-2322 discriminator: {result}"
    );
    assert_eq!(result["ttlMs"], json!(0), "{label} carries ttlMs: {result}");
    assert_eq!(
        result["cacheScope"],
        json!("public"),
        "{label} carries cacheScope: {result}"
    );
}

// --- stdio ------------------------------------------------------------------

/// **A modern client is served with no handshake at all.**
///
/// The 2026-07-28 schema has no `initialize` and no `InitializeResult`
/// (`grep -i initialize schema.ts` returns zero hits). rmcp's stdio init loop
/// implements that: a first message that is not `initialize` and carries both
/// required `_meta` keys is dispatched inline, answered, and the session
/// continues (`service/server.rs:527-556`). Before this revision was
/// advertised the same request was answered `-32022` instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_client_is_served_with_no_handshake_at_all() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let answer = wire.open(modern(1, "tools/list", json!({}))).await;
    assert_eq!(answer["id"], json!(1));
    let tools = answer["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tool list in {answer}"));
    assert_eq!(
        tools.len(),
        24,
        "a default install's list, unchanged by the era"
    );
    assert_hinted("tools/list", &answer["result"]);
}

/// Discovery is the era's only onboarding channel, and it carries the routing
/// block plus the caching hints rmcp's own `DiscoverResult::from_server_info`
/// sets (`ttl_ms: 0`, `cache_scope: Private`, `model.rs:1258-1263`).
///
/// `supportedVersions` is the other half of the answer, and it is what a
/// dual-era client reads to decide which revision to speak: it now names the
/// era, which is exactly what this task changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_carries_the_routing_block_and_names_the_era() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let answer = wire.open(modern(1, "server/discover", json!({}))).await;
    let result = &answer["result"];
    assert!(
        result["instructions"]
            .as_str()
            .is_some_and(|s| s.starts_with("CRYSTALLINE KNOWLEDGE ROUTING")),
        "the modern era's onboarding path carries the block: {answer}"
    );
    assert!(
        result["instructions"]
            .as_str()
            .is_some_and(|s| s.contains("- eng: Route here for eng questions")),
        "and the block is the live one: {answer}"
    );
    let versions: Vec<&str> = result["supportedVersions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(
        versions.contains(&ERA),
        "a probing client is told the era is available: {versions:?}"
    );
    assert_eq!(result["resultType"], json!("complete"));
    assert_eq!(result["ttlMs"], json!(0));
    assert_eq!(
        result["cacheScope"],
        json!("private"),
        "discover is private because the block follows this deployment's \
         configuration (rmcp sets it, model.rs:1262)"
    );
}

/// **The caching MUST, over the wire, for all six operations.**
///
/// `/server/utilities/caching`: "Servers MUST include caching hints on results
/// with `resultType: "complete"` returned by the following operations:
/// `server/discover`, `tools/list`, `prompts/list`, `resources/list`,
/// `resources/templates/list`, `resources/read`." `tests/mcp/mcp_cache_hints.rs`
/// proves the same six by calling the handler methods with a fabricated
/// context, which was the only way to reach a modern peer before the era was
/// advertised. This is the leg it could not run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_operation_the_caching_must_names_carries_its_hints_over_stdio() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    // The opener also arms the metadata latch, so every request after it is
    // dispatched on the modern path.
    let discovered = wire.open(modern(1, "server/discover", json!({}))).await;
    assert_eq!(discovered["result"]["ttlMs"], json!(0));

    for (id, method, params) in [
        (2, "tools/list", json!({})),
        (3, "prompts/list", json!({})),
        (4, "resources/list", json!({})),
        (5, "resources/templates/list", json!({})),
        (
            6,
            "resources/read",
            json!({ "uri": "skill://crystalline-routing/SKILL.md" }),
        ),
    ] {
        let answer = wire.call(modern(id, method, params)).await;
        assert!(
            answer["error"].is_null(),
            "{method} is served to a modern peer: {answer}"
        );
        assert_hinted(method, &answer["result"]);
    }
}

/// A modern peer finds the skills extension in discovery and lists and gets
/// skills on the modern path. Both answers are private: they vary by caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_peer_lists_and_gets_skills() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let discover = wire.open(modern(1, "server/discover", json!({}))).await;
    assert!(
        discover["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/skills"]["directoryRead"]
            == json!(true),
        "{discover}"
    );
    let list = wire.call(modern(2, "skills/list", json!({}))).await;
    assert!(list["error"].is_null(), "{list}");
    assert_eq!(list["result"]["resultType"], json!("complete"), "{list}");
    assert_eq!(list["result"]["cacheScope"], json!("private"), "{list}");
    let get = wire
        .call(modern(
            3,
            "skills/get",
            json!({ "uri": "skill://builtin/crystalline-routing/SKILL.md" }),
        ))
        .await;
    assert_eq!(
        get["result"]["skill"]["uri"],
        json!("skill://builtin/crystalline-routing/SKILL.md"),
        "{get}"
    );
    assert_eq!(get["result"]["cacheScope"], json!("private"), "{get}");
}

/// The legacy contrast, on the same binary and the same handler: a peer below
/// the era carries none of the three fields.
///
/// **A guard rather than a red**: it passes before and after the era is
/// advertised, and its job is to fail if the hints are ever emitted
/// unconditionally instead of for the peers the revision defines them for. They are 2026-07-28 wire shape,
/// so emitting them to a 2025-11-25 client would be inventing a shape that
/// revision has no field for. rmcp strips all three itself below the era since 3.12.0
/// (`handler/server.rs`, `strip_cache_hints_for_legacy_peer`; before that only
/// `resultType`), and our own gate withholds them too, belt and braces.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_peer_on_the_same_binary_is_handed_none_of_it() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let handshake = wire
        .open(request(
            1,
            "initialize",
            json!({
                "protocolVersion": LEGACY,
                "capabilities": {},
                "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
            }),
        ))
        .await;
    assert_eq!(handshake["result"]["protocolVersion"], json!(LEGACY));

    for (id, method) in [(2, "tools/list"), (3, "resources/list")] {
        let answer = wire.call(request(id, method, json!({}))).await;
        let result = answer["result"].as_object().unwrap();
        for field in ["resultType", "ttlMs", "cacheScope"] {
            assert!(
                !result.contains_key(field),
                "{method} carries no {field} for a legacy peer: {answer}"
            );
        }
    }
}

/// **V4 on the wire: `ping` is removed, and we inherit the removal.**
///
/// rmcp answers `method_not_found` unless the request is on the legacy
/// lifecycle (`handler/server.rs:112-118`); we implement no `ping` at all, so
/// there is nothing of ours in this behaviour beyond which era a peer is on.
/// Both halves are asserted, because a removal that also broke the legacy era
/// would be a regression rather than conformance.
///
/// The modern `ping` follows a first complete modern request on purpose: that
/// request is what puts the connection on the modern lifecycle. Since rmcp
/// 3.5.1 a `server/discover` does not, and a `ping` before the first modern
/// request is answered by rmcp's start-up loop instead, which
/// `a_ping_straight_after_discover_is_answered_by_rmcps_start_up_loop` pins.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ping_is_removed_for_a_modern_peer_and_still_answered_for_a_legacy_one() {
    let h = Harness::new().await;

    let mut modern_wire = h.stdio().await;
    modern_wire
        .open(modern(1, "server/discover", json!({})))
        .await;
    let listed = modern_wire.call(modern(2, "tools/list", json!({}))).await;
    assert!(
        listed["result"]["tools"].is_array(),
        "the first modern request is served: {listed}"
    );
    let refused = modern_wire.call(modern(3, "ping", json!({}))).await;
    assert_eq!(
        refused["error"]["code"],
        json!(-32601),
        "ping is gone from the era: {refused}"
    );

    let mut legacy_wire = h.stdio().await;
    legacy_wire
        .open(request(
            1,
            "initialize",
            json!({
                "protocolVersion": LEGACY,
                "capabilities": {},
                "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
            }),
        ))
        .await;
    let answered = legacy_wire.call(request(2, "ping", json!({}))).await;
    assert!(
        answered["error"].is_null() && answered["result"].is_object(),
        "a legacy peer keeps ping: {answered}"
    );
}

/// The refusal both missing-`_meta` tests below expect, naming both keys.
const MISSING_META: &str = "request _meta is missing or has malformed required fields: \
                            io.modelcontextprotocol/protocolVersion, \
                            io.modelcontextprotocol/clientCapabilities";

/// A request that omits a required `_meta` key on a connection whose latch is
/// armed is refused `-32602`, and the message names both keys.
///
/// The message text is asserted rather than the code alone: a bare code can be
/// produced by a malformed request for reasons that have nothing to do with
/// the lifecycle, which is the trap this program recorded at Task 4.
///
/// The latch is armed by a first complete modern request, not by the discover:
/// since rmcp 3.5.1 a discover leaves the connection open to either lifecycle,
/// and the same refusal then comes from rmcp's start-up loop instead
/// (`a_request_missing_its_meta_straight_after_discover_is_refused_by_rmcps_start_up_loop`).
/// Without the modern request first this test would pass on a connection whose
/// latch was never armed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_missing_its_required_meta_is_refused_with_invalid_params() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let opened = wire.open(modern(1, "server/discover", json!({}))).await;
    assert!(
        opened["result"]["instructions"].is_string(),
        "the discover is answered: {opened}"
    );
    // The first complete modern request has to be *answered*, not merely
    // accepted: rmcp refuses an unadvertised version `-32022` from its start-up
    // loop without choosing a lifecycle, so only a served request proves the
    // latch is armed.
    let listed = wire.call(modern(2, "tools/list", json!({}))).await;
    assert!(
        listed["result"]["tools"].is_array(),
        "the connection is a modern one: {listed}"
    );

    let refused = wire.call(request(3, "tools/list", json!({}))).await;
    assert_eq!(refused["error"]["code"], json!(-32602), "{refused}");
    assert_eq!(
        refused["error"]["message"],
        json!(MISSING_META),
        "{refused}"
    );
}

/// **What rmcp 3.5.1 changed: a discover chooses no lifecycle.** A `ping`
/// straight after `server/discover`, before any modern request, is answered
/// `{}` by rmcp's start-up loop, which answers a pre-handshake `ping` whatever
/// its `_meta` says. The era's removal of `ping` therefore holds only once a
/// first modern request has put the connection on the modern lifecycle
/// (`ping_is_removed_for_a_modern_peer_and_still_answered_for_a_legacy_one`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ping_straight_after_discover_is_answered_by_rmcps_start_up_loop() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    wire.open(modern(1, "server/discover", json!({}))).await;
    let answered = wire.call(modern(2, "ping", json!({}))).await;
    assert_eq!(answered["result"], json!({}), "{answered}");
    assert!(answered["error"].is_null(), "{answered}");
    assert!(
        !wire.server.rmcp_returned(),
        "and rmcp is still in its start-up loop, on neither lifecycle"
    );
    let handshake = wire.call(legacy_initialize(3)).await;
    assert_eq!(
        handshake["result"]["protocolVersion"],
        json!(LEGACY),
        "so a legacy handshake is still open to it: {handshake}"
    );
}

/// The start-up loop's half of the missing-`_meta` refusal: a `tools/list`
/// without `_meta` straight after `server/discover` is refused `-32602` with
/// the same message, by rmcp's start-up loop rather than by an armed latch, and
/// the connection stays open to either lifecycle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_missing_its_meta_straight_after_discover_is_refused_by_rmcps_start_up_loop() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    wire.open(modern(1, "server/discover", json!({}))).await;
    let refused = wire.call(request(2, "tools/list", json!({}))).await;
    assert_eq!(refused["error"]["code"], json!(-32602), "{refused}");
    assert_eq!(
        refused["error"]["message"],
        json!(MISSING_META),
        "{refused}"
    );
    assert!(
        !wire.server.rmcp_returned(),
        "the refusal chose no lifecycle: rmcp is still in its start-up loop"
    );
    let handshake = wire.call(legacy_initialize(3)).await;
    assert_eq!(
        handshake["result"]["protocolVersion"],
        json!(LEGACY),
        "so a legacy handshake is still open to it: {handshake}"
    );
}

/// A notification after `server/discover` and before the first modern request
/// is dropped by rmcp's start-up loop, and the session carries on: the loop
/// stays on neither lifecycle (a `ping` is still answered `{}` from it), and
/// the first complete modern request is answered and chooses the modern one.
/// From rmcp 3.5.1 to 3.12.0 the loop accepted only requests and ended the
/// session with `ExpectedInitializeRequest`; since 3.12.1 (#1506) it drops the
/// notification, because before the first request there is nothing for it to
/// act on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_notification_straight_after_discover_is_dropped_and_the_stdio_session_carries_on() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    wire.open(modern(1, "server/discover", json!({}))).await;
    wire.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await;
    let pinged = wire.call(modern(2, "ping", json!({}))).await;
    assert_eq!(pinged["id"], json!(2), "{pinged}");
    assert_eq!(pinged["result"], json!({}), "{pinged}");
    assert!(
        !wire.server.rmcp_returned(),
        "the notification chose no lifecycle: rmcp is still in its start-up loop"
    );
    let listed = wire.call(modern(3, "tools/list", json!({}))).await;
    assert_eq!(listed["id"], json!(3), "{listed}");
    assert_hinted("tools/list", &listed["result"]);
    assert!(
        wire.server.rmcp_returned(),
        "the first complete modern request chose the modern lifecycle"
    );
}

/// The tool list does not move across a `configure` that flips a setting the
/// list used to depend on, and both readings carry their hints.
///
/// `skills.serve` is the case: it is `configure`-settable and it once shaped
/// three lists live, so a flip moved them on the very connection that made the
/// call. The effective value is snapshotted while the engine is built
/// (`Engine::skills_serve`), so the write applies at the next daemon start and
/// nothing on this connection moves. `github.enabled` is deliberately not this
/// test's subject - that one does move the list, on purpose, and
/// `enabling_github_through_configure_makes_the_six_appear_on_the_next_list`
/// below is where it is pinned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tool_list_does_not_move_across_a_configure_for_a_modern_client() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let before = wire.open(modern(1, "tools/list", json!({}))).await;
    assert_hinted("tools/list", &before["result"]);

    let configured = wire
        .call(modern(
            2,
            "tools/call",
            json!({ "name": "configure", "arguments": { "set": { "skills.serve": "false" } } }),
        ))
        .await;
    let text = configured["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    let snapshot: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let written = snapshot["settings"]
        .as_array()
        .unwrap_or_else(|| panic!("no settings snapshot in {configured}"))
        .iter()
        .find(|s| s["key"] == json!("skills.serve"))
        .unwrap_or_else(|| panic!("skills.serve is not in the snapshot: {configured}"))
        .clone();
    assert_eq!(
        written["value"],
        json!("false"),
        "the write has to land, or the invariance below proves nothing: {configured}"
    );

    let after = wire.call(modern(3, "tools/list", json!({}))).await;
    assert_eq!(
        before["result"]["tools"], after["result"]["tools"],
        "the list is the same on both sides of a configure"
    );
    assert_hinted("tools/list", &after["result"]);
}

/// A modern write records who asked for it, read from
/// `_meta.io.modelcontextprotocol/clientInfo`.
///
/// There is no handshake in this era, so on stdio `ctx.peer.peer_info()` is
/// `None`; without the `_meta` read every modern write would fall back to the
/// generic actor.
/// Reading `clientInfo` for provenance is what the specification intends it
/// for - what it forbids is changing *behaviour* on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_write_records_the_client_from_its_request_metadata() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let written = wire
        .open(modern(
            1,
            "tools/call",
            json!({
                "name": "write_engram",
                "arguments": {
                    "domain": "eng",
                    "title": "Provenance",
                    "content": "Who wrote this.",
                },
            }),
        ))
        .await;
    assert!(
        written["error"].is_null() && written["result"]["isError"] != json!(true),
        "the write succeeds: {written}"
    );

    let text = std::fs::read_to_string(h.root.join("eng/provenance.md")).unwrap();
    assert!(
        text.contains("generated: { by: modern-era-test/9.9.9, at: "),
        "the request metadata identity reaches generated.by: {text}"
    );
}

// --- streamable HTTP --------------------------------------------------------

/// One raw HTTP/1.1 POST, read for a bounded window. Mirrors
/// `tests/mcp/http_stream.rs`'s helper rather than sharing it, because an
/// integration test binary cannot reach another one's helpers.
async fn post(
    addr: std::net::SocketAddr,
    body: &str,
    version: Option<&str>,
    method: Option<&str>,
    name: Option<&str>,
    session_id: Option<&str>,
) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut head = "POST / HTTP/1.1\r\n\
         Host: 127.0.0.1\r\n\
         Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         Connection: close\r\n"
        .to_string();
    if let Some(version) = version {
        head.push_str(&format!("MCP-Protocol-Version: {version}\r\n"));
    }
    if let Some(method) = method {
        head.push_str(&format!("Mcp-Method: {method}\r\n"));
    }
    if let Some(name) = name {
        head.push_str(&format!("Mcp-Name: {name}\r\n"));
    }
    if let Some(id) = session_id {
        head.push_str(&format!("Mcp-Session-Id: {id}\r\n"));
    }
    let request = format!("{head}Content-Length: {}\r\n\r\n{body}", body.len());
    let _ = stream.write_all(request.as_bytes()).await;
    let _ = stream.flush().await;

    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut tmp)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
            _ => break,
        }
    }
    String::from_utf8_lossy_owned(buf)
}

/// A modern POST: the era's `_meta` in the body and the SEP-2243 standard
/// headers beside it, which rmcp requires from any client declaring this
/// revision (`validate_standard_headers`, `tower.rs:673-700`).
async fn modern_post(addr: std::net::SocketAddr, id: u32, method: &str, params: Value) -> String {
    let name = params
        .get("name")
        .or_else(|| params.get("uri"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let body = modern(id, method, params).to_string();
    post(addr, &body, Some(ERA), Some(method), name.as_deref(), None).await
}

/// [`modern_post`] from a client that can put a question to its user: the same
/// headers, with the elicitation capability declared in the body's `_meta`.
async fn eliciting_post(
    addr: std::net::SocketAddr,
    id: u32,
    method: &str,
    params: Value,
) -> String {
    let name = params
        .get("name")
        .or_else(|| params.get("uri"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let body = eliciting(id, method, params).to_string();
    post(addr, &body, Some(ERA), Some(method), name.as_deref(), None).await
}

fn head_of(raw: &str) -> String {
    raw.split("\r\n\r\n").next().unwrap_or(raw).to_string()
}

/// The first JSON-RPC payload in an SSE-framed or plain-JSON response.
fn payload(raw: &str) -> Value {
    let line = raw
        .lines()
        .map(|line| line.strip_prefix("data: ").unwrap_or(line).trim())
        .find(|line| line.starts_with('{'))
        .unwrap_or_else(|| panic!("no JSON-RPC payload in:\n{raw}"));
    serde_json::from_str(line).unwrap_or_else(|e| panic!("payload is not JSON ({e}):\n{line}"))
}

fn has_session_header(raw: &str) -> bool {
    raw.split("\r\n").any(|line| {
        line.split(':')
            .next()
            .is_some_and(|name| name.trim().eq_ignore_ascii_case("mcp-session-id"))
    })
}

/// **A modern peer is served over HTTP without a session, with its hints.**
///
/// No `Mcp-Session-Id` is presented and none is returned: rmcp inserts that
/// header at one site (`tower.rs:1911`) inside the legacy session branch, and
/// a request at this revision never reaches it. That is the deployment fact
/// SEP-2575 exists for - a team server behind a load balancer needs no session
/// affinity for these clients.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_request_over_http_is_served_statelessly_with_its_hints() {
    let h = Harness::new().await;
    let addr = h.http().await;

    for (id, method, params) in [
        (1, "tools/list", json!({})),
        (2, "prompts/list", json!({})),
        (3, "resources/list", json!({})),
        (4, "resources/templates/list", json!({})),
        (
            5,
            "resources/read",
            json!({ "uri": "skill://crystalline-routing/SKILL.md" }),
        ),
    ] {
        let raw = modern_post(addr, id, method, params).await;
        assert!(
            raw.starts_with("HTTP/1.1 200 OK"),
            "{method} is served at {ERA}:\n{}",
            head_of(&raw)
        );
        assert!(
            !has_session_header(&raw),
            "{method} gets no session id:\n{}",
            head_of(&raw)
        );
        let answer = payload(&raw);
        assert!(answer["error"].is_null(), "{method}: {answer}");
        assert_hinted(method, &answer["result"]);
    }
}

/// `server/discover` over HTTP answers the routing block. rmcp takes any
/// discover request on the stateless path (`tower.rs:1822`), so this is the
/// onboarding channel for a remote modern client - and it is a different code
/// path from the stdio one, which is why it is asserted separately.
///
/// A **bare** probe over HTTP is still the refusal `tests/mcp/http_stream.rs` pins
/// (`400 Session ID is required` since rmcp 3.6.0, `422` before):
/// it carries no `_meta`, so it is classified legacy and takes the session
/// branch. Over stdio the same probe is answered `-32602` by rmcp itself
/// (since 3.1.4, rust-sdk #1157); nothing on our side rewrites it any more, so
/// the two transports differ only in the shape of the refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_over_http_answers_the_routing_block() {
    let h = Harness::new().await;
    let addr = h.http().await;

    let raw = modern_post(addr, 1, "server/discover", json!({})).await;
    assert!(
        raw.starts_with("HTTP/1.1 200 OK"),
        "discover is served:\n{}",
        head_of(&raw)
    );
    assert!(!has_session_header(&raw), "and needs no session");
    let answer = payload(&raw);
    assert!(
        answer["result"]["instructions"]
            .as_str()
            .is_some_and(|s| s.starts_with("CRYSTALLINE KNOWLEDGE ROUTING")),
        "{answer}"
    );
}

/// **The HTTP subscription path, running for the first time.**
///
/// `subscriptions/listen` is refused `method not found` while a request is
/// classified legacy (`handler/server.rs:147-150`), and nothing on the
/// streamable-HTTP path arms the metadata latch, so before the era was
/// advertised this request could not be anything but legacy there. Now it can.
///
/// The two server MUSTs are rmcp's (`SubscriptionContext::establish`,
/// `service/server.rs:337-375`): the acknowledgment is the first message on
/// the stream and it carries the subscription id in `_meta`. Nothing follows
/// it here because nothing moved a list during this request - the one mover is
/// a `configure` flipping `github.enabled`, and
/// `tests/mcp/mcp_subscriptions.rs::a_subscribed_client_is_told_when_the_tool_list_moves`
/// is where the announcement itself is pinned. This POST reads its stream once
/// and returns, so a second connection would be needed to make the flip land
/// while it is open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_http_subscription_stream_acknowledges_first_and_stays_silent() {
    let h = Harness::new().await;
    let addr = h.http().await;

    let raw = post(
        addr,
        &modern(
            1,
            "subscriptions/listen",
            json!({ "notifications": { "toolsListChanged": true } }),
        )
        .to_string(),
        Some(ERA),
        Some("subscriptions/listen"),
        None,
        None,
    )
    .await;
    assert!(
        raw.starts_with("HTTP/1.1 200 OK"),
        "the subscription stream opens:\n{}",
        head_of(&raw)
    );
    assert!(!has_session_header(&raw), "and it is sessionless");

    let events: Vec<Value> = raw
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line.trim()).unwrap())
        .collect();
    let first = events
        .first()
        .unwrap_or_else(|| panic!("no SSE event in:\n{raw}"));
    assert_eq!(
        first["method"],
        json!("notifications/subscriptions/acknowledged"),
        "the acknowledgment is the first message: {first}"
    );
    assert_eq!(
        first["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
        json!(1),
        "and it names the subscription: {first}"
    );
    assert!(
        events
            .iter()
            .skip(1)
            .all(|event| event["method"] != json!("notifications/tools/list_changed")),
        "nothing is pushed on the stream: {events:?}"
    );
}

/// **What a legacy-shaped handshake naming the era gets, recorded because it
/// is the one shape the era leaves ragged.**
///
/// A client using `initialize` while declaring 2026-07-28 is contradicting
/// itself: the handshake is deleted from that schema. rmcp 3.2.0 resolves the
/// contradiction in favour of the message actually sent - `is_legacy_request`
/// (`tower.rs:359-416`) routes any `InitializeRequest` through the session
/// branch before it looks at a version, and `negotiate_protocol_version`
/// (`service/server.rs:479`) answers with the newest revision that still has a
/// handshake. So the peer is served, as a legacy peer, with a session.
///
/// The era itself is unaffected and is reached the way the specification
/// provides for: an inline request carrying the SEP-2575 `_meta`, stateless,
/// on the same endpoint. Both halves are pinned below, so the behaviour is
/// known rather than discovered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handshake_declaring_the_era_is_served_as_a_legacy_session() {
    let h = Harness::new().await;
    let addr = h.http().await;

    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": ERA,
            "capabilities": {},
            "clientInfo": { "name": "modern-era-test", "version": "9.9.9" },
        },
    })
    .to_string();
    let raw = post(addr, &body, None, None, None, None).await;
    assert!(
        raw.starts_with("HTTP/1.1 200 OK"),
        "the era is no longer refused at the handshake:\n{}",
        head_of(&raw)
    );
    let answer = payload(&raw);
    let newest_handshake = crystalline_service::mcp::newest_legacy_handshake_version();
    assert_eq!(
        answer["result"]["protocolVersion"],
        json!(newest_handshake.as_str()),
        "the era has no handshake, so one is answered with the newest that has: {answer}"
    );
    assert!(
        has_session_header(&raw),
        "an initialize is legacy whatever it names, so it gets a session:\n{}",
        head_of(&raw)
    );

    // The era's own request shape works on the same endpoint, with no session.
    let served = modern_post(addr, 2, "tools/list", json!({})).await;
    assert!(served.starts_with("HTTP/1.1 200 OK"));
    assert!(payload(&served)["result"]["tools"].is_array());

    // A legacy-shaped follow-up asks for the session branch without
    // presenting the session it was just given.
    let bare = post(
        addr,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#,
        None,
        None,
        None,
        None,
    )
    .await;
    // `400 Session ID is required` since rmcp 3.6.0 (#1377); 3.5.0 answered
    // `422 Unexpected message, expect initialize request`.
    assert!(
        bare.starts_with("HTTP/1.1 400 Bad Request"),
        "a bare follow-up has no session to present:\n{}",
        head_of(&bare)
    );
    assert!(
        bare.contains("Session ID is required"),
        "{}",
        head_of(&bare)
    );
}

// --- a delete never asks ------------------------------------------------------
//
// Only `remove_domain` and `discard_changes` put a question to the person
// (SEP-2322 MRTR). Everywhere else the agent's call is the go-ahead, so a
// delete runs on the first call for every peer: one that can elicit, one that
// cannot and a legacy one alike.

/// The arguments that delete the engram the helper below writes.
fn delete_doomed(responses: Option<Value>) -> Value {
    let mut params = json!({
        "name": "delete_engram",
        "arguments": { "domain": "eng", "identifier": "doomed" },
    });
    if let Some(responses) = responses {
        params["inputResponses"] = responses;
    }
    params
}

/// The client's answer to the `confirm` question, as an `ElicitResult`.
fn answer(action: &str, confirm: bool) -> Value {
    json!({ "confirm": { "action": action, "content": { "confirm": confirm } } })
}

/// Open a modern connection by writing the engram the delete tests kill, and
/// hand back both the connection and the file that must still be there.
async fn doomed_engram(h: &Harness) -> (Wire, std::path::PathBuf) {
    let mut wire = h.stdio().await;
    let written = wire
        .open(modern(
            1,
            "tools/call",
            json!({
                "name": "write_engram",
                "arguments": {
                    "domain": "eng",
                    "title": "Doomed",
                    "content": "Delete me.",
                },
            }),
        ))
        .await;
    assert!(
        written["error"].is_null() && written["result"]["isError"] != json!(true),
        "the engram to delete has to exist first: {written}"
    );
    let path = h.root.join("eng/doomed.md");
    assert!(path.exists(), "the write landed on disk");
    (wire, path)
}

/// An eliciting modern peer is never asked about a delete: the agent's call is
/// the go-ahead, so the engram goes on the first call and no question comes
/// back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_delete_runs_in_round_one_with_no_question() {
    let h = Harness::new().await;
    let (mut wire, path) = doomed_engram(&h).await;

    let done = wire
        .call(eliciting(2, "tools/call", delete_doomed(None)))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the delete runs on the first call: {done}"
    );
    assert_eq!(
        done["result"]["resultType"],
        json!("complete"),
        "an ordinary complete result, not a question: {done}"
    );
    assert!(
        done["result"]["inputRequests"].is_null(),
        "nothing is asked: {done}"
    );
    assert!(!path.exists(), "the engram is gone: {}", path.display());
}

/// An answer an eliciting peer sends along unasked is not read: a stale
/// decline beside the call does not stop the delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_decline_beside_an_eliciting_delete_is_not_read() {
    let h = Harness::new().await;
    let (mut wire, path) = doomed_engram(&h).await;

    let done = wire
        .call(eliciting(
            2,
            "tools/call",
            delete_doomed(Some(answer("decline", false))),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the decline nobody asked for changes nothing: {done}"
    );
    assert!(!path.exists(), "the engram is gone: {}", path.display());
}

/// A modern peer that declared no elicitation capability gets 0.15.0's
/// behaviour: the delete happens on the first call, with no round at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_peer_without_elicitation_deletes_immediately() {
    let h = Harness::new().await;
    let (mut wire, path) = doomed_engram(&h).await;

    let done = wire
        .call(modern(2, "tools/call", delete_doomed(None)))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the delete runs on the first call: {done}"
    );
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "a peer that cannot answer a question is not asked one: {done}"
    );
    assert!(!path.exists(), "the engram is gone: {}", path.display());
}

/// A legacy peer is served byte for byte what it was before: no `resultType`
/// at all, and the delete on the first call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_peer_deletes_immediately_with_no_input_required() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let handshake = wire
        .open(request(
            1,
            "initialize",
            json!({
                "protocolVersion": LEGACY,
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
            }),
        ))
        .await;
    assert_eq!(handshake["result"]["protocolVersion"], json!(LEGACY));

    let written = wire
        .call(request(
            2,
            "tools/call",
            json!({
                "name": "write_engram",
                "arguments": {
                    "domain": "eng",
                    "title": "Doomed",
                    "content": "Delete me.",
                },
            }),
        ))
        .await;
    assert!(
        written["error"].is_null() && written["result"]["isError"] != json!(true),
        "the write lands: {written}"
    );
    let path = h.root.join("eng/doomed.md");
    assert!(path.exists());

    let done = wire
        .call(request(3, "tools/call", delete_doomed(None)))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the delete runs on the first call: {done}"
    );
    assert!(
        !done["result"]
            .as_object()
            .unwrap()
            .contains_key("resultType"),
        "a legacy result carries no discriminator: {done}"
    );
    assert!(!path.exists(), "the engram is gone: {}", path.display());
}

/// **A peer that cannot elicit is not half-served: its answers are not read at
/// all.**
///
/// Both shapes can put an `inputResponses` object on the wire - the field is
/// ordinary `tools/call` parameters at every revision rmcp parses - and a
/// decline nobody asked for changes nothing, exactly as it changes nothing for
/// an eliciting peer (`a_stale_decline_beside_an_eliciting_delete_is_not_read`).
/// Reading the answer whenever one is present would let a client veto its own
/// calls, which is a different contract than the one shipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_from_a_gate_excluded_peer_are_ignored() {
    // A modern peer that declared no elicitation capability.
    let h = Harness::new().await;
    let (mut wire, path) = doomed_engram(&h).await;
    let done = wire
        .call(modern(
            2,
            "tools/call",
            delete_doomed(Some(answer("decline", false))),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the unasked-for decline is not read as a refusal: {done}"
    );
    assert!(
        !path.exists(),
        "and the delete ran on the first call: {}",
        path.display()
    );

    // A legacy peer, which cannot be asked whatever it declares.
    let h = Harness::new().await;
    let mut wire = h.stdio().await;
    let handshake = wire
        .open(request(
            1,
            "initialize",
            json!({
                "protocolVersion": LEGACY,
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
            }),
        ))
        .await;
    assert_eq!(handshake["result"]["protocolVersion"], json!(LEGACY));
    let written = wire
        .call(request(
            2,
            "tools/call",
            json!({
                "name": "write_engram",
                "arguments": {
                    "domain": "eng",
                    "title": "Doomed",
                    "content": "Delete me.",
                },
            }),
        ))
        .await;
    assert!(
        written["error"].is_null() && written["result"]["isError"] != json!(true),
        "the write lands: {written}"
    );
    let path = h.root.join("eng/doomed.md");
    assert!(path.exists());

    let done = wire
        .call(request(
            3,
            "tools/call",
            delete_doomed(Some(answer("decline", false))),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "a legacy answer is not read either: {done}"
    );
    assert!(
        !path.exists(),
        "and the legacy delete is unchanged: {}",
        path.display()
    );
}

/// **An eliciting peer keeps every delete a legacy peer has**, including the
/// one this verb exists as an escape hatch for: a stray file above the
/// attachment ceiling, which the walker skips and so never gives a row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_peer_can_still_delete_an_over_cap_attachment() {
    let h = Harness::new().await;
    let assets = h.root.join("eng/assets");
    std::fs::create_dir_all(&assets).unwrap();
    let over_cap = crystalline_core::MAX_ATTACHMENT_BYTES + 1;
    let stray = assets.join("big.png");
    std::fs::write(&stray, vec![0u8; over_cap as usize]).unwrap();

    let mut wire = h.stdio().await;
    let call = json!({
        "name": "delete_engram",
        "arguments": { "domain": "eng", "identifier": "assets/big.png" },
    });

    let done = wire.open(eliciting(1, "tools/call", call)).await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the oversized file is removed on the first call: {done}"
    );
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "{done}"
    );
    assert!(
        !stray.exists(),
        "the stray file is gone: {}",
        stray.display()
    );
}

/// **The same over the HTTP wire**, where a request is classified from its own
/// `_meta` on each call: an eliciting delete there runs on the first call too,
/// with no session and no question.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_delete_over_http_runs_in_round_one() {
    let h = Harness::new().await;
    let addr = h.http().await;

    let written = modern_post(
        addr,
        1,
        "tools/call",
        json!({
            "name": "write_engram",
            "arguments": {
                "domain": "eng",
                "title": "Doomed",
                "content": "Delete me.",
            },
        }),
    )
    .await;
    assert!(
        written.starts_with("HTTP/1.1 200 OK"),
        "the engram to delete has to exist first:\n{}",
        head_of(&written)
    );
    let path = h.root.join("eng/doomed.md");
    assert!(path.exists(), "the write landed on disk");

    let raw = eliciting_post(addr, 2, "tools/call", delete_doomed(None)).await;
    assert!(
        raw.starts_with("HTTP/1.1 200 OK"),
        "the call is served:\n{}",
        head_of(&raw)
    );
    let done = payload(&raw);
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "nothing is asked: {done}"
    );
    assert!(!path.exists(), "the engram is gone: {}", path.display());
}

// --- acknowledgments, recorded and taken back -------------------------------
//
// `set_frontmatter` on `evolve_ack` silences a finding, or resurfaces one, on
// the user's behalf. It runs on the first call like every other `edit_engram`
// operation, whatever the peer.

/// One `edit_engram` call assigning `value` to `evolve_ack` on `acked`.
fn ack_call(value: &str) -> Value {
    ack_call_on("acked", value)
}

/// The same call aimed at `identifier`.
fn ack_call_on(identifier: &str, value: &str) -> Value {
    json!({
        "name": "edit_engram",
        "arguments": {
            "domain": "eng",
            "identifier": identifier,
            "operation": "set_frontmatter",
            "key": "evolve_ack",
            "value": value,
        },
    })
}

/// The engine payload a tool result carries, as JSON.
fn payload_of(answer: &Value) -> Value {
    let text = answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// Open a connection by writing the engram the acknowledgment tests annotate.
async fn acked_engram(h: &Harness) -> (Wire, std::path::PathBuf) {
    let mut wire = h.stdio().await;
    let written = wire
        .open(modern(
            1,
            "tools/call",
            json!({
                "name": "write_engram",
                "arguments": {
                    "domain": "eng",
                    "title": "Acked",
                    "content": "A finding will be ruled intentional here.",
                },
            }),
        ))
        .await;
    assert!(
        written["error"].is_null() && written["result"]["isError"] != json!(true),
        "the engram to acknowledge has to exist first: {written}"
    );
    let path = h.root.join("eng/acked.md");
    assert!(path.exists(), "the write landed on disk");
    (wire, path)
}

/// An eliciting peer records an acknowledgment on the first call: the agent's
/// call is the go-ahead, so nothing is asked and the entry lands at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_ack_lands_in_round_one() {
    let h = Harness::new().await;
    let (mut wire, path) = acked_engram(&h).await;

    let done = wire
        .call(eliciting(
            2,
            "tools/call",
            ack_call_on("Acked", "V101 lineage citation, keep"),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the acknowledgment runs on the first call: {done}"
    );
    assert_eq!(
        done["result"]["resultType"],
        json!("complete"),
        "an ordinary complete result, not a question: {done}"
    );
    let entry = &payload_of(&done)["evolve_ack"];
    assert_eq!(entry["rule"], json!("V101"), "{done}");
    assert_eq!(entry["note"], json!("lineage citation, keep"), "{done}");

    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(
        on_disk.contains("evolve_ack") && on_disk.contains("V101"),
        "and it is in the frontmatter: {on_disk}"
    );
}

/// A call naming an engram nobody has errors on the first call, naming what
/// could not be found.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_ack_of_an_unknown_engram_errors_naming_it() {
    let h = Harness::new().await;
    let (mut wire, _path) = acked_engram(&h).await;

    let answered = wire
        .call(eliciting(
            2,
            "tools/call",
            ack_call_on("no-such-engram", "V101 lineage citation, keep"),
        ))
        .await;
    assert_ne!(
        answered["result"]["resultType"],
        json!("input_required"),
        "nothing is asked: {answered}"
    );
    assert!(
        !answered["error"].is_null(),
        "it errors instead: {answered}"
    );
    let message = answered["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("no-such-engram"),
        "and the error names what could not be found: {message}"
    );
}

/// The whole take-back on an eliciting peer: acknowledge, then remove, each on
/// its first call, and the receipt names the rule it resurfaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_unack_removes_in_round_one_and_reports_evolve_ack_removed() {
    let h = Harness::new().await;
    let (mut wire, path) = acked_engram(&h).await;

    let recorded = wire
        .call(eliciting(2, "tools/call", ack_call("V101 keep it")))
        .await;
    assert!(
        recorded["error"].is_null() && recorded["result"]["isError"] != json!(true),
        "the acknowledgment lands: {recorded}"
    );
    assert!(
        std::fs::read_to_string(&path).unwrap().contains("V101"),
        "it is in the file"
    );

    let done = wire
        .call(eliciting(3, "tools/call", ack_call("remove V101")))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the take-back runs on the first call: {done}"
    );
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "{done}"
    );
    assert_eq!(
        payload_of(&done)["evolve_ack_removed"],
        json!("V101"),
        "and the receipt names the rule: {done}"
    );
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("evolve_ack"),
        "the entry is gone from the file"
    );
}

/// **A removal of an acknowledgment that is no longer there fails loudly,
/// naming the rule**, rather than succeeding quietly on an engram that does
/// not carry the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_of_an_ack_that_is_gone_errors_naming_the_rule() {
    let h = Harness::new().await;
    let (mut wire, path) = acked_engram(&h).await;

    let recorded = wire
        .call(eliciting(2, "tools/call", ack_call("V101 keep it")))
        .await;
    assert!(
        recorded["error"].is_null() && recorded["result"]["isError"] != json!(true),
        "the acknowledgment lands: {recorded}"
    );
    let removed = wire
        .call(eliciting(3, "tools/call", ack_call("remove V101")))
        .await;
    assert_eq!(
        payload_of(&removed)["evolve_ack_removed"],
        json!("V101"),
        "the entry is genuinely gone: {removed}"
    );
    let before = std::fs::read(&path).unwrap();

    let answered = wire
        .call(eliciting(4, "tools/call", ack_call("remove V101")))
        .await;
    assert!(
        !answered["error"].is_null(),
        "a removal with nothing to remove is an error, not a quiet success: {answered}"
    );
    let message = answered["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("V101"), "and it names the rule: {message}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the file is untouched by the failed call: {}",
        path.display()
    );
}

/// Every other `edit_engram` operation runs on the first call too: an
/// eliciting peer editing a different frontmatter key is never asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_peer_edits_every_other_key_immediately() {
    let h = Harness::new().await;
    let (mut wire, path) = acked_engram(&h).await;

    let done = wire
        .call(eliciting(
            2,
            "tools/call",
            json!({
                "name": "edit_engram",
                "arguments": {
                    "domain": "eng",
                    "identifier": "acked",
                    "operation": "set_frontmatter",
                    "key": "status",
                    "value": "deprecated",
                },
            }),
        ))
        .await;
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "no edit asks: {done}"
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("status: deprecated"),
        "the edit landed"
    );
}

/// A legacy peer acknowledges on the first call and gets 0.15.0's receipt: the
/// `evolve_ack` entry, no discriminator, no round.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_peer_acks_immediately() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let handshake = wire
        .open(request(
            1,
            "initialize",
            json!({
                "protocolVersion": LEGACY,
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
            }),
        ))
        .await;
    assert_eq!(handshake["result"]["protocolVersion"], json!(LEGACY));

    let written = wire
        .call(request(
            2,
            "tools/call",
            json!({
                "name": "write_engram",
                "arguments": {
                    "domain": "eng",
                    "title": "Acked",
                    "content": "A finding will be ruled intentional here.",
                },
            }),
        ))
        .await;
    assert!(
        written["error"].is_null() && written["result"]["isError"] != json!(true),
        "the write lands: {written}"
    );

    let done = wire
        .call(request(
            3,
            "tools/call",
            ack_call("V101 lineage citation, keep"),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the acknowledgment runs on the first call: {done}"
    );
    assert!(
        !done["result"]
            .as_object()
            .unwrap()
            .contains_key("resultType"),
        "a legacy result carries no discriminator: {done}"
    );
    let entry = &payload_of(&done)["evolve_ack"];
    assert_eq!(entry["rule"], json!("V101"), "{done}");
    assert_eq!(entry["note"], json!("lineage citation, keep"), "{done}");

    // And the take-back is open to it too, prose-guided rather than asked.
    let removed = wire
        .call(request(4, "tools/call", ack_call("remove V101")))
        .await;
    assert_eq!(
        payload_of(&removed)["evolve_ack_removed"],
        json!("V101"),
        "{removed}"
    );
    assert!(
        !std::fs::read_to_string(h.root.join("eng/acked.md"))
            .unwrap()
            .contains("evolve_ack"),
        "the entry is gone"
    );
}

// --- a permalink collision, reported ------------------------------------------
//
// A collision is the engine's error for every peer, eliciting or not: it names
// the argument that would replace the engram, and the agent decides.

/// The body the first write lands, and the body every collision tries to land
/// over it. Different bytes, so "did the overwrite happen" is readable off
/// disk rather than inferred from a receipt.
const FIRST_BODY: &str = "The first body.";
const SECOND_BODY: &str = "The second body.";

/// One `write_engram` call landing `content` under the title `Taken`, with an
/// optional explicit overwrite.
fn write_taken(content: &str, overwrite: bool) -> Value {
    let mut arguments = json!({
        "domain": "eng",
        "title": "Taken",
        "content": content,
    });
    if overwrite {
        arguments["overwrite"] = json!(true);
    }
    json!({ "name": "write_engram", "arguments": arguments })
}

/// Open a modern connection by writing the engram every collision below lands
/// on, and hand back the connection and the file that must survive a cancel.
///
/// The opener is a plain modern write rather than an eliciting one so the
/// first write is never itself a round: nothing exists to collide with yet.
async fn taken_engram(h: &Harness) -> (Wire, std::path::PathBuf) {
    let mut wire = h.stdio().await;
    let written = wire
        .open(modern(1, "tools/call", write_taken(FIRST_BODY, false)))
        .await;
    assert!(
        written["error"].is_null() && written["result"]["isError"] != json!(true),
        "the engram to collide with has to exist first: {written}"
    );
    let path = h.root.join("eng/taken.md");
    assert!(path.exists(), "the write landed on disk");
    (wire, path)
}

/// An eliciting peer gets the same bare collision error every other peer
/// gets: no choice is offered, the error names the argument that would
/// replace the engram, and nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_collision_on_an_eliciting_peer_gets_the_bare_error() {
    let h = Harness::new().await;
    let (mut wire, path) = taken_engram(&h).await;
    let before = std::fs::read(&path).unwrap();

    let refused = wire
        .call(eliciting(2, "tools/call", write_taken(SECOND_BODY, false)))
        .await;
    assert!(
        refused["result"].is_null(),
        "no round and no result, the error: {refused}"
    );
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("already exists in domain")
            && message.contains("pass overwrite=true to replace"),
        "the collision is reported with its hint: {refused}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "nothing is written: {}",
        path.display()
    );
}

/// An eliciting peer that passes `overwrite` replaces the engram on the first
/// call, which is the one way a collision is settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explicit_overwrite_never_elicits() {
    let h = Harness::new().await;
    let (mut wire, path) = taken_engram(&h).await;

    let done = wire
        .call(eliciting(2, "tools/call", write_taken(SECOND_BODY, true)))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the write runs on the first call: {done}"
    );
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "a caller that asked for the overwrite is not asked about it: {done}"
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains(SECOND_BODY),
        "and the overwrite happened"
    );
}

/// A modern peer that declared no elicitation capability gets 0.15.0's
/// behaviour: the bare collision error, on the first call, with the hint.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_peer_without_elicitation_gets_the_bare_collision_error() {
    let h = Harness::new().await;
    let (mut wire, path) = taken_engram(&h).await;
    let before = std::fs::read(&path).unwrap();

    let refused = wire
        .call(modern(2, "tools/call", write_taken(SECOND_BODY, false)))
        .await;
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("already exists in domain")
            && message.contains("pass overwrite=true to replace"),
        "a peer that cannot answer a question is handed the error: {refused}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "and nothing was written"
    );
}

/// A legacy peer is served byte for byte what it was before, elicitation
/// capability or not: no round, and the collision error with its hint.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_collision_still_errors_with_the_overwrite_hint() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let handshake = wire
        .open(request(
            1,
            "initialize",
            json!({
                "protocolVersion": LEGACY,
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
            }),
        ))
        .await;
    assert_eq!(handshake["result"]["protocolVersion"], json!(LEGACY));

    let written = wire
        .call(request(2, "tools/call", write_taken(FIRST_BODY, false)))
        .await;
    assert!(
        written["error"].is_null() && written["result"]["isError"] != json!(true),
        "the first write lands: {written}"
    );
    let path = h.root.join("eng/taken.md");
    let before = std::fs::read(&path).unwrap();

    let refused = wire
        .call(request(3, "tools/call", write_taken(SECOND_BODY, false)))
        .await;
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("already exists in domain")
            && message.contains("pass overwrite=true to replace"),
        "the collision is reported, not negotiated: {refused}"
    );
    assert!(
        refused["result"].is_null(),
        "and there is no round to carry: {refused}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the existing engram is untouched"
    );
}

// --- a share never asks ------------------------------------------------------
//
// The agent's call to `share_changes` is the go-ahead, so every peer shares on
// the first call: one that can elicit, one that cannot and a legacy one.

/// A share call's params, optionally carrying an answer nobody asked for.
fn share_kb(responses: Option<Value>) -> Value {
    let mut params = json!({
        "name": "share_changes",
        "arguments": { "domain": "kb" },
    });
    if let Some(responses) = responses {
        params["inputResponses"] = responses;
    }
    params
}

/// Write one engram straight into the team domain's working tree, the way a
/// person editing files beside the agent would.
fn write_kb_engram(h: &Harness, path: &str, title: &str, permalink: &str, body: &str) {
    std::fs::write(
        h.root.join("kb").join(path),
        format!(
            "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - test\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n{body}\n"
        ),
    )
    .unwrap();
}

/// Edit one engram in the team domain so there is something to share.
fn edit_kb(h: &Harness) {
    write_kb_engram(h, "notes/a.md", "Alpha", "notes/a", "alpha, refined");
}

/// Edit one engram and put the domain's first proposal on the mock forge with
/// one eliciting call on a fresh connection. Returns the open wire (id 1 is
/// spent), the proposal's number and its branch, which is what a test needs
/// to amend the branch behind the agent's back.
async fn first_shared_proposal(h: &Harness) -> (Wire, u64, String) {
    edit_kb(h);
    let mut wire = h.stdio().await;
    let done = wire.open(eliciting(1, "tools/call", share_kb(None))).await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "proposed", "{body}");
    (
        wire,
        body["number"].as_u64().unwrap(),
        body["branch"].as_str().unwrap().to_string(),
    )
}

/// An eliciting peer shares on the first call: the agent's call is the
/// go-ahead, so no question comes back and the proposal is open on the forge
/// by the time the call answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_share_shares_in_round_one() {
    let (h, mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;

    let done = wire.open(eliciting(1, "tools/call", share_kb(None))).await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    assert_eq!(
        done["result"]["resultType"],
        json!("complete"),
        "an ordinary complete result, not a question: {done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "proposed", "{body}");
    assert!(
        mock.calls()
            .iter()
            .any(|c| c.starts_with("create_proposal:")),
        "the proposal is open on the forge: {:?}",
        mock.calls()
    );
}

/// On a stacking forge a second eliciting share opens its layer on the first
/// call, against the branch below it and grouped into a stack: a second pull
/// request, based on the layer below it rather than on the trunk, and a
/// `create_stack` linking the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_stacked_share_opens_the_layer_on_the_one_below_it() {
    let (h, mock) = Harness::team().await;
    mock.enable_stacks();
    let (mut wire, first, first_branch) = first_shared_proposal(&h).await;

    write_kb_engram(&h, "notes/b.md", "Beta", "notes/b", "beta");
    let done = wire.call(eliciting(2, "tools/call", share_kb(None))).await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "{done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        body["outcome"], "proposed",
        "a second proposal, not an update: {body}"
    );
    let second = body["number"].as_u64().unwrap();
    assert_ne!(second, first, "the layer below is left alone");
    assert_eq!(
        body["stack_position"],
        json!([2, 2]),
        "layer 2 of 2: {body}"
    );

    // The layer targets the branch below it, not the trunk, and the two were
    // grouped on the forge.
    assert_eq!(
        mock.proposal_base(second).as_deref(),
        Some(first_branch.as_str()),
        "the new layer is based on the one below it"
    );
    assert!(
        mock.calls()
            .contains(&format!("create_stack:[{first},{second}]")),
        "the chain is linked bottom first: {:?}",
        mock.calls()
    );
    let stack = body["stack_number"]
        .as_u64()
        .unwrap_or_else(|| panic!("the chain is linked: {body}"));
    let members: Vec<u64> = mock
        .stack(stack)
        .expect("the stack is in the registry")
        .members
        .iter()
        .map(|member| member.number)
        .collect();
    assert_eq!(members, vec![first, second]);
}

/// A second eliciting share on a forge that does not stack lands on the open
/// proposal in one call rather than opening a second one: same number, never
/// a duplicate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_eliciting_share_updates_the_same_proposal() {
    let (h, mock) = Harness::team().await;
    let (mut wire, number, _branch) = first_shared_proposal(&h).await;

    write_kb_engram(&h, "notes/b.md", "Beta", "notes/b", "beta");
    let done = wire.call(eliciting(2, "tools/call", share_kb(None))).await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "updated", "{body}");
    assert_eq!(
        body["proposal"]["number"].as_u64(),
        Some(number),
        "the same proposal, not a duplicate: {body}"
    );
    assert!(
        mock.calls()
            .iter()
            .any(|c| c.starts_with("update_proposal:")),
        "the open proposal was patched: {:?}",
        mock.calls()
    );
}

/// A diverged proposal is reported on the first call: the share cannot
/// proceed at all until the user settles the review on GitHub or withdraws,
/// and the guidance that names both ways out reaches the caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_diverged_proposal_answers_round_one_with_guidance() {
    let (h, mock) = Harness::team().await;
    let (mut wire, number, branch) = first_shared_proposal(&h).await;

    // A reviewer pushes a commit onto the proposal branch.
    let amended = mock.add_commit(
        [(
            "MANIFEST.md".to_string(),
            b"---\ntype: manifest\ntitle: kb\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# kb\n\n## Scope\n\n- Everything, reviewed\n\n## When to Use\n\n- Always\n".to_vec(),
        )]
        .into_iter()
        .collect(),
    );
    mock.set_branch(&branch, &amended);
    write_kb_engram(&h, "notes/c.md", "Gamma", "notes/c", "gamma");

    // Everything the forge was told before the diverged round, so the
    // assertion below is about this round rather than about the share that
    // legitimately opened the proposal.
    let before = mock.calls().len();

    let done = wire.call(eliciting(3, "tools/call", share_kb(None))).await;
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "a share that cannot proceed is reported, not negotiated: {done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "proposal_diverged", "{body}");
    assert_eq!(body["proposal"]["number"].as_u64(), Some(number), "{body}");
    let guidance = body["guidance"].as_str().unwrap_or_default();
    assert!(
        guidance.contains("withdraw") && guidance.contains("GitHub"),
        "both ways out are named: {guidance}"
    );

    let during = &mock.calls()[before..];
    assert!(
        !during
            .iter()
            .any(|c| c.starts_with("create_") || c.starts_with("update_")),
        "the diverged round publishes nothing: {during:?}"
    );
}

/// An answer an eliciting peer sends along unasked is not read: a stale
/// decline beside the call does not stop the share.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_decline_beside_an_eliciting_share_is_not_read() {
    let (h, mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;

    let done = wire
        .open(eliciting(
            1,
            "tools/call",
            share_kb(Some(answer("decline", false))),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the decline nobody asked for changes nothing: {done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "proposed", "{body}");
    assert!(
        mock.calls()
            .iter()
            .any(|c| c.starts_with("create_proposal:")),
        "{:?}",
        mock.calls()
    );
}

/// A modern peer that declared no elicitation capability shares on the first
/// call, exactly as it did before the round existed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_eliciting_modern_share_is_single_round() {
    let (h, _mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let done = wire.open(modern(1, "tools/call", share_kb(None))).await;
    assert!(done["error"].is_null(), "{done}");
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "proposed", "one round, shared: {body}");
}

/// A legacy peer is served byte for byte what it was before, elicitation
/// capability declared or not: the share happens on the first call and the
/// result carries no `resultType` at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_share_is_single_round_with_no_input_required() {
    let (h, _mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;

    let handshake = wire
        .open(request(
            1,
            "initialize",
            json!({
                "protocolVersion": LEGACY,
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
            }),
        ))
        .await;
    assert_eq!(handshake["result"]["protocolVersion"], json!(LEGACY));

    let done = wire.call(request(2, "tools/call", share_kb(None))).await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    assert!(
        done["result"]["resultType"].is_null(),
        "a legacy result carries no discriminator: {done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "proposed", "{body}");
}

/// A share that would write nothing is answered in round one rather than
/// asked about: there is no decision for the user to make.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_to_share_answers_round_one_without_a_question() {
    let (h, _mock) = Harness::team().await;
    // No edit: the tree matches the origin.
    let mut wire = h.stdio().await;
    let done = wire.open(eliciting(1, "tools/call", share_kb(None))).await;
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "nothing to confirm: {done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "nothing_to_share", "{body}");
}

/// The same over streamable HTTP, which reaches the modern dispatch by a
/// different route than stdio does: one call, shared.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_share_over_http_shares_in_one_call() {
    let (h, _mock) = Harness::team().await;
    edit_kb(&h);
    let addr = h.http().await;
    let raw = eliciting_post(addr, 1, "tools/call", share_kb(None)).await;
    assert!(raw.starts_with("HTTP/1.1 200 OK"), "{}", head_of(&raw));
    let done = payload(&raw);
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "{done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "proposed", "{body}");
}

// --- direct domains: the commit goes straight to the branch ------------------
//
// A domain whose MANIFEST declares `sharing: direct` publishes with no review
// at all. The legs below are the share's own legs, run against that policy.

/// An eliciting peer on a direct domain commits on the first call, exactly as
/// it proposes on the first call elsewhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_direct_share_commits_in_one_call() {
    let (h, mock) = Harness::team_with_manifest(KB_MANIFEST_DIRECT).await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let done = wire.open(eliciting(1, "tools/call", share_kb(None))).await;
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "{done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "committed", "{body}");
    assert_eq!(mock.branch_commit("main").as_deref(), body["sha"].as_str());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocked_direct_share_answers_round_one_without_a_question() {
    let (h, mock) = Harness::team_with_manifest(KB_MANIFEST_DIRECT).await;
    edit_kb(&h);
    let state_dir = h.root.join("origins").join("kb");
    let mut state = crystalline_remote::state::OriginState::load(&state_dir)
        .unwrap()
        .unwrap();
    state.proposals.push(crystalline_remote::state::Proposal {
        number: 5,
        url: "https://github.test/pull/5".to_string(),
        branch: "crystalline/share-kb-x".to_string(),
        title: "Older".to_string(),
        created_at: crystalline_core::time::now(),
        status: crystalline_remote::state::ProposalStatus::Open,
        files: vec![],
        head_commit: None,
        pending_head_commit: None,
        base_commit: None,
        review_state: None,
        feedback: vec![],
        updated_at: None,
        author_login: None,
    });
    state.save(&state_dir).unwrap();
    // The forge knows it too, so the share's own pull refreshes it rather
    // than asking after a proposal that exists on this machine alone.
    mock.set_proposal_state(5, crystalline_remote::ProposalState::Open);
    let mut wire = h.stdio().await;
    let done = wire.open(eliciting(1, "tools/call", share_kb(None))).await;
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "nothing to confirm: {done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "proposal_open", "{body}");
}

/// A peer that cannot be asked commits in one call, exactly as it proposes in
/// one call: a modern peer that declared no elicitation capability.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_eliciting_modern_direct_share_commits_in_one_call() {
    let (h, mock) = Harness::team_with_manifest(KB_MANIFEST_DIRECT).await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let done = wire.open(modern(1, "tools/call", share_kb(None))).await;
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "committed", "{body}");
    assert!(
        mock.calls()
            .iter()
            .any(|c| c.starts_with("update_branch:main:")),
        "{:?}",
        mock.calls()
    );
}

/// And so does a legacy peer, which is served the pre-round shape whatever it
/// declared: the handshake is what puts it there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_direct_share_commits_in_one_call() {
    let (h, mock) = Harness::team_with_manifest(KB_MANIFEST_DIRECT).await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let handshake = wire
        .open(request(
            1,
            "initialize",
            json!({
                "protocolVersion": LEGACY,
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
            }),
        ))
        .await;
    assert_eq!(handshake["result"]["protocolVersion"], json!(LEGACY));

    let done = wire.call(request(2, "tools/call", share_kb(None))).await;
    assert!(
        done["result"]["resultType"].is_null(),
        "a legacy result carries no discriminator: {done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "committed", "{body}");
    assert!(
        mock.calls()
            .iter()
            .any(|c| c.starts_with("update_branch:main:")),
        "{:?}",
        mock.calls()
    );
}

// --- personal share identity, resolved from the transport -------------------
//
// An instance can be configured to share as the acting person's own GitHub
// account rather than as the one instance credential. MCP has two transports
// and they are two different actors: a stdio session is a process this
// machine's harness started, so it acts as the machine owner, while an HTTP
// session carries no user auth at all and acts as the account
// `github.agent_identity` names. Wiring that up is the release gate these
// three tests stand on - without it a remote agent's share would go out under
// the machine owner's name.

/// The two refusal texts, quoted from `crate::engine` rather than retyped:
/// they travel to the caller verbatim, so a paraphrase here would pass while
/// the product said something else.
const PERSONAL_TOKEN_MISSING: &str = "This instance shares with personal GitHub identities. Connect yours in Fluid (profile > GitHub identity) or run 'crystalline connect github --personal', then share again.";
const AGENT_IDENTITY_UNSET: &str = "This instance shares with personal GitHub identities and no agent identity is configured. Ask an admin to name the account agents share as, or share from Fluid or the CLI.";

/// **A stdio session shares as the machine owner**, so an instance sharing
/// personally with no owner connection on file teaches the two ways to make
/// one - as `invalid_params`, because it is a situation the caller can get out
/// of rather than a server fault.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_personal_stdio_share_without_an_owner_connection_teaches_the_fix() {
    let (mut h, _mock) = Harness::team().await;
    edit_kb(&h);
    h.share_personally(None).await;
    let mut wire = h.stdio().await;

    let refused = wire.open(modern(1, "tools/call", share_kb(None))).await;
    assert_eq!(refused["error"]["code"], json!(-32602), "{refused}");
    assert_eq!(
        refused["error"]["message"],
        json!(PERSONAL_TOKEN_MISSING),
        "{refused}"
    );
}

/// **An eliciting peer meets the same refusal on the first call**: the share
/// resolves the identity it would publish as before anything else, and a
/// missing owner connection is taught rather than asked about.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_personal_share_refuses_in_round_one_rather_than_asking() {
    let (mut h, _mock) = Harness::team().await;
    edit_kb(&h);
    h.share_personally(None).await;
    let mut wire = h.stdio().await;

    let refused = wire.open(eliciting(1, "tools/call", share_kb(None))).await;
    assert!(
        refused["result"]["resultType"] != json!("input_required"),
        "nothing is asked: {refused}"
    );
    assert_eq!(refused["error"]["code"], json!(-32602), "{refused}");
    assert_eq!(
        refused["error"]["message"],
        json!(PERSONAL_TOKEN_MISSING),
        "{refused}"
    );
}

/// **An HTTP session shares as the configured agent identity**, and with none
/// configured the refusal names the setting an admin has to write rather than
/// reporting a missing token for an identity the caller never chose.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_personal_http_share_without_an_agent_identity_names_the_setting() {
    let (mut h, _mock) = Harness::team().await;
    edit_kb(&h);
    h.share_personally(None).await;
    let addr = h.http().await;

    // A refused call is answered as a JSON-RPC error. Since rmcp 3.5.1 (#1322)
    // the stateless HTTP path sends an `invalid_params` error in-band with a
    // 200, like a result, unless the request's own `_meta` is malformed. The
    // status is that layer's business, the message is ours.
    let raw = modern_post(addr, 1, "tools/call", share_kb(None)).await;
    let refused = payload(&raw);
    assert_eq!(refused["error"]["code"], json!(-32602), "{refused}");
    assert_eq!(
        refused["error"]["message"],
        json!(AGENT_IDENTITY_UNSET),
        "{refused}"
    );
}

// --- resolving a conflict ----------------------------------------------------

/// Manufacture one conflict in the team domain: edit locally, advance the
/// origin with a different edit of the same engram, pull.
async fn conflicted_kb(h: &Harness, mock: &MockProvider) -> String {
    std::fs::write(
        h.root.join("kb/notes/a.md"),
        "---\ntype: engram\ntitle: Alpha\npermalink: notes/a\ntags:\n  - test\nstatus: current\nrecorded_at: 2026-01-01\n---\n\nalpha, my local edit\n",
    )
    .unwrap();
    let c2 = mock.add_commit(
        [
            ("MANIFEST.md".to_string(), std::fs::read(h.root.join("kb/MANIFEST.md")).unwrap()),
            ("notes/a.md".to_string(), b"---\ntype: engram\ntitle: Alpha\npermalink: notes/a\ntags:\n  - test\nstatus: current\nrecorded_at: 2026-01-01\n---\n\nalpha, the team's edit\n".to_vec()),
        ]
        .into_iter()
        .collect(),
    );
    mock.set_branch("main", &c2);
    let update = h
        .engine
        .origin_update(Some("kb"), &crystalline_service::Scope::Unrestricted)
        .await
        .unwrap();
    let conflicts = update["domains"][0]["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 1, "{update}");
    conflicts[0]["path"].as_str().unwrap().to_string()
}

fn resolve_kb(path: &str, resolution: Option<&str>) -> Value {
    let mut arguments = json!({ "domain": "kb", "path": path });
    if let Some(resolution) = resolution {
        arguments["resolution"] = json!(resolution);
    }
    json!({ "name": "resolve_conflict", "arguments": arguments })
}

/// An eliciting peer that names no resolution is refused like every other
/// peer, in words that name the argument to pass: no choice is offered, and
/// the conflict stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_resolve_without_a_resolution_refuses_naming_the_argument() {
    let (h, mock) = Harness::team().await;
    let path = conflicted_kb(&h, &mock).await;
    let mut wire = h.stdio().await;

    let refused = wire
        .open(eliciting(1, "tools/call", resolve_kb(&path, None)))
        .await;
    assert_ne!(
        refused["result"]["resultType"],
        json!("input_required"),
        "nothing is asked: {refused}"
    );
    assert_eq!(refused["result"]["isError"], json!(true), "{refused}");
    assert_eq!(
        refused["result"]["content"][0]["text"],
        json!(
            "resolve_conflict needs a resolution: pass resolution mine (keep your version) or \
             theirs (take the team's version), or resolution merged with the reconciled text \
             in content."
        ),
        "{refused}"
    );
    let status = h
        .engine
        .origin_status(
            Some("kb"),
            false,
            false,
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        status["domains"][0]["conflicts"].as_array().unwrap().len(),
        1,
        "the conflict is still open"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_eliciting_resolve_without_a_resolution_refuses_naming_the_three() {
    let (h, mock) = Harness::team().await;
    let path = conflicted_kb(&h, &mock).await;
    let mut wire = h.stdio().await;
    let refused = wire
        .open(modern(1, "tools/call", resolve_kb(&path, None)))
        .await;
    assert_eq!(refused["result"]["isError"], json!(true), "{refused}");
    let text = refused["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("mine"), "{text}");
    assert!(text.contains("theirs"), "{text}");
    assert!(text.contains("merged"), "{text}");
    // And the conflict is still open.
    let status = h
        .engine
        .origin_status(
            Some("kb"),
            false,
            false,
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        status["domains"][0]["conflicts"].as_array().unwrap().len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explicit_resolution_stays_single_round_for_everyone() {
    let (h, mock) = Harness::team().await;
    let path = conflicted_kb(&h, &mock).await;
    let mut wire = h.stdio().await;
    let done = wire
        .open(eliciting(1, "tools/call", resolve_kb(&path, Some("mine"))))
        .await;
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "{done}"
    );
    assert!(done["result"]["isError"] != json!(true), "{done}");
}

/// A share over a domain with an unresolved conflict is answered in round one
/// rather than asked about: the share cannot proceed until the conflict is
/// settled, so there is nothing for the user to say yes to, and the count of
/// what needs resolving has to survive the round.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflicted_share_answers_round_one_with_the_pending_count() {
    let (h, mock) = Harness::team().await;
    let _path = conflicted_kb(&h, &mock).await;
    let mut wire = h.stdio().await;

    let done = wire.open(eliciting(1, "tools/call", share_kb(None))).await;
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "a share that cannot proceed is reported, not negotiated: {done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["outcome"], "conflicts_pending", "{body}");
    assert_eq!(body["count"], json!(1), "{body}");
}

// --- withdraw_proposal never asks --------------------------------------------
//
// Withdrawing closes a pull request the team is looking at. The agent's call
// is the go-ahead, so every peer withdraws on the first call.

/// A withdraw call's params, optionally naming a layer.
fn withdraw_kb(proposal: Option<u64>) -> Value {
    let mut arguments = json!({ "domain": "kb" });
    if let Some(number) = proposal {
        arguments["proposal"] = json!(number);
    }
    json!({
        "name": "withdraw_proposal",
        "arguments": arguments,
    })
}

/// The peer that cannot be asked keeps today's behaviour: one round, and the
/// proposal is closed on the forge by the time it answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdraw_proposal_closes_the_open_proposal_single_round() {
    let (h, mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let shared = wire.open(modern(1, "tools/call", share_kb(None))).await;
    assert!(shared["error"].is_null(), "{shared}");

    let done = wire.call(modern(2, "tools/call", withdraw_kb(None))).await;
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "a peer that declared no elicitation is never asked: {done}"
    );
    assert!(done["result"]["isError"] != json!(true), "{done}");
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["status"], "withdrawn");
    assert_eq!(body["closed"], true);
    assert!(
        mock.calls()
            .iter()
            .any(|c| c.starts_with("close_proposal:")),
        "{:?}",
        mock.calls()
    );
}

/// An eliciting peer withdraws on the first call: the agent's call is the
/// go-ahead, so no question comes back and the pull request is closed by the
/// time the call answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_withdrawal_closes_the_proposal_in_round_one() {
    let (h, mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let shared = wire.open(modern(1, "tools/call", share_kb(None))).await;
    let body: Value =
        serde_json::from_str(shared["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let number = body["number"].as_u64().unwrap();

    let done = wire
        .call(eliciting(2, "tools/call", withdraw_kb(None)))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    assert_eq!(
        done["result"]["resultType"],
        json!("complete"),
        "an ordinary complete result, not a question: {done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["number"], json!(number));
    assert_eq!(body["status"], "withdrawn");
    assert_eq!(body["closed"], true);
    assert!(
        mock.calls()
            .iter()
            .any(|c| c.starts_with("close_proposal:")),
        "the pull request is closed: {:?}",
        mock.calls()
    );
}

/// A withdrawal that cannot resolve a target is reported, not negotiated: the
/// teaching text arrives verbatim as an `invalid_params` error rather than as
/// a question about a proposal that does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_withdrawal_of_an_unknown_number_is_refused_rather_than_asked() {
    let (h, mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let shared = wire.open(modern(1, "tools/call", share_kb(None))).await;
    assert!(shared["error"].is_null(), "{shared}");

    let refused = wire
        .call(eliciting(2, "tools/call", withdraw_kb(Some(99))))
        .await;
    assert!(
        refused["result"]["resultType"] != json!("input_required"),
        "{refused}"
    );
    assert_eq!(
        refused["error"]["code"],
        json!(-32602),
        "an unresolvable target is the caller's mistake: {refused}"
    );
    assert_eq!(
        refused["error"]["message"],
        json!("no open or declined proposal #99 found for this domain"),
        "{refused}"
    );
    assert!(
        !mock
            .calls()
            .iter()
            .any(|c| c.starts_with("close_proposal:")),
        "and nothing was closed: {:?}",
        mock.calls()
    );
}
// --- discard_changes, and its own confirmation round -------------------------
//
// A discard rewrites the working tree, so the eliciting peer is asked first,
// with the box checked by default; a peer that declared no elicitation is
// served one round.

/// A discard call's params, optionally carrying a round 2 answer.
fn discard_kb(paths: &[&str], responses: Option<Value>) -> Value {
    let mut params = json!({
        "name": "discard_changes",
        "arguments": { "domain": "kb", "paths": paths },
    });
    if let Some(responses) = responses {
        params["inputResponses"] = responses;
    }
    params
}

/// The team's own copy of the edited engram, which is what a discard restores.
fn kb_base_alpha(h: &Harness) -> Vec<u8> {
    std::fs::read(h.root.join("origins/kb/base/notes/a.md")).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_peer_without_elicitation_discards_in_one_round() {
    let (h, _mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let done = wire
        .open(modern(1, "tools/call", discard_kb(&["notes/a.md"], None)))
        .await;
    assert_ne!(
        done["result"]["resultType"],
        json!("input_required"),
        "{done}"
    );
    let body: Value =
        serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["restored"], json!(["notes/a.md"]), "{body}");
    assert_eq!(
        std::fs::read(h.root.join("kb/notes/a.md")).unwrap(),
        kb_base_alpha(&h)
    );
}

/// `discard_changes` still asks, in the words that say what each path gets
/// and what each button does, with the box checked by default; a no keeps
/// everything and a yes puts the team's copy back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_discard_is_asked_first_and_round_two_decides() {
    let (h, _mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let asked = wire
        .open(eliciting(
            1,
            "tools/call",
            discard_kb(&["notes/a.md"], None),
        ))
        .await;
    assert_eq!(
        asked["result"]["resultType"],
        json!("input_required"),
        "{asked}"
    );
    let question = &asked["result"]["inputRequests"]["confirm"]["params"];
    assert_eq!(
        question["message"],
        json!(
            "Undo 1 unshared change in 'kb'? notes/a.md: the team's version comes back. \
             Nothing goes to GitHub. Edits made after you looked are undone too. Accept undoes \
             it. Decline keeps your change."
        ),
        "{asked}"
    );
    assert_eq!(
        question["requestedSchema"]["properties"]["confirm"]["default"],
        json!(true),
        "the box is checked by default: {asked}"
    );
    assert!(
        std::fs::read_to_string(h.root.join("kb/notes/a.md"))
            .unwrap()
            .contains("alpha, refined"),
        "round one discards nothing"
    );

    let declined = wire
        .call(eliciting(
            2,
            "tools/call",
            discard_kb(&["notes/a.md"], Some(answer("accept", false))),
        ))
        .await;
    assert_eq!(declined["result"]["isError"], json!(true), "{declined}");
    assert!(
        declined["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("nothing was discarded")
    );
    assert!(
        std::fs::read_to_string(h.root.join("kb/notes/a.md"))
            .unwrap()
            .contains("alpha, refined")
    );

    let done = wire
        .call(eliciting(
            3,
            "tools/call",
            discard_kb(&["notes/a.md"], Some(answer("accept", true))),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "{done}"
    );
    assert_eq!(
        std::fs::read(h.root.join("kb/notes/a.md")).unwrap(),
        kb_base_alpha(&h),
        "round two puts the team's copy back"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_discard_of_an_unknown_path_refuses_in_round_one() {
    let (h, _mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let refused = wire
        .open(eliciting(
            1,
            "tools/call",
            discard_kb(&["notes/a.md", "nowhere.md"], None),
        ))
        .await;
    assert_ne!(
        refused["result"]["resultType"],
        json!("input_required"),
        "no question about an action that would refuse: {refused}"
    );
    assert_eq!(refused["result"]["isError"], json!(true));
    assert!(
        refused["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not among this domain's unshared changes: nowhere.md")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_peer_discards_immediately_with_no_input_required() {
    let (h, _mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    // The legacy handshake, copied from
    // `a_legacy_peer_deletes_immediately_with_no_input_required`.
    let handshake = wire
        .open(request(
            1,
            "initialize",
            json!({
                "protocolVersion": LEGACY,
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "legacy-era-test", "version": "1.0.0" },
            }),
        ))
        .await;
    assert_eq!(handshake["result"]["protocolVersion"], json!(LEGACY));

    let done = wire
        .call(request(2, "tools/call", discard_kb(&["notes/a.md"], None)))
        .await;
    assert!(
        !done["result"]
            .as_object()
            .unwrap()
            .contains_key("resultType"),
        "a legacy result carries no discriminator: {done}"
    );
    assert_eq!(
        std::fs::read(h.root.join("kb/notes/a.md")).unwrap(),
        kb_base_alpha(&h)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eliciting_peer_gets_the_discard_question_over_http() {
    let (h, _mock) = Harness::team().await;
    edit_kb(&h);
    let addr = h.http().await;
    let raw = eliciting_post(addr, 1, "tools/call", discard_kb(&["notes/a.md"], None)).await;
    assert!(raw.starts_with("HTTP/1.1 200 OK"), "{}", head_of(&raw));
    let asked = payload(&raw);
    assert_eq!(
        asked["result"]["resultType"],
        json!("input_required"),
        "{asked}"
    );
    assert!(
        std::fs::read_to_string(h.root.join("kb/notes/a.md"))
            .unwrap()
            .contains("alpha, refined")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdraw_proposal_is_gated_exactly_like_share_changes() {
    // The default (github off) harness withholds the tool from the listing and
    // still refuses the call with the enablement message, byte for byte the
    // share_changes refusal.
    let h = Harness::new().await;
    let mut wire = h.stdio().await;
    let listed = wire.open(modern(1, "tools/list", json!({}))).await;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!names.contains(&"withdraw_proposal"), "{names:?}");

    let refused = wire
        .call(modern(
            2,
            "tools/call",
            json!({ "name": "withdraw_proposal", "arguments": { "domain": "eng" } }),
        ))
        .await;
    assert_eq!(refused["result"]["isError"], json!(true), "{refused}");
    assert!(
        refused["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("github.enabled"),
        "{refused}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn origin_status_is_lean_and_update_domain_carries_the_bodies() {
    let (h, mock) = Harness::team().await;
    edit_kb(&h);
    let mut wire = h.stdio().await;
    let shared = wire.open(modern(1, "tools/call", share_kb(None))).await;
    let body: Value =
        serde_json::from_str(shared["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let number = body["number"].as_u64().unwrap();
    mock.set_feedback(
        number,
        crystalline_remote::provider::Feedback {
            review_state: Some("changes_requested".to_string()),
            items: vec![crystalline_remote::state::FeedbackItem {
                author: "ana".to_string(),
                body: "needs a source".to_string(),
                path: None,
                line: None,
                submitted_at: "2026-08-21T10:00:00Z".to_string(),
                kind: crystalline_remote::state::FeedbackKind::Comment,
            }],
        },
    );

    // update_domain fetches and carries the comment text.
    let updated = wire
        .call(modern(
            2,
            "tools/call",
            json!({ "name": "update_domain", "arguments": { "domain": "kb" } }),
        ))
        .await;
    let update_body: Value =
        serde_json::from_str(updated["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let prop = &update_body["domains"][0]["open_proposals"][0];
    assert_eq!(
        prop["feedback"][0]["body"], "needs a source",
        "{update_body}"
    );

    // origin_status stays lean: count, not bodies.
    let status = wire
        .call(modern(
            3,
            "tools/call",
            json!({ "name": "origin_status", "arguments": { "domain": "kb" } }),
        ))
        .await;
    let status_body: Value =
        serde_json::from_str(status["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let entry = &status_body["domains"][0]["open_proposals"][0];
    assert_eq!(entry["number"], number);
    assert_eq!(entry["review_state"], "changes_requested");
    assert_eq!(entry["feedback_count"], 1);
    assert!(
        entry.get("feedback").is_none(),
        "no bodies in status: {entry}"
    );
    assert_eq!(entry["amended_upstream"], false);
}

// --- the collaboration surface appears when it is enabled -------------------

/// The six GitHub-gated tool names, in the order the listing carries them.
const COLLAB_GATED: [&str; 6] = [
    "share_changes",
    "update_domain",
    "origin_status",
    "resolve_conflict",
    "withdraw_proposal",
    "discard_changes",
];

fn listed_names(answer: &Value) -> Vec<String> {
    answer["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tool list in {answer}"))
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

/// **A default install does not list the collaboration tools at all.**
///
/// `github.enabled` is off out of the box, and six of the seven collaboration
/// tools do nothing but talk to a forge nobody connected. They are withheld
/// from the listing rather than listed-and-refusing, so a default install
/// spends no context on a surface it cannot use. `configure` is the one that
/// stays, because it is the only way to turn the rest on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_default_install_lists_configure_but_none_of_the_gated_collaboration_tools() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let answer = wire.open(modern(1, "tools/list", json!({}))).await;
    let names = listed_names(&answer);
    assert!(
        names.contains(&"configure".to_string()),
        "configure is the enable path and is always listed: {names:?}"
    );
    for tool in COLLAB_GATED {
        assert!(
            !names.contains(&tool.to_string()),
            "{tool} must not be listed while github.enabled is off: {names:?}"
        );
    }
}

/// **Turning the setting on through the tool makes the six appear.**
///
/// The listing gate reads `github.enabled` live, exactly as the call-time
/// refusal does, so the very connection that flipped the setting sees the
/// wider list on its next `tools/list`. The invariance MCP 2026-07-28 requires
/// is per-instant: every client listing at the same moment gets the same
/// answer, and the change is announced to whoever subscribed for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enabling_github_through_configure_makes_the_six_appear_on_the_next_list() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let before = listed_names(&wire.open(modern(1, "tools/list", json!({}))).await);
    let flip = wire
        .call(modern(
            2,
            "tools/call",
            json!({
                "name": "configure",
                "arguments": { "set": { "github.enabled": "true" } },
            }),
        ))
        .await;
    assert_ne!(
        flip["result"]["isError"],
        json!(true),
        "the flip must land, or the list below proves nothing: {flip}"
    );

    let after = listed_names(&wire.call(modern(3, "tools/list", json!({}))).await);
    for tool in COLLAB_GATED {
        assert!(
            after.contains(&tool.to_string()),
            "{tool} appears once collaboration is on: {after:?}"
        );
    }
    assert_eq!(
        after.len(),
        before.len() + COLLAB_GATED.len(),
        "exactly the six arrived: {before:?} -> {after:?}"
    );
}

/// **Hidden is not disabled.** A client holding a cached list from before the
/// setting went off - or one that simply guessed the name - still reaches the
/// handler and is told which setting to turn on, rather than being answered
/// "no such tool" and left to guess.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calling_a_hidden_collaboration_tool_still_teaches_rather_than_vanishing() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;

    let answer = wire
        .open(modern(
            1,
            "tools/call",
            json!({ "name": "share_changes", "arguments": { "domain": "eng" } }),
        ))
        .await;
    assert!(
        answer["error"].is_null(),
        "a hidden tool answers rather than failing at the protocol level: {answer}"
    );
    let text = answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        text.contains("not enabled") && text.contains("github.enabled"),
        "the refusal names the setting to turn on: {answer}"
    );
}

// --- the removal confirmation round -----------------------------------------

/// The arguments that unregister the harness's one domain.
fn remove_eng(responses: Option<Value>) -> Value {
    let mut params = json!({
        "name": "remove_domain",
        "arguments": { "domain": "eng" },
    });
    if let Some(responses) = responses {
        params["inputResponses"] = responses;
    }
    params
}

/// Round one: an eliciting peer is asked before the domain is removed, in the
/// words that put the action and the domain first and close with what each
/// button does, and the box is checked by default.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modern_eliciting_removal_asks_before_it_unregisters() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;
    let written = wire
        .open(modern(
            1,
            "tools/call",
            json!({
                "name": "write_engram",
                "arguments": { "domain": "eng", "title": "Kept", "content": "Stays on disk." },
            }),
        ))
        .await;
    assert!(written["error"].is_null(), "{written}");

    let asked = wire
        .call(eliciting(2, "tools/call", remove_eng(None)))
        .await;
    let result = &asked["result"];
    assert_eq!(
        result["resultType"],
        json!("input_required"),
        "the call answers with a round rather than a removal: {asked}"
    );
    let question = &result["inputRequests"]["confirm"]["params"];
    assert_eq!(
        question["message"],
        json!(
            "Remove the domain 'eng' (2 engrams) from Crystalline? Its files stay on disk. \
             Adding the folder again brings them back. Accept removes it. Decline keeps \
             everything."
        ),
        "{asked}"
    );
    assert_eq!(
        question["requestedSchema"]["properties"]["confirm"],
        json!({
            "type": "boolean",
            "title": "Yes, go ahead",
            "description": "Leave this checked and choose Accept to go ahead.",
            "default": true,
        }),
        "{asked}"
    );

    let listed = h
        .engine
        .list_domains(
            &crystalline_service::params::ListDomainsParams::default(),
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        listed.to_string().contains("eng"),
        "round one unregisters nothing: {listed}"
    );
}

/// An accept whose content leaves the box out is a yes: a client that honours
/// the default and sends back only what the person changed has said go ahead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accept_with_empty_content_removes_the_domain() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;
    let asked = wire
        .open(eliciting(1, "tools/call", remove_eng(None)))
        .await;
    assert_eq!(asked["result"]["resultType"], json!("input_required"));

    let done = wire
        .call(eliciting(
            2,
            "tools/call",
            remove_eng(Some(
                json!({ "confirm": { "action": "accept", "content": {} } }),
            )),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the accept removes: {done}"
    );
    let listed = h
        .engine
        .list_domains(
            &crystalline_service::params::ListDomainsParams::default(),
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        !listed.to_string().contains("\"eng\""),
        "and the domain is gone: {listed}"
    );
    assert!(
        h.root.join("eng").join("MANIFEST.md").exists(),
        "with its files left on disk"
    );
}

/// Round two, both answers: a yes unregisters and a no leaves everything
/// exactly as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmed_removal_lands_and_a_declined_one_does_nothing() {
    let h = Harness::new().await;
    let mut wire = h.stdio().await;
    let asked = wire
        .open(eliciting(1, "tools/call", remove_eng(None)))
        .await;
    assert_eq!(asked["result"]["resultType"], json!("input_required"));

    let declined = wire
        .call(eliciting(
            2,
            "tools/call",
            remove_eng(Some(answer("decline", false))),
        ))
        .await;
    assert_eq!(
        declined["result"]["isError"],
        json!(true),
        "a no is a refusal the model reads: {declined}"
    );
    let listed = h
        .engine
        .list_domains(
            &crystalline_service::params::ListDomainsParams::default(),
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        listed.to_string().contains("eng"),
        "and the domain is still registered: {listed}"
    );

    let done = wire
        .call(eliciting(
            3,
            "tools/call",
            remove_eng(Some(answer("accept", true))),
        ))
        .await;
    assert!(
        done["error"].is_null() && done["result"]["isError"] != json!(true),
        "the confirmed round unregisters: {done}"
    );
    let listed = h
        .engine
        .list_domains(
            &crystalline_service::params::ListDomainsParams::default(),
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        !listed.to_string().contains("\"eng\""),
        "and the domain is gone: {listed}"
    );
    assert!(
        h.root.join("eng").join("MANIFEST.md").exists(),
        "with its files left on disk"
    );
}

// --- what holds a stateless peer's draft join --------------------------------

/// A review-mode instance with accounts, an MCP token and a share-link already
/// minted on one author's draft.
///
/// Built here rather than reusing [`Harness`], because the question below is
/// only askable with a door in front of the transport: a join binds to an
/// account, so the peer has to authenticate, and the domain has to be one that
/// keeps drafts at all.
struct ReviewInstance {
    addr: std::net::SocketAddr,
    engine: Arc<Engine>,
    /// The share-link alice minted on her own draft, for bob to present.
    token: String,
    /// Bob's MCP token, which is what his agent authenticates with.
    bearer: String,
    /// Vera's, whose instance role is viewer: she may read what is shared with
    /// her and write nothing.
    viewer_bearer: String,
    path: String,
    _scratch: crate::support::ScratchStateDir,
    _tmp: tempfile::TempDir,
}

async fn serve_review_instance() -> ReviewInstance {
    let scratch = crate::support::ScratchStateDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let dir = root.join("team");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: team\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# team\n\n## Scope\n\n- Everything the team knows\n\n## When to Use\n\n- Route here for team questions\n",
    )
    .unwrap();
    let mut entry = DomainEntry::file(dir);
    entry.review = Some(crystalline_core::config::ReviewMode::Overlay);
    let mut cfg = GlobalConfig {
        auth: Some(crystalline_core::config::AuthConfig {
            mcp: Some(true),
            oauth: Some(false),
            ..crystalline_core::config::AuthConfig::default()
        }),
        service: Some(ServiceConfig {
            response_format: Some(ResponseFormat::Json),
            ..ServiceConfig::default()
        }),
        ..GlobalConfig::default()
    };
    cfg.domains.insert("team".to_string(), entry);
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

    let auth = Arc::new(
        crystalline_service::rest::AuthStore::open(&root.join("web-auth.db"))
            .await
            .unwrap(),
    );
    for name in ["alice", "bob"] {
        auth.add_user(
            name,
            name,
            None,
            crystalline_service::rest::Role::Editor,
            "pw12345678",
        )
        .await
        .unwrap();
    }
    auth.add_user(
        "vera",
        "vera",
        None,
        crystalline_service::rest::Role::Viewer,
        "pw12345678",
    )
    .await
    .unwrap();
    let bearer = auth.issue_mcp_token("bob", "agent").await.unwrap().token;
    let viewer_bearer = auth.issue_mcp_token("vera", "agent").await.unwrap().token;

    // Alice's draft of a page nobody else has, and her link on it.
    let receipt = engine
        .write_engram_as(
            &crystalline_service::params::WriteParams {
                path: None,
                base64: None,
                domain: "team".to_string(),
                title: "Fresh".to_string(),
                content: Some("A page only alice has.".to_string()),
                folder: None,
                engram_type: None,
                tags: vec!["team".to_string()],
                status: None,
                metadata: None,
                overwrite: false,
                share_link: None,
                model: None,
                expected_checksum: None,
            },
            None,
            &crystalline_service::Scope::User {
                account: "alice".to_string(),
                admin: false,
            },
        )
        .await
        .expect("her draft lands in her overlay");
    let path = receipt["path"].as_str().unwrap().to_string();
    let token = auth
        .mint_overlay_grant("team", &path, "alice", None)
        .await
        .unwrap()
        .token;

    let router = http_router(
        engine.clone(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        &[],
        auth,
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
    ReviewInstance {
        addr,
        engine,
        token,
        bearer,
        viewer_bearer,
        path,
        _scratch: scratch,
        _tmp: tmp,
    }
}

/// [`post`] with an `Authorization: Bearer` header, which everything below
/// needs and nothing above does: the gate is off in [`Harness`].
/// [`post`] with an `Authorization: Bearer` header and, optionally, a session
/// id: the two things a dual-era client or a header-echoing proxy can vary
/// independently of the body, which is what the holder classifier has to be
/// right about. Everything below needs the header and nothing above does - the
/// gate is off in [`Harness`].
async fn post_as_session(
    addr: std::net::SocketAddr,
    body: &str,
    method: &str,
    name: Option<&str>,
    bearer: &str,
    session: Option<&str>,
) -> String {
    post_as_at(addr, body, method, name, bearer, session, ERA).await
}

#[allow(clippy::too_many_arguments)]
async fn post_as_at(
    addr: std::net::SocketAddr,
    body: &str,
    method: &str,
    name: Option<&str>,
    bearer: &str,
    session: Option<&str>,
    version: &str,
) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut head = format!(
        "POST / HTTP/1.1\r\n\
         Host: 127.0.0.1\r\n\
         Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         Connection: close\r\n\
         Authorization: Bearer {bearer}\r\n\
         MCP-Protocol-Version: {version}\r\n\
         Mcp-Method: {method}\r\n"
    );
    if let Some(session) = session {
        head.push_str(&format!("Mcp-Session-Id: {session}\r\n"));
    }
    if let Some(name) = name {
        head.push_str(&format!("Mcp-Name: {name}\r\n"));
    }
    let request = format!("{head}Content-Length: {}\r\n\r\n{body}", body.len());
    let _ = stream.write_all(request.as_bytes()).await;
    let _ = stream.flush().await;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let deadline = tokio::time::Instant::now() + Duration::from_millis(3000);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut tmp)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
            _ => break,
        }
    }
    String::from_utf8_lossy_owned(buf)
}

/// One stateless `tools/call`, as this era's peer makes it.
async fn call_as(
    addr: std::net::SocketAddr,
    id: u32,
    tool: &str,
    arguments: Value,
    bearer: &str,
) -> Value {
    call_as_session(addr, id, tool, arguments, bearer, None).await
}

/// [`call_as`] sending a session id the peer has no business having: an era
/// body still routes statelessly, which is exactly what the classifier has to
/// agree with.
async fn call_as_session(
    addr: std::net::SocketAddr,
    id: u32,
    tool: &str,
    arguments: Value,
    bearer: &str,
    session: Option<&str>,
) -> Value {
    let body = modern(
        id,
        "tools/call",
        json!({ "name": tool, "arguments": arguments }),
    )
    .to_string();
    let raw = post_as_session(addr, &body, "tools/call", Some(tool), bearer, session).await;
    assert!(
        !has_session_header(&raw),
        "this era is sessionless, and the fixture depends on it:\n{}",
        head_of(&raw)
    );
    payload(&raw)
}

/// The text of a `tools/call` result, whether it came back as content or as an
/// error.
fn said(payload: &Value) -> String {
    payload.to_string()
}

/// **A stateless peer's draft join survives from one POST to the next, and is
/// ended by idleness.**
///
/// The pin under ruling I1. This era has no session: rmcp builds a fresh
/// server object for every POST, so the join cannot be held on that object -
/// its `Drop` would run at the end of the request that opened it, and the tool
/// descriptions promise the opposite ("opens the draft for this session, so a
/// later edit_engram of that page lands in their copy"). It is held by the
/// identity the token resolved to and ended by [`IDLE_JOIN_LIMIT`] of nothing
/// using it, which the last leg drives as a value rather than waiting half an
/// hour.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stateless_peers_draft_join_outlives_its_request_and_expires_idle() {
    let fx = serve_review_instance().await;

    // POST one: present the link on a read. This is where the join is opened.
    let read = call_as(
        fx.addr,
        1,
        "read_engram",
        json!({
            "identifier": "fresh",
            "domain": "team",
            "share_link": fx.token,
        }),
        &fx.bearer,
    )
    .await;
    assert!(
        said(&read).contains("A page only alice has"),
        "the link opens her draft: {read}"
    );
    assert!(
        fx.engine.joins().holds(
            "bob",
            &crystalline_service::Holder::Token("bob".to_string()),
            "team",
            "alice",
            &fx.path
        ),
        "and the join is held by the identity rather than by the request"
    );

    // POST two: a different server object entirely, and no link presented. The
    // edit still lands in alice's draft, which is what the description says.
    let edited = call_as(
        fx.addr,
        2,
        "edit_engram",
        json!({
            "identifier": "fresh",
            "domain": "team",
            "operation": "append",
            "content": "bob's agent added this",
        }),
        &fx.bearer,
    )
    .await;
    assert!(
        said(&edited).contains("landed in alice's draft"),
        "the second request is still inside the draft the first one joined: {edited}"
    );
    let hers = fx
        .engine
        .overlay_draft_at("team", "alice", &fx.path)
        .await
        .unwrap()
        .expect("her draft is where it landed");
    assert!(hers.content.contains("bob's agent added this"), "{hers:?}");

    // And idleness is what ends it. Driven as a value, the way the co-editing
    // saver's window is.
    let past = std::time::Instant::now()
        + crystalline_service::join::IDLE_JOIN_LIMIT
        + Duration::from_secs(1);
    assert_eq!(fx.engine.joins().expire_idle(past), 1);
    let after = call_as(
        fx.addr,
        3,
        "edit_engram",
        json!({
            "identifier": "fresh",
            "domain": "team",
            "operation": "append",
            "content": "and this, half an hour later",
        }),
        &fx.bearer,
    )
    .await;
    assert!(
        said(&after).contains("Join the draft"),
        "an expired join is no join, and the refusal teaches the way back in: {after}"
    );
}

/// A grantee who may only READ the draft is answered the draft, not the
/// refusal about editing it.
///
/// Redeeming a link and joining the draft it opens are two steps, and this
/// verb takes both. The second can be refused on its own - a viewer may read
/// somebody's wording and write nothing, which is exactly what a viewer is for
/// - and failing the read over it would answer a question nobody asked. The
/// link is bound either way, so the read answers her the draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_grantee_presenting_a_link_is_answered_the_draft() {
    let fx = serve_review_instance().await;
    let read = call_as(
        fx.addr,
        1,
        "read_engram",
        json!({
            "identifier": "fresh",
            "domain": "team",
            "share_link": fx.token,
        }),
        &fx.viewer_bearer,
    )
    .await;
    assert!(
        said(&read).contains("A page only alice has"),
        "the link opens her draft for reading: {read}"
    );
    assert!(
        !fx.engine.joins().holds(
            "vera",
            &crystalline_service::Holder::Token("vera".to_string()),
            "team",
            "alice",
            &fx.path
        ),
        "and she is inside nothing: editing is a second state she has no right to"
    );
}

/// **An era-shaped call is a stateless call whatever header rides beside it.**
///
/// rmcp decides whether a request is served by a per-session object from the
/// BODY (`is_legacy_request`: `initialize`, the era's `_meta` keys, the
/// version) and never from `Mcp-Session-Id`. A holder classifier that read the
/// header instead would call this request a session, keep its key on the
/// per-request server object, and close the join at the end of the very call
/// that opened it - which is the bug the holder exists to close, reached
/// through a dual-era client or a proxy that echoes the header.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_era_call_carrying_a_session_id_is_still_a_stateless_peer() {
    let fx = serve_review_instance().await;

    // POST one presents the link, and names a session this process never
    // minted. rmcp routes it statelessly all the same.
    let read = call_as_session(
        fx.addr,
        1,
        "read_engram",
        json!({
            "identifier": "fresh",
            "domain": "team",
            "share_link": fx.token,
        }),
        &fx.bearer,
        Some("a-session-nobody-minted"),
    )
    .await;
    assert!(
        said(&read).contains("A page only alice has"),
        "the link opens her draft: {read}"
    );
    assert!(
        fx.engine.joins().holds(
            "bob",
            &crystalline_service::Holder::Token("bob".to_string()),
            "team",
            "alice",
            &fx.path
        ),
        "and the join is the token identity's, because that is what this request is"
    );

    // POST two, no header at all: the same holder, so the join is still there.
    let edited = call_as(
        fx.addr,
        2,
        "edit_engram",
        json!({
            "identifier": "fresh",
            "domain": "team",
            "operation": "append",
            "content": "bob's agent added this",
        }),
        &fx.bearer,
    )
    .await;
    assert!(
        said(&edited).contains("landed in alice's draft"),
        "the join outlived the request that opened it: {edited}"
    );
}

/// **The era's `_meta` decides the shape, and the version it names does not
/// get to overrule it.**
///
/// The half of rmcp's rule a version comparison alone cannot see.
/// `uses_legacy_lifecycle` is `!uses_discover_lifecycle && ProtocolVersion::has_initialize`,
/// and `uses_discover_lifecycle` asks only whether the era's two required
/// `_meta` keys are PRESENT - never what revision the first of them names
/// (rmcp 3.2.0 `tower.rs:390-398`, `model/meta.rs:518-530`). So a request
/// carrying both keys is routed statelessly even when it names `2025-11-25`,
/// and its server object lives for that one call.
///
/// This is the shape half of the classifier pinned ALONE, which
/// `an_era_call_carrying_a_session_id_is_still_a_stateless_peer` cannot do: the
/// session id there is one nothing minted, so the ownership clause defeats it
/// too. Here the id is minted by a real handshake and claimed for this very
/// account, so the ownership clause passes and only the shape can save the
/// join. Calling this a session would put the key on an object rmcp drops at
/// the end of the request, and the second POST below would find nothing.
///
/// The client shape it describes is a real one: a dual-era harness that holds
/// a legacy session and still attaches its SEP-2575 client context to every
/// request it sends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_era_meta_call_naming_a_legacy_revision_is_stateless_on_a_minted_session() {
    let fx = serve_review_instance().await;

    // A real handshake, so the id below is one this process minted and the gate
    // claimed for bob. Both halves of the ownership clause hold.
    let opened = post_as_at(
        fx.addr,
        &crate::support::initialize_body_as("dual-era-client"),
        "initialize",
        None,
        &fx.bearer,
        None,
        "2025-06-18",
    )
    .await;
    let session = minted_session_id(&opened);
    let negotiated = payload(&opened)["result"]["protocolVersion"]
        .as_str()
        .expect("the handshake names the revision it settled on")
        .to_string();
    let ready = post_as_at(
        fx.addr,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "notifications/initialized",
        None,
        &fx.bearer,
        Some(&session),
        &negotiated,
    )
    .await;
    assert!(ready.contains("202") || ready.contains("200"), "{ready}");

    // The call in question: the era's two required keys present, a pre-era
    // revision named in them and in the header to match, and the minted session
    // id riding along.
    let mut params = json!({
        "name": "read_engram",
        "arguments": {
            "identifier": "fresh",
            "domain": "team",
            "share_link": fx.token,
        }
    });
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": LEGACY,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "dual-era-client", "version": "9.9.9" },
    });
    let body = request(11, "tools/call", params).to_string();
    let read = post_as_at(
        fx.addr,
        &body,
        "tools/call",
        Some("read_engram"),
        &fx.bearer,
        Some(&session),
        LEGACY,
    )
    .await;
    assert!(
        read.contains("A page only alice has"),
        "the link opens her draft: {read}"
    );
    assert!(
        fx.engine.joins().holds(
            "bob",
            &crystalline_service::Holder::Token("bob".to_string()),
            "team",
            "alice",
            &fx.path
        ),
        "and the join is the token identity's, because an era `_meta` is a \
         stateless request whatever revision it names"
    );

    // And the proof that matters: a later POST still finds it.
    let edited = call_as(
        fx.addr,
        12,
        "edit_engram",
        json!({
            "identifier": "fresh",
            "domain": "team",
            "operation": "append",
            "content": "the dual-era client added this",
        }),
        &fx.bearer,
    )
    .await;
    assert!(
        said(&edited).contains("landed in alice's draft"),
        "the join outlived the request that opened it: {edited}"
    );
}

/// The session id a response minted, off the raw head.
fn minted_session_id(raw: &str) -> String {
    raw.split("\r\n")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("mcp-session-id")
                .then(|| value.trim().to_string())
        })
        .unwrap_or_else(|| panic!("a legacy handshake mints a session:\n{}", head_of(raw)))
}

/// One raw DELETE at the endpoint, which is how a client ends its session.
async fn delete_session(addr: std::net::SocketAddr, session: &str, bearer: &str, version: &str) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "DELETE / HTTP/1.1\r\n\
         Host: 127.0.0.1\r\n\
         Accept: application/json, text/event-stream\r\n\
         Connection: close\r\n\
         Authorization: Bearer {bearer}\r\n\
         MCP-Protocol-Version: {version}\r\n\
         Mcp-Session-Id: {session}\r\n\
         Content-Length: 0\r\n\r\n"
    );
    let _ = stream.write_all(request.as_bytes()).await;
    let _ = stream.flush().await;
    let mut sink = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(1500), stream.read_to_end(&mut sink)).await;
}

/// **A legacy session's join is that session's, and ends with it.**
///
/// The other half of what `holder_of` has to get right, and the one the fix
/// round could not show before: a legacy-shaped request on a session this
/// process minted IS served by a per-session object, so its join belongs to
/// that session and the transport ending the session is what ends it. Driven
/// over the wire end to end - handshake, tool call, DELETE - rather than by
/// calling `end_holder` by hand, because the question is whether production
/// ever reaches that ending at all.
///
/// The browser's join stands through all of it, which is the same property
/// `an_agents_join_ending_leaves_the_browsers_key_alone` pins from the REST
/// side, here against a session the transport really closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_sessions_draft_join_ends_when_the_transport_ends_the_session() {
    let fx = serve_review_instance().await;

    // A browser session of bob's, inside the same draft, which nothing below
    // may touch.
    let browser = crystalline_service::Holder::Browser("csrf-bob".to_string());
    let (browser_key, _) = match fx
        .engine
        .open_share_link(
            &fx.token,
            &crystalline_service::Scope::User {
                account: "bob".to_string(),
                admin: false,
            },
            &browser,
        )
        .await
        .expect("his window opens the link too")
    {
        crystalline_service::engine::OpenedLink::Joined { key, join } => (key, join),
        crystalline_service::engine::OpenedLink::ReadOnly(reason) => {
            panic!("his window is an editor and joins: {reason}")
        }
    };

    // The legacy handshake, which is the only shape that gets a session.
    let opened = post_as_at(
        fx.addr,
        &crate::support::initialize_body_as("legacy-join-test"),
        "initialize",
        None,
        &fx.bearer,
        None,
        "2025-06-18",
    )
    .await;
    let session = minted_session_id(&opened);
    let negotiated = payload(&opened)["result"]["protocolVersion"]
        .as_str()
        .expect("the handshake names the revision it settled on")
        .to_string();
    let ready = post_as_at(
        fx.addr,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "notifications/initialized",
        None,
        &fx.bearer,
        Some(&session),
        &negotiated,
    )
    .await;
    assert!(ready.contains("202") || ready.contains("200"), "{ready}");

    // A legacy-shaped tool call on that session presents the link.
    let body = request(
        7,
        "tools/call",
        json!({
            "name": "read_engram",
            "arguments": {
                "identifier": "fresh",
                "domain": "team",
                "share_link": fx.token,
            }
        }),
    )
    .to_string();
    let read = post_as_at(
        fx.addr,
        &body,
        "tools/call",
        Some("read_engram"),
        &fx.bearer,
        Some(&session),
        &negotiated,
    )
    .await;
    assert!(
        read.contains("A page only alice has"),
        "the link opens her draft on the session: {read}"
    );
    assert!(
        fx.engine.joins().holds(
            "bob",
            &crystalline_service::Holder::McpSession(session.clone()),
            "team",
            "alice",
            &fx.path
        ),
        "and the join belongs to the session that is serving it"
    );

    // The client ends its session. The join goes with it.
    delete_session(fx.addr, &session, &fx.bearer, &negotiated).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while fx.engine.joins().holds(
        "bob",
        &crystalline_service::Holder::McpSession(session.clone()),
        "team",
        "alice",
        &fx.path,
    ) && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !fx.engine.joins().holds(
            "bob",
            &crystalline_service::Holder::McpSession(session),
            "team",
            "alice",
            &fx.path
        ),
        "the session ended, so its join did"
    );
    assert!(
        fx.engine.joins().get(&browser_key, "bob").is_some(),
        "and his window is still working in the draft it joined"
    );
}

/// **A join a tool call opens after its session closed ends with that call.**
///
/// rmcp closes a session (`SessionManager::close_session`) while its request
/// handlers may still run: on a client `DELETE`, and since rmcp 3.14.0 also as
/// soon as the session's input ends, before the serve loop has waited for its
/// handlers. `CountingSessions::close_session` ends the session's draft joins
/// at that moment, so a call still running can open a join after it. That join
/// is remembered on the session's server object, and the object's last clone
/// going away when the call finishes is what ends it. Without that a join
/// would stay until the registry's idle window swept it half an hour later.
///
/// The hold proves the order: the link is presented, the call stops right
/// before the registry opens the join, the client ends the session, and only
/// then does the join open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_call_running_when_its_session_closes_leaves_no_draft_join() {
    let fx = serve_review_instance().await;

    let opened = post_as_at(
        fx.addr,
        &crate::support::initialize_body_as("legacy-join-test"),
        "initialize",
        None,
        &fx.bearer,
        None,
        "2025-06-18",
    )
    .await;
    let session = minted_session_id(&opened);
    let negotiated = payload(&opened)["result"]["protocolVersion"]
        .as_str()
        .expect("the handshake names the revision it settled on")
        .to_string();
    let ready = post_as_at(
        fx.addr,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "notifications/initialized",
        None,
        &fx.bearer,
        Some(&session),
        &negotiated,
    )
    .await;
    assert!(ready.contains("202") || ready.contains("200"), "{ready}");

    // The call presents the link and stops right before the join opens.
    let hold = fx.engine.hold_next_join();
    let body = request(
        7,
        "tools/call",
        json!({
            "name": "read_engram",
            "arguments": {
                "identifier": "fresh",
                "domain": "team",
                "share_link": fx.token,
            }
        }),
    )
    .to_string();
    let call = {
        let (addr, bearer, session, negotiated) = (
            fx.addr,
            fx.bearer.clone(),
            session.clone(),
            negotiated.clone(),
        );
        tokio::spawn(async move {
            post_as_at(
                addr,
                &body,
                "tools/call",
                Some("read_engram"),
                &bearer,
                Some(&session),
                &negotiated,
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(20), hold.reached())
        .await
        .expect("the call reaches the join and is held there");

    // The client ends its session while the call is still running.
    delete_session(fx.addr, &session, &fx.bearer, &negotiated).await;
    let after = post_as_at(
        fx.addr,
        &request(8, "tools/list", json!({})).to_string(),
        "tools/list",
        None,
        &fx.bearer,
        Some(&session),
        &negotiated,
    )
    .await;
    assert!(
        after.starts_with("HTTP/1.1 404"),
        "the session is closed before the held call goes on: {}",
        head_of(&after)
    );

    // Only now does the join open, after the close.
    hold.release();
    tokio::time::timeout(Duration::from_secs(20), hold.opened())
        .await
        .expect("the held call goes on and opens its join after the close");
    let _ = tokio::time::timeout(Duration::from_secs(20), call).await;

    let holders = [
        crystalline_service::Holder::McpSession(session.clone()),
        crystalline_service::Holder::Token("bob".to_string()),
    ];
    let holds_any = || {
        holders
            .iter()
            .any(|holder| !fx.engine.joins().held_by("bob", holder, "team").is_empty())
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while holds_any() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !holds_any(),
        "the call finished on a closed session, so no join of it remains"
    );
}

/// A caller with no account presenting a link is told so, not answered the
/// page the domain holds.
///
/// The read verb tolerates a refused JOIN - a grantee who may only read, an
/// account already working in as many drafts as this instance keeps open for
/// one - because the grant is what a read crosses on and those callers asked
/// for exactly what their grant is for. It must not tolerate a refusal that
/// says the link opened NOTHING: answering the base page in silence would let
/// an agent report somebody's draft when it read the team's page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_that_opens_nothing_is_said_out_loud_rather_than_read_past() {
    let fx = Harness::new().await;
    let addr = fx.http().await;
    let raw = modern_post(
        addr,
        1,
        "tools/call",
        json!({
            "name": "read_engram",
            "arguments": {
                "identifier": "manifest",
                "domain": "eng",
                "share_link": "dl_0000000000000000000000000000000000000000000000000000000000000000",
            }
        }),
    )
    .await;
    let answer = payload(&raw).to_string();
    assert!(
        answer.contains("binds to an account"),
        "the caller is told the link opened nothing for them: {answer}"
    );
    assert!(
        !answer.contains("Route here for eng questions"),
        "and is NOT quietly answered the page the domain holds: {answer}"
    );
}

// --- a create across folders is refused, never offered (#112) ---------------
//
// A plain create whose permalink an engram in ANOTHER folder answers to has no
// overwrite behind it: an overwrite replaces an engram where it lives and
// would be refused too. So the engine says so at once, without the collision
// marker, and no peer is offered an overwrite.

const ACROSS_REFUSAL: &str = "permalink 'taken' in domain 'eng' belongs to 'archive/taken.md' in folder 'archive', not in the domain root. A new engram cannot take the permalink of another engram: pick another title or folder, or change that engram in place with edit_engram";

/// A harness whose `taken` engram lives in `archive/`, moved there with its
/// permalink kept.
async fn taken_elsewhere() -> (Harness, std::path::PathBuf) {
    let h = Harness::new().await;
    let path = h.root.join("eng/archive/taken.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        format!("---\ntype: engram\ntitle: Taken\npermalink: taken\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Taken\n\n{FIRST_BODY}\n"),
    )
    .unwrap();
    h.engine.sync(None).await.unwrap();
    (h, path)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_create_across_folders_on_an_eliciting_peer_is_refused_without_a_round() {
    let (h, path) = taken_elsewhere().await;
    let before = std::fs::read(&path).unwrap();
    let mut wire = h.stdio().await;
    let refused = wire
        .open(eliciting(1, "tools/call", write_taken(SECOND_BODY, false)))
        .await;
    assert_ne!(
        refused["result"]["resultType"],
        json!("input_required"),
        "no question is put: {refused}"
    );
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert_eq!(message, ACROSS_REFUSAL, "{refused}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the owner is untouched"
    );
    assert!(
        !h.root.join("eng/taken.md").exists(),
        "and nothing landed at the root"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_create_across_folders_without_elicitation_gets_the_refusal_not_the_hint() {
    let (h, path) = taken_elsewhere().await;
    let before = std::fs::read(&path).unwrap();
    let mut wire = h.stdio().await;
    let refused = wire
        .open(modern(1, "tools/call", write_taken(SECOND_BODY, false)))
        .await;
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert_eq!(message, ACROSS_REFUSAL, "{refused}");
    assert!(!message.contains("pass overwrite=true"), "{message}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!h.root.join("eng/taken.md").exists());

    // And the tool says so before anybody calls it.
    let listed = wire.call(modern(2, "tools/list", json!({}))).await;
    let description = listed["result"]["tools"]
        .as_array()
        .expect("a tool list")
        .iter()
        .find(|tool| tool["name"] == json!("write_engram"))
        .and_then(|tool| tool["description"].as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        description.contains(
            "a permalink owned by an engram in another folder is refused whether or not overwrite is set, and no overwrite is offered for it"
        ),
        "{description}"
    );
}
