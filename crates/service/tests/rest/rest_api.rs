//! Drives the REST surface the HTTP endpoint mounts at `/api/v1` over a live TCP
//! listener, through the production router construction
//! (`crystalline_service::daemon::http_router`) rather than a hand-built
//! sub-router, so a regression in the mount point or in the nesting order
//! against the MCP fallback service fails here.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use crystalline_core::config::{
    AuthConfig, DomainEntry, GlobalConfig, ResponseFormat, ServiceConfig,
};
use crystalline_core::metrics::testing::record_all;
use crystalline_core::metrics::{Action, Options as Metrics};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::Engine;
use crystalline_service::daemon::http_router;
use crystalline_service::rest::usage::{Counted, action_of};
use crystalline_service::rest::{AuthStore, Role};

/// The startup-effective auth settings a test varies. Everything else is
/// the shared fixture below.
#[derive(Default)]
struct AuthOptions {
    /// `auth.anonymous`: serve a request that carries no identity.
    anonymous: bool,
    /// `auth.trusted_header`: the header a trusted proxy names the user in.
    trusted_header: Option<&'static str>,
    /// `auth.proxy_headers`: believe the standard `Remote-*` set a forward-auth
    /// proxy sets. Off by default, exactly as a fresh install has it.
    proxy_headers: bool,
    /// `auth.max_users`: how many accounts trusted-header provisioning may
    /// mint in total. `None` leaves the default cap (100) in place.
    max_users: Option<u32>,
    /// `auth.mcp`: require every MCP connection over HTTP to authenticate.
    /// `None` leaves the key unset (off, the legacy open tier), which is also
    /// what lets an unset `oauth` below follow it.
    mcp: Option<bool>,
    /// `auth.oauth`: serve OAuth for MCP clients. `None` leaves the key
    /// unset, so it follows `auth.mcp` and `service.ui` the way the config
    /// layer derives it; `Some` sets it explicitly either way.
    oauth: Option<bool>,
    /// `service.api`: serve the JSON API under `/api/v1`. `None` leaves the
    /// default of on in place.
    api: Option<bool>,
    /// `service.ui`: serve the embedded web UI. `None` leaves the default of
    /// on in place.
    ui: Option<bool>,
}

/// Build the same kind of engine the other service integration tests use: a
/// real temp-directory domain (files are the source of truth) synced into an
/// in-memory Turso store, response format pinned to plain JSON so assertions
/// don't have to account for TOON framing, and `opts` in the auth block.
///
/// `extra` engrams are seeded into `eng` beyond [`FIXTURE_ENGRAMS`], named by
/// domain-relative path. The shared fixture is
/// three engrams because most tests want a small, stable domain; the folder
/// and tree tests want shapes it deliberately does not have (a sibling folder
/// whose name starts like another, or more engrams in one folder than a tree
/// level shows), so they seed their own rather than growing everyone's.
async fn build_engine_with(
    opts: AuthOptions,
    extra: &[String],
) -> (tempfile::TempDir, Arc<Engine>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig {
        auth: Some(AuthConfig {
            trusted_header: opts.trusted_header.map(str::to_string),
            proxy_headers: opts.proxy_headers.then_some(true),
            anonymous: Some(opts.anonymous),
            mcp: opts.mcp,
            oauth: opts.oauth,
            max_users: opts.max_users,
            oidc: None,
            login: None,
            invites: None,
        }),
        ..GlobalConfig::default()
    };
    let dir = root.join("eng");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n",
    )
    .unwrap();
    // A handful of engrams, so the listing and tree endpoints have real
    // structure to report: one at the root, one a folder down, one two down.
    for engram in FIXTURE_ENGRAMS {
        let path = dir.join(engram.path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, engram.markdown()).unwrap();
    }
    for rel in extra {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // The permalink is the path without its suffix, which is what a real
        // domain writes for an engram in a folder.
        let permalink = rel.trim_end_matches(".md");
        std::fs::write(
            &path,
            format!(
                "---\ntype: engram\ntitle: {permalink}\npermalink: {permalink}\ntags:\n  - eng\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {permalink}\n\nA seeded engram.\n"
            ),
        )
        .unwrap();
    }
    cfg.domains
        .insert("eng".to_string(), DomainEntry::file(dir));
    // A registered domain that holds nothing, so "this domain does not exist"
    // and "this domain is empty" are both reachable and visibly different. It
    // is virtual because a file domain always has its MANIFEST indexed and so
    // is never truly empty. Registered after `eng`, and the config keeps
    // insertion order, so the listing's first domain is still `eng`.
    cfg.domains
        .insert("void".to_string(), DomainEntry::virtual_domain());
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        api: opts.api,
        ui: opts.ui,
        ..ServiceConfig::default()
    });
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        Some(config_path),
    ));
    engine.sync(None).await.unwrap();
    (tmp, engine)
}

/// One fixture engram: where it lives, what it is called, and the frontmatter
/// that lets a filtered listing tell it apart from its siblings.
struct FixtureEngram {
    /// The domain-relative path the file is written at.
    path: &'static str,
    /// The engram title.
    title: &'static str,
    /// The permalink it carries, folder-shaped for the nested ones the way a
    /// real domain writes them.
    permalink: &'static str,
    /// The engram `type`.
    engram_type: &'static str,
    /// The tag it carries beside the shared `eng` one.
    tag: &'static str,
    /// The title this engram declares a `relates_to` relation onto, if any, so
    /// the fixture domain holds a real edge for the context endpoint to walk.
    relates_to: Option<&'static str>,
}

impl FixtureEngram {
    /// This engram's markdown, in the shape a sync indexes: the frontmatter the
    /// format layer requires plus a body, so the fixture domain holds real rows
    /// rather than empty files.
    fn markdown(&self) -> String {
        let FixtureEngram {
            title,
            permalink,
            engram_type,
            tag,
            relates_to,
            ..
        } = *self;
        let slug = title.to_ascii_lowercase();
        let relation = relates_to
            .map(|target| format!("\n- relates_to [[{target}]]\n"))
            .unwrap_or_default();
        format!(
            "---\ntype: {engram_type}\ntitle: {title}\npermalink: {permalink}\ntags:\n  - eng\n  - {tag}\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {title}\n\nA rule about {slug}.\n{relation}"
        )
    }
}

/// The seeded engrams: one at the root, one a folder down, one two down. The
/// nested two carry folder-shaped permalinks, so the detail route is exercised
/// on a permalink with slashes in it, and the types and tags differ so a
/// filtered listing has something to select on. Beta relates to Alpha, so the
/// domain holds one edge and the context endpoint has a neighborhood to return.
const FIXTURE_ENGRAMS: [FixtureEngram; 3] = [
    FixtureEngram {
        path: "alpha.md",
        title: "Alpha",
        permalink: "alpha",
        engram_type: "engram",
        tag: "root",
        relates_to: None,
    },
    FixtureEngram {
        path: "notes/beta.md",
        title: "Beta",
        permalink: "notes/beta",
        engram_type: "guide",
        tag: "nested",
        relates_to: Some("Alpha"),
    },
    FixtureEngram {
        path: "notes/deep/gamma.md",
        title: "Gamma",
        permalink: "notes/deep/gamma",
        engram_type: "engram",
        tag: "nested",
        relates_to: None,
    },
];

/// Bind `http_router` on an ephemeral loopback port and serve it on a
/// background task for the duration of the test.
fn serve_test_router(engine: Arc<Engine>, auth: Arc<AuthStore>) -> std::net::SocketAddr {
    let router = http_router(engine, Arc::new(AtomicUsize::new(0)), &[], auth, None).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        // Served the way `run_http` serves it, connect info included: the peer
        // address the first-run setup route reads lives in the extensions this
        // adds, and a plain router would leave it missing.
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr
}

/// A served router plus the pieces a test needs to reach behind it. The temp
/// directory owns both the domain and the auth database, so it must outlive
/// every request.
struct Fixture {
    addr: std::net::SocketAddr,
    auth: Arc<AuthStore>,
    _tmp: tempfile::TempDir,
}

impl Fixture {
    /// The bytes of one seeded engram as they sit on disk, the source of truth
    /// a response is checked against.
    fn engram_bytes(&self, path: &str) -> Vec<u8> {
        std::fs::read(self._tmp.path().join("eng").join(path)).unwrap()
    }
}

/// Serve the production router over a fixture engine. The returned guard owns
/// the domain's temp directory and must outlive the requests.
async fn serve_test_router_with_fixture() -> (std::net::SocketAddr, tempfile::TempDir) {
    let fixture = serve_with_auth(AuthOptions::default()).await;
    (fixture.addr, fixture._tmp)
}

/// The auth fixture: the production router over an engine carrying `opts`, with
/// an auth database in the same temp directory the test can seed accounts in.
async fn serve_with_auth(opts: AuthOptions) -> Fixture {
    serve_with_auth_and(opts, &[]).await
}

/// [`serve_with_auth`] over a domain carrying `extra` engrams beyond the
/// shared fixture.
async fn serve_with_auth_and(opts: AuthOptions, extra: &[String]) -> Fixture {
    let (tmp, engine) = build_engine_with(opts, extra).await;
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    let addr = serve_test_router(engine, auth.clone());
    Fixture {
        addr,
        auth,
        _tmp: tmp,
    }
}

/// The fixture with `auth.anonymous` on: the shortest way to reach a data
/// route with an identity the guard accepts.
async fn serve_anonymous() -> Fixture {
    serve_with_auth(AuthOptions {
        anonymous: true,
        ..AuthOptions::default()
    })
    .await
}

/// The anonymous fixture over a domain carrying `extra` engrams beyond the
/// shared three, for the tests about folder shape and scale.
async fn serve_anonymous_with(extra: &[String]) -> Fixture {
    serve_with_auth_and(
        AuthOptions {
            anonymous: true,
            ..AuthOptions::default()
        },
        extra,
    )
    .await
}

/// The same fixture with one viewer account, `ada` / `s3cret`, already added.
async fn serve_with_ada(opts: AuthOptions) -> Fixture {
    let fixture = serve_with_auth(opts).await;
    fixture
        .auth
        .add_user("ada", "Ada", None, Role::Viewer, "s3cret-s3cret")
        .await
        .unwrap();
    fixture
}

/// The same fixture with one admin account, `root` / `rootpw`, already added
/// and logged in. Returns the fixture beside that session's cookie and CSRF
/// token, which every admin-route request needs.
async fn serve_as_admin(opts: AuthOptions) -> (Fixture, String, String) {
    let fixture = serve_with_auth(opts).await;
    fixture
        .auth
        .add_user("root", "Root", None, Role::Admin, "rootpw-rootpw")
        .await
        .unwrap();
    let (token, csrf) = login(fixture.addr, "root", "rootpw-rootpw").await;
    (fixture, token, csrf)
}

/// A client with proxy discovery disabled: the target is loopback, where a
/// system proxy must never be consulted anyway, and reqwest's platform proxy
/// lookup can block for a minute on a machine with a managed network
/// configuration.
fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// GET a path off the test server.
async fn get(addr: std::net::SocketAddr, path: &str) -> reqwest::Response {
    client()
        .get(format!("http://{addr}{path}"))
        .send()
        .await
        .unwrap()
}

/// GET a path off the test server, carrying an `If-None-Match` header.
async fn get_if_none_match(
    addr: std::net::SocketAddr,
    path: &str,
    if_none_match: &str,
) -> reqwest::Response {
    client()
        .get(format!("http://{addr}{path}"))
        .header("if-none-match", if_none_match)
        .send()
        .await
        .unwrap()
}

/// A header as a string, failing by name when it is missing.
fn header(resp: &reqwest::Response, name: &str) -> String {
    resp.headers()
        .get(name)
        .unwrap_or_else(|| panic!("the response carries `{name}`: {:?}", resp.headers()))
        .to_str()
        .unwrap()
        .to_string()
}

/// A request carrying a session's cookie and its CSRF token, the shape every
/// mutating request from the browser client has. The caller adds a body and
/// sends it.
fn as_session(
    addr: std::net::SocketAddr,
    method: reqwest::Method,
    path: &str,
    token: &str,
    csrf: &str,
) -> reqwest::RequestBuilder {
    client()
        .request(method, format!("http://{addr}{path}"))
        .header("cookie", format!("fluid_session={token}"))
        .header("x-csrf-token", csrf)
}

/// The field names one user object carries, which is the whole contract: the
/// six columns the CLI's `users list --json` prints and nothing else.
fn user_fields(user: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = user
        .as_object()
        .expect("a user is an object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// The `name` of every account in a `{"users": [...]}` envelope.
fn user_names(body: &serde_json::Value) -> Vec<String> {
    body["users"]
        .as_array()
        .expect("the listing carries a users array")
        .iter()
        .map(|u| u["name"].as_str().unwrap().to_string())
        .collect()
}

/// Log in as `name`, returning the session cookie value and the CSRF token.
async fn login(addr: std::net::SocketAddr, name: &str, password: &str) -> (String, String) {
    let resp = client()
        .post(format!("http://{addr}/api/v1/auth/login"))
        .json(&serde_json::json!({"name": name, "password": password}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "login must succeed");
    let cookie = session_cookie(&resp).expect("login must set the session cookie");
    let body: serde_json::Value = resp.json().await.unwrap();
    let csrf = body["csrf"].as_str().expect("login returns a csrf token");
    (cookie, csrf.to_string())
}

/// The `fluid_session` value out of a response's `Set-Cookie`, or `None` when
/// the response carries no session cookie.
fn session_cookie(resp: &reqwest::Response) -> Option<String> {
    let raw = set_cookie(resp)?;
    let value = raw.split(';').next()?.trim();
    value.strip_prefix("fluid_session=").map(str::to_string)
}

/// The raw `Set-Cookie` header for `fluid_session`, attributes and all.
fn set_cookie(resp: &reqwest::Response) -> Option<String> {
    resp.headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("fluid_session="))
        .map(str::to_string)
}

/// The `path` of every engram a tree response lists, in the order it listed
/// them.
fn engram_paths(tree: &serde_json::Value) -> Vec<String> {
    tree["engrams"]
        .as_array()
        .expect("a tree response carries an engrams array")
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_string())
        .collect()
}

/// The `permalink` of every hit a listing returned, in the order it returned
/// them.
fn hit_permalinks(page: &serde_json::Value) -> Vec<String> {
    page["hits"]
        .as_array()
        .expect("a listing carries a hits array")
        .iter()
        .map(|h| h["permalink"].as_str().unwrap().to_string())
        .collect()
}

/// The `permalink` of every node a context or graph response returned, in the
/// order it returned them: the anchors first, then the neighborhood by rank.
fn node_permalinks(context: &serde_json::Value) -> Vec<String> {
    context["nodes"]
        .as_array()
        .expect("a context response carries a nodes array")
        .iter()
        .map(|n| n["permalink"].as_str().unwrap().to_string())
        .collect()
}

/// The `name` of every entry in one of a vocabulary response's count lists.
fn names(list: &serde_json::Value) -> Vec<String> {
    list.as_array()
        .expect("a vocabulary list is an array")
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

/// The lowercase hex SHA-256 digest of `bytes`, computed here rather than
/// asked of the server: the point of the ETag assertions is that the validator
/// the API sends is the digest of the markdown, independently arrived at.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The capability probe answers without an identity, which is what lets the UI
/// decide whether to show a login form: no user, and `anonymous` false because
/// this instance does not serve unidentified callers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn me_reports_capabilities_without_an_identity() {
    let (addr, _guard) = serve_test_router_with_fixture().await;
    let resp = get(addr, "/api/v1/auth/me").await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["user"].is_null());
    assert_eq!(body["anonymous"], false);
    assert_eq!(body["version"], crystalline_core::VERSION);
    assert!(body["read_only"].is_boolean());
    assert_eq!(
        body["oauth"], false,
        "this fixture leaves auth.mcp unset, so the followed auth.oauth is off: {body}"
    );
}

/// With `auth.anonymous` on, the same probe reports that the caller is being
/// served anonymously, so the UI can browse instead of prompting for a login.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn me_reports_anonymous_access_when_it_is_enabled() {
    let fixture = serve_with_auth(AuthOptions {
        anonymous: true,
        ..AuthOptions::default()
    })
    .await;
    let body: serde_json::Value = get(fixture.addr, "/api/v1/auth/me")
        .await
        .json()
        .await
        .unwrap();
    assert!(body["user"].is_null());
    assert_eq!(body["anonymous"], true);
    assert!(
        body["csrf"].is_null(),
        "the anonymous viewer has no session and so no token: {body}"
    );
}

/// The probe reissues the session's CSRF token, and it is the same one login
/// minted.
///
/// This is what makes a reload survivable. The session cookie is `HttpOnly`, so
/// a refreshed page still holds a live session but has lost the token login
/// handed it in a response body; without this it could neither log out nor
/// write, and its only way back would be logging in again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn me_reissues_the_sessions_csrf_token() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let (token, csrf) = login(fixture.addr, "ada", "s3cret-s3cret").await;
    let body: serde_json::Value = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["user"]["name"], "ada");
    assert_eq!(
        body["csrf"], csrf,
        "the probe hands back the token login minted: {body}"
    );

    // And the reissued token is usable, which is the whole point: a browser
    // that only ever saw this response can still send a mutating request.
    let resp = client()
        .post(format!("http://{}/api/v1/auth/logout", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .header("x-csrf-token", body["csrf"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "the reissued token passes the CSRF check"
    );
}

/// A request carrying no session gets no token, so a client cannot mistake an
/// unauthenticated probe for a usable one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn me_carries_no_csrf_token_without_a_session() {
    let (addr, _guard) = serve_test_router_with_fixture().await;
    let body: serde_json::Value = get(addr, "/api/v1/auth/me").await.json().await.unwrap();
    assert!(body["csrf"].is_null(), "{body}");
}

/// An unknown path under the mount answers in problem+json rather than falling
/// through to the MCP transport. Reached with an identity: the guard runs ahead
/// of routing, so an unauthenticated caller is answered 401 and never learns
/// which paths exist (see `data_routes_401_without_identity_when_not_anonymous`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_api_path_is_problem_json() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let (token, _) = login(fixture.addr, "ada", "s3cret-s3cret").await;
    let resp = client()
        .get(format!("http://{}/api/v1/nope", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    assert_eq!(resp.headers()["content-type"], "application/problem+json");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], 404);
    assert_eq!(body["title"], "not found");
}

/// Whether `id` is what the server mints: 16 hex characters.
fn minted(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Every answer names its request, so a person can report it and an operator
/// can find its log lines: one the server made when the request brought none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_without_an_id_gets_one_in_the_response_header() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    for path in ["/api/v1/auth/me", "/api/v1/nope", "/health"] {
        let resp = get(fixture.addr, path).await;
        let id = header(&resp, "x-request-id");
        assert!(minted(&id), "{path}: {id:?}");
    }
    let first = header(&get(fixture.addr, "/api/v1/auth/me").await, "x-request-id");
    let second = header(&get(fixture.addr, "/api/v1/auth/me").await, "x-request-id");
    assert_ne!(first, second, "every request gets its own");
}

/// An ingress or a load balancer that sets `x-request-id` keeps its id, so
/// its own log and ours name a request the same. An id of another shape is
/// replaced: what a client sends never reaches a log line unchecked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_valid_incoming_request_id_is_kept_and_a_malformed_one_replaced() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let with_id = |id: &str| {
        client()
            .get(format!("http://{}/api/v1/auth/me", fixture.addr))
            .header("x-request-id", id)
    };
    for kept in ["Root-1-67a2b3c4.abc_DEF-9", &"a".repeat(64)] {
        let resp = with_id(kept).send().await.unwrap();
        assert_eq!(header(&resp, "x-request-id"), kept);
    }
    for malformed in ["", &"a".repeat(65), "a b", "a/b", "id;drop"] {
        let resp = with_id(malformed).send().await.unwrap();
        let id = header(&resp, "x-request-id");
        assert!(minted(&id), "{malformed:?} must be replaced, got {id:?}");
    }
}

/// A served fixture whose next file upload fails on the server's side: the
/// folder it goes into is a plain file. Returns the admin's session too.
async fn serve_with_a_blocked_folder() -> (Fixture, String, String) {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    std::fs::write(fixture._tmp.path().join("eng").join("assets"), "a file").unwrap();
    (fixture, token, csrf)
}

/// Upload into the blocked folder, which fails with an I/O error that names
/// the server's own path.
async fn upload_into_the_blocked_folder(
    fixture: &Fixture,
    token: &str,
    csrf: &str,
) -> reqwest::Response {
    as_session(
        fixture.addr,
        reqwest::Method::PUT,
        "/api/v1/domains/eng/files/assets/a.txt",
        token,
        csrf,
    )
    .header("content-type", "text/plain")
    .body("x")
    .send()
    .await
    .unwrap()
}

/// A failure on the server's side is one ERROR line an operator can find by
/// the id the person reports, naming the route template (never the path with
/// its values), the account and the whole cause, which is where the server's
/// path is allowed to be.
#[tokio::test]
async fn a_500_logs_one_error_line_with_request_id_route_and_cause_chain() {
    let (logs, _guard) = crate::support::capture_logs();
    let (fixture, token, csrf) = serve_with_a_blocked_folder().await;
    let resp = upload_into_the_blocked_folder(&fixture, &token, &csrf).await;
    let id = header(&resp, "x-request-id");
    assert_eq!(resp.status(), 500, "{}", resp.text().await.unwrap());
    let failed: Vec<String> = logs
        .lines()
        .into_iter()
        .filter(|line| line.contains("request failed"))
        .collect();
    assert_eq!(failed.len(), 1, "one line per failure: {failed:#?}");
    let line = &failed[0];
    assert!(line.starts_with("ERROR"), "{line}");
    assert!(line.contains(&format!("request_id=\"{id}\"")), "{line}");
    assert!(line.contains("method=\"PUT\""), "{line}");
    assert!(
        line.contains("route=\"/domains/{domain}/files/"),
        "the matched template: {line}"
    );
    assert!(line.contains("status=500"), "{line}");
    assert!(line.contains("account=\"root\""), "{line}");
    // The field is quoted, so a Windows path shows its backslashes doubled.
    let blocked = fixture._tmp.path().join("eng").join("assets");
    let blocked = blocked.to_string_lossy().replace('\\', "\\\\");
    assert!(
        line.contains("error=") && line.contains(&blocked),
        "the cause names what failed where: {line}"
    );
}

/// The person who hit a failure on the server's side reads one sentence with
/// the id to report, and nothing of the server's inside: no path, no
/// library's error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_500_body_carries_the_request_id_and_no_internal_path() {
    let (fixture, token, csrf) = serve_with_a_blocked_folder().await;
    let resp = upload_into_the_blocked_folder(&fixture, &token, &csrf).await;
    assert_eq!(resp.status(), 500);
    let id = header(&resp, "x-request-id");
    let text = resp.text().await.unwrap();
    let tmp = fixture._tmp.path().to_string_lossy().to_string();
    assert!(!text.contains(&tmp), "no server path in the answer: {text}");
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["request_id"], id.as_str());
    assert_eq!(
        body["detail"],
        format!(
            "Something went wrong on the server. Report this request id to your \
             administrator: {id}."
        )
    );
}

/// A refusal is the caller's business, not the operator's: a 404 writes
/// nothing at INFO or above, only a DEBUG line with its id.
#[tokio::test]
async fn a_404_logs_nothing_at_info() {
    let (logs, _guard) = crate::support::capture_logs();
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let (token, _) = login(fixture.addr, "ada", "s3cret-s3cret").await;
    let resp = client()
        .get(format!(
            "http://{}/api/v1/domains/eng/engrams/ghost",
            fixture.addr
        ))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    let id = header(&resp, "x-request-id");
    assert!(minted(&id), "{id:?}");
    let loud: Vec<String> = logs
        .lines()
        .into_iter()
        .filter(|line| !line.starts_with("DEBUG") && !line.starts_with("TRACE"))
        .filter(|line| line.contains(&id) || line.contains("request failed"))
        .collect();
    assert!(loud.is_empty(), "nothing at INFO or above: {loud:#?}");
    assert!(
        logs.lines().iter().any(|line| line.starts_with("DEBUG")
            && line.contains(&format!("request_id=\"{id}\""))
            && line.contains("status=404")),
        "{:#?}",
        logs.lines()
    );
}

/// The REST mount must not shadow what the liveness probe and the MCP
/// transport already own: `/api/v1` nests ahead of the fallback service, and
/// everything outside it keeps its old behaviour.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_probe_still_answers_beside_the_rest_mount() {
    let (addr, _guard) = serve_test_router_with_fixture().await;
    let resp = get(addr, "/health").await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ok");
}

/// The login round trip: credentials in, a session cookie out, and the next
/// request identified as that account without sending anything but the cookie.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_sets_cookie_and_me_identifies() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let resp = client()
        .post(format!("http://{}/api/v1/auth/login", fixture.addr))
        .json(&serde_json::json!({"name": "ada", "password": "s3cret-s3cret"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let raw = set_cookie(&resp).expect("login sets the session cookie");
    assert!(raw.contains("HttpOnly"), "cookie must be HttpOnly: {raw}");
    assert!(raw.contains("SameSite=Lax"), "cookie must be Lax: {raw}");
    assert!(
        raw.split("; ").any(|part| part == "Path=/"),
        "a root server's session cookie covers exactly Path=/: {raw}"
    );
    assert!(
        !raw.contains("Secure"),
        "a loopback request gets a cookie usable over plain http: {raw}"
    );
    let token = session_cookie(&resp).unwrap();
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["user"]["name"], "ada");
    assert_eq!(body["user"]["role"], "viewer");
    assert!(body["csrf"].as_str().is_some_and(|c| !c.is_empty()));
    assert!(
        !body["user"].as_object().unwrap().contains_key("pass_hash"),
        "no password material may reach the client"
    );

    let me: serde_json::Value = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["user"]["name"], "ada");
    assert_eq!(me["anonymous"], false);
}

/// A name that differs only in case is the same account, and the stored name is
/// the folded one the store keys on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_folds_the_name_case() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let (token, _) = login(fixture.addr, "  AdA ", "s3cret-s3cret").await;
    let me: serde_json::Value = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["user"]["name"], "ada");
}

/// Every way a login can fail answers the same 401 problem detail, so a caller
/// cannot tell an unknown name from a wrong password.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_login_is_an_indistinguishable_401() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let mut bodies = Vec::new();
    for (name, password) in [
        ("ada", "wrong"),
        ("ghost", "s3cret-s3cret"),
        ("", "s3cret-s3cret"),
    ] {
        let resp = client()
            .post(format!("http://{}/api/v1/auth/login", fixture.addr))
            .json(&serde_json::json!({"name": name, "password": password}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "login as {name:?} must be refused");
        assert_eq!(resp.headers()["content-type"], "application/problem+json");
        assert!(
            set_cookie(&resp).is_none(),
            "a refused login sets no session cookie"
        );
        bodies.push(resp.text().await.unwrap());
    }
    assert!(
        bodies.windows(2).all(|w| w[0] == w[1]),
        "every refusal must read the same: {bodies:?}"
    );
}

/// The guard runs ahead of routing, so an unauthenticated caller is told to
/// authenticate rather than being told which paths exist. Every data route is
/// checked, not just one: a route registered below the guard layer instead of
/// above it would serve its payload to anybody, and only asking it would say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_routes_401_without_identity_when_not_anonymous() {
    let fixture = serve_with_auth(AuthOptions::default()).await;
    for path in [
        // The document describing this API is guarded like the data it
        // describes: it is deliberately not in `PUBLIC_PATHS`, because handing
        // an unauthenticated caller every path and parameter would undo what
        // answering 401 ahead of routing is for. Tooling reads the committed
        // `crates/service/openapi/fluid-v1.json` instead, so nothing needs it
        // open.
        "/api/v1/openapi.json",
        // A path nothing mounts, which must answer 401 rather than 404. The
        // published document claims an unauthenticated caller never learns
        // which paths exist, and that claim rests on the fallback being
        // registered above the guard layer: without this line, moving it below
        // would start mapping the API out for anybody and no test would say so.
        "/api/v1/nope",
        "/api/v1/domains",
        "/api/v1/domains/eng/tree",
        "/api/v1/domains/eng/manifest",
        "/api/v1/domains/eng/engrams",
        "/api/v1/domains/eng/engrams/alpha",
        "/api/v1/domains/eng/engrams/notes/deep/gamma",
        "/api/v1/domains/eng/inbound/alpha",
        "/api/v1/search",
        "/api/v1/vocabulary",
        "/api/v1/context",
        "/api/v1/activity",
        "/api/v1/graph",
        "/api/v1/evolve",
        "/api/v1/events",
        "/api/v1/users",
        "/api/v1/users/ada",
    ] {
        let resp = get(fixture.addr, path).await;
        assert_eq!(resp.status(), 401, "{path} must be guarded");
        assert_eq!(resp.headers()["content-type"], "application/problem+json");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["status"], 401);
    }
}

/// The served document is the same one the snapshot pins, so a client that does
/// reach the route reads exactly what the committed artifact says.
///
/// Asserted over the wire rather than only in `openapi_snapshot.rs`, because
/// that test never mounts a router: this is what says the route is wired to
/// `openapi_document` and not to some second, drifting construction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openapi_route_serves_the_document_the_snapshot_pins() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let (token, _) = login(fixture.addr, "ada", "s3cret-s3cret").await;
    let resp = client()
        .get(format!("http://{}/api/v1/openapi.json", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let served: serde_json::Value = resp.json().await.unwrap();
    let generated = serde_json::to_value(crystalline_service::rest::openapi_document()).unwrap();
    assert_eq!(served, generated, "the route serves the document verbatim");
    assert_eq!(served["info"]["version"], "v1");
}

/// A logged-in caller passes the guard and is served the data itself: the
/// session cookie alone is enough to read the domain listing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_routes_pass_the_guard_with_a_session() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let (token, _) = login(fixture.addr, "ada", "s3cret-s3cret").await;
    let resp = client()
        .get(format!("http://{}/api/v1/domains", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "past the guard, into the handler");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["domains"][0]["name"], "eng");
}

/// With `auth.anonymous` on, an unidentified caller is served as a viewer, so
/// the guard lets the request through to the data itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anonymous_access_passes_the_guard() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains").await;
    assert_eq!(resp.status(), 200, "past the guard, into the handler");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["domains"][0]["name"], "eng");
}

/// The trusted-header path: the proxy has already authenticated the caller, so
/// the header names the account and one is provisioned at viewer on first sight.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_header_maps_identity() {
    let fixture = serve_with_auth(AuthOptions {
        trusted_header: Some("remote-user"),
        ..AuthOptions::default()
    })
    .await;
    let probe = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("remote-user", "Bob")
        .send()
        .await
        .unwrap();
    assert!(
        session_cookie(&probe).is_some(),
        "the probe mints a session for a trusted-header identity too"
    );
    let me: serde_json::Value = probe.json().await.unwrap();
    assert_eq!(me["user"]["name"], "bob", "the name is folded by the store");
    assert_eq!(me["user"]["display"], "Bob");
    assert_eq!(me["user"]["role"], "viewer");
    assert!(
        me["csrf"].as_str().is_some_and(|tok| !tok.is_empty()),
        "one CSRF rule for every identity mode: the probe hands a \
         trusted-header identity the token its mutating requests must echo. \
         See `check_csrf`. Body: {me}"
    );

    let users = fixture.auth.list_users().await.unwrap();
    assert_eq!(users.len(), 1, "the account was provisioned once");
    assert_eq!(users[0].name, "bob");

    // A data route is served with the header alone: no cookie, no login.
    let resp = client()
        .get(format!("http://{}/api/v1/domains", fixture.addr))
        .header("remote-user", "bob")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "past the guard, into the handler");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["domains"][0]["name"], "eng");
}

/// The header is only believed when it is configured: an instance that has not
/// been told to trust a proxy ignores whatever a client sends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unconfigured_trusted_header_is_ignored() {
    let fixture = serve_with_auth(AuthOptions::default()).await;
    let resp = client()
        .get(format!("http://{}/api/v1/domains", fixture.addr))
        .header("remote-user", "bob")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    assert!(fixture.auth.list_users().await.unwrap().is_empty());
}

/// A disabled account is refused even when the proxy vouches for it: the store
/// hands back disabled accounts as ordinary users, so the refusal is here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disabled_account_is_refused_on_the_trusted_header() {
    let fixture = serve_with_auth(AuthOptions {
        trusted_header: Some("remote-user"),
        ..AuthOptions::default()
    })
    .await;
    fixture
        .auth
        .add_user("bob", "Bob", None, Role::Editor, "pw")
        .await
        .unwrap();
    fixture.auth.set_disabled("bob", true).await.unwrap();
    let resp = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("remote-user", "bob")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    assert_eq!(resp.headers()["content-type"], "application/problem+json");
}

/// A trusted-header value with internal whitespace cannot normalize into a
/// login name (see `auth_store::normalize_account_name`). Before this task that
/// refusal fell through the generic `anyhow` conversion and answered `500`;
/// the caller cannot fix the proxy's header, so it must be a `403` naming the
/// problem, not an opaque server error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_trusted_header_name_with_spaces_is_refused_as_403() {
    let fixture = serve_with_auth(AuthOptions {
        trusted_header: Some("remote-user"),
        ..AuthOptions::default()
    })
    .await;
    let resp = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("remote-user", "ada lovelace")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    assert_eq!(resp.headers()["content-type"], "application/problem+json");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        body["detail"].as_str().unwrap().contains("whitespace"),
        "the message must be actionable, not opaque: {body}"
    );
    assert!(
        fixture.auth.list_users().await.unwrap().is_empty(),
        "no account was minted for a name that cannot normalize"
    );
}

/// `auth.max_users` bounds trusted-header provisioning: once the cap is
/// reached, a request naming a new identity is refused `403` rather than
/// minting past it, while an account that already exists keeps resolving.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_header_provisioning_is_capped() {
    let fixture = serve_with_auth(AuthOptions {
        trusted_header: Some("remote-user"),
        max_users: Some(1),
        ..AuthOptions::default()
    })
    .await;

    let first = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("remote-user", "ada")
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200, "the first account is under the cap");

    let refused = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("remote-user", "bob")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(
        refused.headers()["content-type"],
        "application/problem+json"
    );
    let body: serde_json::Value = refused.json().await.unwrap();
    assert!(
        !body["detail"].as_str().unwrap().contains("auth.max_users"),
        "a person reads plain words, and the setting goes to the log: {body}"
    );

    // The existing account still resolves, whatever the count-vs-cap state.
    let still = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("remote-user", "ada")
        .send()
        .await
        .unwrap();
    assert_eq!(still.status(), 200);

    let names: Vec<String> = fixture
        .auth
        .list_users()
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.name)
        .collect();
    assert_eq!(names, vec!["ada".to_string()]);
}

// --- auth.proxy_headers: the forward-auth quartet -------------------------
//
// The mode a reverse proxy that has already authenticated the person turns on:
// `Remote-User` names them, `Remote-Name` and `Remote-Email` say how to show
// them, `Remote-Groups` is read and thrown away until claim mapping exists.
// It is trust-the-proxy by construction, so the tests below pin both halves of
// the boundary: nothing is believed while the mode is off, and while it is on
// an identity is keyed on `(proxy, <forwarded user>)` in the identity-link
// table rather than on whatever local account happens to share its name.

/// The spoof pin. With the mode off, a request carrying the whole quartet is
/// resolved exactly as one carrying none of it: no identity, no account, 401.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_headers_are_ignored_until_the_mode_is_on() {
    let fixture = serve_with_auth(AuthOptions::default()).await;
    let resp = client()
        .get(format!("http://{}/api/v1/domains", fixture.addr))
        .header("Remote-User", "mallory")
        .header("Remote-Name", "Mallory")
        .header("Remote-Email", "mallory@example.test")
        .header("Remote-Groups", "admins")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        401,
        "a spoofed header buys nothing while the mode is off"
    );
    assert!(
        fixture.auth.list_users().await.unwrap().is_empty(),
        "and it provisions nothing"
    );
}

/// The mode on: the first arrival provisions one account with the presentation
/// the proxy sent and one `proxy` identity link, and the next request on the
/// same forwarded user lands in that same account rather than minting another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_headers_provision_once_and_return_on_the_same_subject() {
    let fixture = serve_with_auth(AuthOptions {
        proxy_headers: true,
        ..AuthOptions::default()
    })
    .await;
    let probe = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "Ada")
        .header("Remote-Name", "Ada Lovelace")
        .header("Remote-Email", "ada@example.test")
        .header("Remote-Groups", "eng,ops")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), 200);
    let me: serde_json::Value = probe.json().await.unwrap();
    assert_eq!(me["user"]["name"], "ada", "the name is folded");
    assert_eq!(me["user"]["display"], "Ada Lovelace");
    assert_eq!(me["user"]["email"], "ada@example.test");
    assert_eq!(me["user"]["role"], "viewer", "the default role");
    assert!(
        me["csrf"].as_str().is_some_and(|tok| !tok.is_empty()),
        "one CSRF rule for every identity mode: {me}"
    );

    let seen = fixture.auth.user("ada").await.unwrap().unwrap();
    assert!(
        seen.last_seen.is_some(),
        "arriving through the proxy is a sighting, exactly as arriving through \
         the trusted header is: an admin's user list must not show every \
         forward-auth account as never seen"
    );

    let links = fixture.auth.identity_links("ada").await.unwrap();
    assert_eq!(links.len(), 1, "one link: {links:?}");
    assert_eq!(links[0].issuer, "proxy");
    assert_eq!(links[0].subject, "ada");
    assert_eq!(links[0].linked_by, "jit");

    // The same person again, with the proxy sending a renamed display and a
    // new address: one account still, the address follows, and the display
    // name does not. `Remote-Name` named the account when it was created and
    // never after, so a name the person chose in their profile is not undone
    // by the next request.
    let again = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .header("Remote-Name", "Countess Lovelace")
        .header("Remote-Email", "ada@contoso.test")
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 200);
    let me: serde_json::Value = again.json().await.unwrap();
    assert_eq!(me["user"]["display"], "Ada Lovelace");
    assert_eq!(me["user"]["email"], "ada@contoso.test");
    assert_eq!(fixture.auth.list_users().await.unwrap().len(), 1);

    fixture
        .auth
        .set_display("ada", Some("Ada, Countess of Lovelace"))
        .await
        .unwrap();
    let after_rename = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .header("Remote-Name", "Ada Lovelace")
        .send()
        .await
        .unwrap();
    let me: serde_json::Value = after_rename.json().await.unwrap();
    assert_eq!(
        me["user"]["display"], "Ada, Countess of Lovelace",
        "the person's own name survives the proxy's"
    );
}

/// The forwarded user is a subject, not a claim on a local account of the same
/// name. An admin called `ada` who signs in with a password is a different
/// person from whoever the proxy calls `ada` until somebody links them, which
/// is the no-silent-linking rule applied to this mode.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forwarded_user_never_adopts_a_local_account_of_the_same_name() {
    let fixture = serve_with_auth(AuthOptions {
        proxy_headers: true,
        ..AuthOptions::default()
    })
    .await;
    fixture
        .auth
        .add_user("ada", "Ada the admin", None, Role::Admin, "pw")
        .await
        .unwrap();

    let probe = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .header("Remote-Name", "Ada from the proxy")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), 200);
    let me: serde_json::Value = probe.json().await.unwrap();
    assert_eq!(me["user"]["name"], "ada-2", "a uniquified name of its own");
    assert_eq!(me["user"]["role"], "viewer", "and never the admin's role");

    let admin = fixture.auth.user("ada").await.unwrap().unwrap();
    assert_eq!(
        admin.display, "Ada the admin",
        "the local account is intact"
    );
    assert_eq!(admin.role, Role::Admin);
    assert!(
        fixture.auth.identity_links("ada").await.unwrap().is_empty(),
        "and holds no identity it never asked for"
    );
}

/// With the mode on, a request that carries no `Remote-User` is resolved the
/// ordinary way: a session cookie still signs in, and a request with neither
/// is still nobody. Turning the mode on is not an anonymous escalation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_without_the_headers_falls_back_to_the_session_path() {
    let fixture = serve_with_ada(AuthOptions {
        proxy_headers: true,
        ..AuthOptions::default()
    })
    .await;

    let nobody = get(fixture.addr, "/api/v1/domains").await;
    assert_eq!(nobody.status(), 401, "no headers and no cookie is nobody");

    let (token, _csrf) = login(fixture.addr, "ada", "s3cret-s3cret").await;
    let signed_in = client()
        .get(format!("http://{}/api/v1/domains", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(signed_in.status(), 200, "the cookie path still works");

    // An empty header is not an identity either: it falls through to the same
    // session path rather than provisioning a nameless account.
    let blank = client()
        .get(format!("http://{}/api/v1/domains", fixture.addr))
        .header("Remote-User", "   ")
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(blank.status(), 200);
    assert_eq!(
        fixture.auth.list_users().await.unwrap().len(),
        1,
        "only ada, who was created by the fixture"
    );
}

/// A disabled account is refused whoever vouches for it, in the same words the
/// trusted-header and single sign-on paths use.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disabled_account_is_refused_in_proxy_header_mode() {
    let fixture = serve_with_auth(AuthOptions {
        proxy_headers: true,
        ..AuthOptions::default()
    })
    .await;
    let first = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200, "provisioned on first sight");
    fixture.auth.set_disabled("ada", true).await.unwrap();

    let refused = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(
        refused.headers()["content-type"],
        "application/problem+json"
    );
    let body: serde_json::Value = refused.json().await.unwrap();
    assert_eq!(body["detail"], "this account is disabled");
}

/// `auth.max_users` bounds this mode's provisioning too, and says so: the
/// caller cannot act on the refusal, the operator can.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_header_provisioning_is_capped() {
    let fixture = serve_with_auth(AuthOptions {
        proxy_headers: true,
        max_users: Some(1),
        ..AuthOptions::default()
    })
    .await;
    let first = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200, "the first account is under the cap");

    let refused = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "grace")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    let body: serde_json::Value = refused.json().await.unwrap();
    assert!(
        !body["detail"].as_str().unwrap().contains("auth.max_users"),
        "a person reads plain words, and the setting goes to the log: {body}"
    );

    let still = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .send()
        .await
        .unwrap();
    assert_eq!(still.status(), 200, "the existing account keeps resolving");
}

/// A presentation header the proxy stops sending says nothing about the person,
/// so it never clears what is stored - the same rule the single sign-on path
/// applies to an absent claim.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_absent_presentation_header_never_clears_what_is_stored() {
    let fixture = serve_with_auth(AuthOptions {
        proxy_headers: true,
        ..AuthOptions::default()
    })
    .await;
    let first = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .header("Remote-Name", "Ada Lovelace")
        .header("Remote-Email", "ada@example.test")
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);

    let bare = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .send()
        .await
        .unwrap();
    assert_eq!(bare.status(), 200);
    let me: serde_json::Value = bare.json().await.unwrap();
    assert_eq!(me["user"]["display"], "Ada Lovelace");
    assert_eq!(me["user"]["email"], "ada@example.test");
}

/// A header that arrived more than once is refused rather than resolved by
/// arrival order. This is the misconfiguration the trust boundary is most
/// likely to be half-satisfied on: a proxy that appends its own `Remote-User`
/// instead of replacing the client's copy would otherwise hand whoever won the
/// ordering a session, with nothing anywhere saying so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forward_auth_header_that_arrived_twice_is_refused() {
    let fixture = serve_with_auth(AuthOptions {
        proxy_headers: true,
        ..AuthOptions::default()
    })
    .await;

    let doubled = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .header("Remote-User", "mallory")
        .send()
        .await
        .unwrap();
    assert_eq!(doubled.status(), 403);
    assert_eq!(
        doubled.headers()["content-type"],
        "application/problem+json"
    );
    let body: serde_json::Value = doubled.json().await.unwrap();
    assert!(
        body["detail"].as_str().unwrap().contains("more than once"),
        "the refusal must name what the proxy has to fix: {body}"
    );
    assert!(
        fixture.auth.list_users().await.unwrap().is_empty(),
        "and neither name was provisioned"
    );

    // A presentation header is the same tell, even beside a single user header.
    let doubled_email = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .header("Remote-Email", "ada@example.test")
        .header("Remote-Email", "mallory@example.test")
        .send()
        .await
        .unwrap();
    assert_eq!(doubled_email.status(), 403);
    assert!(
        fixture.auth.list_users().await.unwrap().is_empty(),
        "a refused request provisions nothing"
    );

    // Remote-Groups is the exception, and it is not an exception to the rule:
    // a list header is legitimately one line per element, so a proxy that
    // spells the list that way is correct and is served.
    let listed = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada")
        .header("Remote-Groups", "eng")
        .header("Remote-Groups", "ops")
        .send()
        .await
        .unwrap();
    assert_eq!(
        listed.status(),
        200,
        "a repeated list header is how a list is spelled: {:?}",
        listed.text().await
    );
}

/// A forwarded value that cannot be a login name is refused `403` naming why,
/// rather than a `500` or an account nobody can address. The same answer the
/// trusted-header mode gives it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forwarded_user_that_cannot_be_a_login_name_is_refused() {
    let fixture = serve_with_auth(AuthOptions {
        proxy_headers: true,
        ..AuthOptions::default()
    })
    .await;
    let resp = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada lovelace")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        body["detail"].as_str().unwrap().contains("whitespace"),
        "the message must be actionable, not opaque: {body}"
    );
    assert!(fixture.auth.list_users().await.unwrap().is_empty());
}

/// The quartet is matched the way HTTP names are compared, so a proxy that
/// spells them `REMOTE-USER` is understood. The constants are lowercase and
/// the header map folds; this is what says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_forward_auth_headers_are_matched_whatever_their_case() {
    let fixture = serve_with_auth(AuthOptions {
        proxy_headers: true,
        ..AuthOptions::default()
    })
    .await;
    let resp = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("REMOTE-USER", "ada")
        .header("Remote-NAME", "Ada Lovelace")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let me: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(me["user"]["name"], "ada");
    assert_eq!(me["user"]["display"], "Ada Lovelace");
}

/// The login name a forwarded identity gets is derived the way a sign-on's is:
/// sanitized down to something addressable and cut to a bounded length, while
/// the identity link keeps the proxy's spelling, because that is the durable
/// key and only the account name has to be a name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forwarded_name_is_derived_and_bounded_like_a_sign_ons() {
    let fixture = serve_with_auth(AuthOptions {
        proxy_headers: true,
        ..AuthOptions::default()
    })
    .await;

    let pathlike = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", "ada/../bob")
        .send()
        .await
        .unwrap();
    assert_eq!(pathlike.status(), 200);
    let me: serde_json::Value = pathlike.json().await.unwrap();
    let name = me["user"]["name"].as_str().unwrap().to_string();
    assert!(
        !name.contains('/'),
        "an account name has to be addressable through /api/v1/users/{{name}}: {name}"
    );
    let links = fixture.auth.identity_links(&name).await.unwrap();
    assert_eq!(
        links[0].subject, "ada/../bob",
        "the link keeps the proxy's spelling: that is the key it will send again"
    );

    let long = "l".repeat(200);
    let oversized = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("Remote-User", long.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), 200);
    let me: serde_json::Value = oversized.json().await.unwrap();
    let name = me["user"]["name"].as_str().unwrap().to_string();
    assert!(
        name.chars().count() <= 60,
        "a header value is not a name budget: {name}"
    );
    let links = fixture.auth.identity_links(&name).await.unwrap();
    assert_eq!(
        links[0].subject, long,
        "and the key is still the whole value"
    );
}

/// Both header modes at once is a configuration nobody can mean, so the daemon
/// refuses to start on it rather than picking one silently.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_header_modes_together_refuse_to_serve() {
    let (tmp, engine) = build_engine_with(
        AuthOptions {
            trusted_header: Some("x-auth-user"),
            proxy_headers: true,
            ..AuthOptions::default()
        },
        &[],
    )
    .await;
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    let err = http_router(engine, Arc::new(AtomicUsize::new(0)), &[], auth, None)
        .expect_err("a router must not be built on a contradictory auth config");
    let text = format!("{err:#}");
    assert!(text.contains("pick one"), "{text}");
}

/// `auth.oauth` issues the credential `auth.mcp` checks, so serving OAuth
/// without the gate it feeds would mint tokens nothing ever verifies. The
/// combination is refused at startup, the same treatment the two header
/// modes together get above.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oauth_without_mcp_refuses_the_http_endpoint() {
    let (tmp, engine) = build_engine_with(
        AuthOptions {
            oauth: Some(true),
            ..AuthOptions::default()
        },
        &[],
    )
    .await;
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    let err = http_router(engine, Arc::new(AtomicUsize::new(0)), &[], auth, None)
        .expect_err("a router must not be built with auth.oauth on and auth.mcp off");
    let text = format!("{err:#}");
    assert!(text.contains("auth.mcp"), "{text}");
}

/// `auth.oauth`'s endpoints are REST routes under `/api/v1`; with the API
/// off there is nowhere for them to live, so the combination is refused at
/// startup before `RestState::new` (which never runs when `service.api` is
/// off) ever gets a chance to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oauth_without_api_refuses_the_http_endpoint() {
    let (tmp, engine) = build_engine_with(
        AuthOptions {
            oauth: Some(true),
            api: Some(false),
            ..AuthOptions::default()
        },
        &[],
    )
    .await;
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    let err = http_router(engine, Arc::new(AtomicUsize::new(0)), &[], auth, None)
        .expect_err("a router must not be built with auth.oauth on and service.api off");
    let text = format!("{err:#}");
    assert!(text.contains("service.api"), "{text}");
}

/// `authorize` answers a redirect to the Fluid consent page at `/authorize`;
/// with the embedded UI off, that address falls to the MCP transport instead
/// and no consent can ever be given. Refused at startup, distinctly from the
/// `service.api` case above: here the API is still on, only the UI is off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oauth_without_ui_refuses_the_http_endpoint() {
    let (tmp, engine) = build_engine_with(
        AuthOptions {
            oauth: Some(true),
            ui: Some(false),
            ..AuthOptions::default()
        },
        &[],
    )
    .await;
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    let err = http_router(engine, Arc::new(AtomicUsize::new(0)), &[], auth, None)
        .expect_err("a router must not be built with auth.oauth on and service.ui off");
    let text = format!("{err:#}");
    assert!(text.contains("service.ui"), "{text}");
}

/// **An upgrade must never fail an existing daemon's start.** `auth.oauth`
/// unset follows `auth.mcp` where the UI is served, and it is load-bearing
/// that the two guards above never trip on a value the config layer derived
/// itself: a shared instance that only ever set `auth.mcp` true - the whole
/// point of the derivation - has to keep starting on this build exactly as
/// it did before `auth.oauth` existed. `service.ui` here is left at its
/// default (on) on purpose, the other half of the condition the derivation
/// checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_derived_oauth_value_never_trips_the_daemon_guards() {
    let (tmp, engine) = build_engine_with(
        AuthOptions {
            mcp: Some(true),
            ..AuthOptions::default()
        },
        &[],
    )
    .await;
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    let _ = http_router(engine, Arc::new(AtomicUsize::new(0)), &[], auth, None)
        .expect("auth.mcp on with auth.oauth unset must derive rather than refuse to start");
}

/// Logout is a mutating request, so it carries the CSRF token the session was
/// issued with; without it the session survives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logout_requires_csrf() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let (token, csrf) = login(fixture.addr, "ada", "s3cret-s3cret").await;

    let refused = client()
        .post(format!("http://{}/api/v1/auth/logout", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(
        refused.headers()["content-type"],
        "application/problem+json"
    );

    let wrong = client()
        .post(format!("http://{}/api/v1/auth/logout", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .header("x-csrf-token", "not the token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 403);

    // The refusals left the session alone.
    let still: serde_json::Value = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still["user"]["name"], "ada");

    let ok = client()
        .post(format!("http://{}/api/v1/auth/logout", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .header("x-csrf-token", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    assert!(
        set_cookie(&ok).is_some_and(|c| c.contains("Max-Age=0") || c.contains("fluid_session=;")),
        "logout clears the cookie"
    );

    let me: serde_json::Value = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(me["user"].is_null(), "the session is gone: {me}");

    // The revoked cookie no longer opens a data route either.
    let resp = client()
        .get(format!("http://{}/api/v1/domains", fixture.addr))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

/// Login itself is exempt from the CSRF check (there is no session yet to take
/// a token from), which is the one hole the middleware must leave open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_needs_no_csrf_token() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let (_token, _csrf) = login(fixture.addr, "ada", "s3cret-s3cret").await;
}

/// Concurrent failed logins all get an answer: the semaphore that caps argon2
/// memory queues them rather than dropping or deadlocking any.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_failed_logins_all_answer() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let mut tasks = Vec::new();
    for i in 0..12 {
        let addr = fixture.addr;
        tasks.push(tokio::spawn(async move {
            client()
                .post(format!("http://{addr}/api/v1/auth/login"))
                .json(&serde_json::json!({"name": format!("ghost{i}"), "password": "nope"}))
                .send()
                .await
                .unwrap()
                .status()
        }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap(), 401);
    }
}

/// Behind a TLS-terminating proxy the cookie must be `Secure` even though the
/// `Host` says loopback: nginx's default `proxy_pass` rewrites `Host` to the
/// upstream's own address, so the forwarded protocol is the only signal left
/// that the browser is on the far side of TLS.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forwarded_https_login_gets_a_secure_cookie() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    for (header, value) in [
        ("x-forwarded-proto", "https"),
        ("forwarded", "for=192.0.2.1;proto=https"),
    ] {
        let resp = client()
            .post(format!("http://{}/api/v1/auth/login", fixture.addr))
            .header(header, value)
            .json(&serde_json::json!({"name": "ada", "password": "s3cret-s3cret"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let raw = set_cookie(&resp).expect("login sets the session cookie");
        assert!(
            raw.contains("Secure"),
            "{header} must force the Secure flag: {raw}"
        );
    }
}

/// Session fixation: a token the caller arrives holding is retired by a
/// successful login rather than left live beside the new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logging_in_retires_the_session_that_was_presented() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let (planted, _) = login(fixture.addr, "ada", "s3cret-s3cret").await;

    let resp = client()
        .post(format!("http://{}/api/v1/auth/login", fixture.addr))
        .header("cookie", format!("fluid_session={planted}"))
        .json(&serde_json::json!({"name": "ada", "password": "s3cret-s3cret"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let fresh = session_cookie(&resp).unwrap();
    assert_ne!(fresh, planted, "a login always mints a new token");

    let me: serde_json::Value = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("cookie", format!("fluid_session={planted}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(me["user"].is_null(), "the presented session is dead: {me}");

    let still: serde_json::Value = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("cookie", format!("fluid_session={fresh}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still["user"]["name"], "ada");
}

/// The domain listing is the engine's own value, verbatim: every registered
/// domain with its counts, plus the routing block a client needs to know what
/// each domain is for. `include_routing` is always on, so `behavior` and
/// `when_to_use` are part of the contract rather than an option a caller has to
/// ask for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domains_lists_every_domain_with_its_routing_bullets() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains").await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        body["behavior"].as_array().is_some_and(|b| !b.is_empty()),
        "the listing carries the behavior rules: {body}"
    );
    let domains = body["domains"].as_array().unwrap();
    assert_eq!(
        domains.len(),
        2,
        "the seeded domain and the empty one: {body}"
    );
    assert_eq!(domains[0]["name"], "eng");
    assert_eq!(domains[0]["kind"], "file");
    assert_eq!(
        domains[0]["engrams"], 4,
        "the MANIFEST and the three seeded engrams: {body}"
    );
    assert_eq!(domains[0]["has_manifest"], true, "{body}");
    assert_eq!(domains[1]["name"], "void");
    assert!(
        domains[1].get("has_manifest").is_none(),
        "the index holds nothing of it yet, so nothing is said: {body}"
    );
    assert!(
        domains[0]["when_to_use"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b.as_str().unwrap().contains("Route here for eng")),
        "the routing bullets come from the MANIFEST: {body}"
    );
    // Every domain carries its canonical name, its aliases, how it got its
    // name, whether that name is shadowed and whether a rename has it paused
    // right now: neither seeded domain declares a `domain_name` of its own or
    // clashes with the other, so both resolve to their local name, carry no
    // aliases, are not shadowed and are not being renamed.
    for row in domains {
        assert_eq!(row["canonical_name"], row["name"], "{row}");
        assert_eq!(row["aliases"], serde_json::json!([]), "{row}");
        assert_eq!(row["name_origin"], serde_json::Value::Null, "{row}");
        assert_eq!(row["shadowed"], false, "{row}");
        assert_eq!(row["renaming"], false, "{row}");
    }
}

/// The tree endpoint is `browse_domain` behind a query string: the defaults
/// list the root one level deep, `path` descends, `depth` widens and `glob`
/// filters.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domain_tree_walks_folders_and_filters_by_glob() {
    let fixture = serve_anonymous().await;

    let root: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/tree")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(root["domain"], "eng");
    assert_eq!(root["path"], "/");
    assert_eq!(root["folders"].as_array().unwrap(), &["notes"]);
    // Each folder counts its engrams at any depth, the number the listing
    // scoped to it totals; the root's MANIFEST is in no folder.
    let listed: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams?path=notes")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        root["folder_counts"],
        serde_json::json!({ "notes": listed["total"] }),
        "{root} {listed}"
    );
    assert!(listed["total"].as_u64().unwrap() >= 2, "{listed}");
    // A listing hit says when its engram was recorded.
    assert_eq!(listed["hits"][0]["recorded_at"], "2026-01-01", "{listed}");
    // A row says what state its engram is in, not only where it lives: a tree
    // is what a navigation sidebar is drawn from, and fading a retired engram
    // there would otherwise cost a second request per folder.
    let alpha = root["engrams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"] == "alpha.md")
        .unwrap_or_else(|| panic!("the root holds alpha: {root}"));
    assert_eq!(alpha["status"], "current", "{alpha}");
    assert_eq!(alpha["type"], "engram", "{alpha}");
    let paths = engram_paths(&root);
    assert!(paths.contains(&"alpha.md".to_string()), "{paths:?}");
    assert!(paths.contains(&"MANIFEST.md".to_string()), "{paths:?}");
    assert!(
        !paths.contains(&"notes/beta.md".to_string()),
        "one level deep by default: {paths:?}"
    );

    let notes: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/tree?path=notes&depth=2")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(notes["path"], "notes");
    assert_eq!(notes["folders"].as_array().unwrap(), &["deep"]);
    let paths = engram_paths(&notes);
    assert!(paths.contains(&"notes/beta.md".to_string()), "{paths:?}");
    assert!(
        paths.contains(&"notes/deep/gamma.md".to_string()),
        "depth 2 reaches the nested folder: {paths:?}"
    );

    let globbed: serde_json::Value = get(
        fixture.addr,
        "/api/v1/domains/eng/tree?depth=3&glob=notes/**",
    )
    .await
    .json()
    .await
    .unwrap();
    let paths = engram_paths(&globbed);
    assert_eq!(
        paths,
        vec![
            "notes/beta.md".to_string(),
            "notes/deep/gamma.md".to_string()
        ],
        "the glob filters the whole walk"
    );
}

/// The manifest endpoint hands back the domain's MANIFEST markdown as written,
/// so a client can render or edit the source rather than a reduction of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domain_manifest_returns_the_markdown_source() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/manifest").await;
    assert_eq!(resp.status(), 200);
    assert_eq!(
        header(&resp, "cache-control"),
        "no-cache",
        "the ETag is this response's whole freshness story, so a cache has to \
         come back and ask rather than guess a lifetime for it"
    );
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["domain"], "eng");
    assert_eq!(
        body["missing"], false,
        "a MANIFEST that is there is not missing"
    );
    let markdown = body["markdown"].as_str().expect("markdown is a string");
    assert!(
        markdown.starts_with("---\n"),
        "the frontmatter is part of the source: {markdown}"
    );
    assert!(markdown.contains("## When to Use"), "{markdown}");
    assert!(
        markdown.contains("Route here for eng questions"),
        "{markdown}"
    );
}

/// A client that already holds the manifest's checksum is answered 304 with no
/// body, and a stale token still serves the full markdown. Both statuses carry
/// `Cache-Control: no-cache`, the same pairing the attachment reads ship.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domain_manifest_honours_if_none_match() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/manifest").await;
    let etag = header(&resp, "etag");

    let resp = get_if_none_match(fixture.addr, "/api/v1/domains/eng/manifest", &etag).await;
    assert_eq!(resp.status(), 304);
    assert_eq!(header(&resp, "etag"), etag, "a 304 still names the version");
    assert_eq!(
        header(&resp, "cache-control"),
        "no-cache",
        "and it repeats the directive, so the stored response keeps having to \
         revalidate rather than becoming heuristically fresh on this answer"
    );
    assert!(
        resp.bytes().await.unwrap().is_empty(),
        "a 304 carries no body"
    );

    // A stale token is not a match, so the manifest comes back in full.
    let resp = get_if_none_match(
        fixture.addr,
        "/api/v1/domains/eng/manifest",
        "\"0000000000\"",
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(header(&resp, "cache-control"), "no-cache");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["domain"], "eng");
}

/// The incident this pins: a browser that cached the manifest reply from an
/// older daemon must never be told 304 for it. The `ETag` carries this
/// binary's own version beside the checksum, so a tag from another version -
/// or the bare checksum an old client remembers - is not a match even when
/// the content is unchanged, and only the CURRENT tag short-circuits the read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domain_manifest_if_none_match_is_scoped_to_this_versions_shape() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/manifest").await;
    let etag = header(&resp, "etag");
    let checksum = etag.trim_matches('"').rsplit_once('-').unwrap().0;

    // The current tag still short-circuits the read.
    let current = get_if_none_match(fixture.addr, "/api/v1/domains/eng/manifest", &etag).await;
    assert_eq!(current.status(), 304);

    // The same checksum under an older version's tag is not a match: the
    // shape this binary answers with may have moved since that version wrote
    // it, so the full body comes back rather than a 304 for a shape the
    // client may never have seen.
    let older = get_if_none_match(
        fixture.addr,
        "/api/v1/domains/eng/manifest",
        &format!("\"{checksum}-0.18.1\""),
    )
    .await;
    assert_eq!(older.status(), 200, "an older version's tag is not today's");
    let body: serde_json::Value = older.json().await.unwrap();
    assert_eq!(body["domain"], "eng");

    // The bare checksum - what a pre-versioning client cached - is not a
    // match either, for the same reason: this is the incident itself.
    let bare = get_if_none_match(
        fixture.addr,
        "/api/v1/domains/eng/manifest",
        &format!("\"{checksum}\""),
    )
    .await;
    assert_eq!(
        bare.status(),
        200,
        "a bare checksum is not the versioned tag"
    );
}

/// Overwrite the fixture domain's MANIFEST on disk. The manifest route reads
/// the file at request time, so no sync stands between the write and the
/// next GET.
/// The startable sections as the response carries them, built from the core
/// registry rather than retyped: the wording of a stanza is pinned by the
/// core guard test that parses each one back, and repeating it here would be
/// a second copy to keep in step for no extra proof.
fn starters_json() -> serde_json::Value {
    serde_json::Value::Array(
        crystalline_core::manifest::starter_stanzas()
            .iter()
            .map(|stanza| {
                serde_json::json!({
                    "section": stanza.section,
                    "meaning": stanza.meaning,
                    "example": stanza.example,
                })
            })
            .collect(),
    )
}

/// The sections with the starter document lifted out, after checking it is
/// the scaffold it claims to be.
///
/// Lifted rather than compared in place because it carries today's date: an
/// exact literal here would go red overnight, and what matters about it is
/// that it is a whole saveable MANIFEST for this domain.
fn sections_without_the_scaffold(body: &serde_json::Value) -> serde_json::Value {
    let mut sections = body["sections"].clone();
    let document = sections["starter_document"]
        .as_str()
        .expect("the scaffold travels with the sections")
        .to_string();
    assert!(
        document.starts_with("---\ntype: manifest\ntitle: eng\n"),
        "{document}"
    );
    assert!(document.contains("## When to Use"), "{document}");
    assert!(document.contains("## Scope"), "{document}");
    sections
        .as_object_mut()
        .expect("the sections are an object")
        .remove("starter_document");
    sections
}

fn write_manifest(fixture: &Fixture, markdown: &str) {
    std::fs::write(fixture._tmp.path().join("eng/MANIFEST.md"), markdown).unwrap();
}

/// The manifest response carries the features the core crate reads out of
/// the source: routing bullets and which of them an agent reads, the
/// provisioning and tag alias declarations, and the one frontmatter switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domain_manifest_carries_every_section_it_declares() {
    let fixture = serve_anonymous().await;
    write_manifest(
        &fixture,
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\ngenerated_indexes: shared\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n\n## Provisioning\n\n- skills: skills\n- agents: ../agents\n\n## Tag Aliases\n\n- Multi_Word -> multi-word\n- old-tag -> new-tag\n",
    );

    let body: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/manifest")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["domain"], "eng");
    assert!(
        body["markdown"]
            .as_str()
            .unwrap()
            .contains("## Tag Aliases")
    );
    assert!(body["checksum"].is_string());
    assert_eq!(
        sections_without_the_scaffold(&body),
        serde_json::json!({
            "scope": ["Everything about eng"],
            "when_to_use": ["Route here for eng questions"],
            "routing": "when_to_use",
            "missing": [],
            "provisioning": {
                "decls": [
                    { "kind": "skills", "path": "skills" },
                    { "kind": "agents", "path": "../agents" }
                ],
                "problems": [],
                "artifacts": []
            },
            "tag_aliases": {
                "decls": [
                    { "alias": "Multi_Word", "canonical": "multi-word" },
                    { "alias": "old-tag", "canonical": "new-tag" }
                ],
                "problems": []
            },
            "policies": [
                { "key": "generated_indexes", "kind": "choice", "declared": "shared", "effective": "shared", "values": ["local", "shared"], "default": "local", "meaning": "Whether the generated folder listings travel with a share.", "changed_by": "manager" },
                { "key": "sharing", "kind": "choice", "declared": null, "effective": "proposal", "values": ["proposal", "direct"], "default": "proposal", "meaning": "Whether a share opens a proposal for review or commits straight to the branch.", "changed_by": "manager" },
                { "key": "domain_name", "kind": "text", "declared": null, "effective": "eng", "values": [], "default": "", "meaning": "The name this domain is known by everywhere; links from other domains use it.", "changed_by": "manager" },
                { "key": "read_only", "kind": "choice", "declared": null, "effective": "off", "values": ["off", "on"], "default": "off", "meaning": "Whether every change to this domain through Crystalline is refused; pulls from the team still apply.", "changed_by": "manager" },
                { "key": "reflection", "kind": "choice", "declared": null, "effective": "off", "values": ["off", "on"], "default": "off", "meaning": "Whether this domain keeps a Reflection: documents for people under reflections/.", "changed_by": "manager" },
                { "key": "reflection_home", "kind": "text", "declared": null, "effective": "", "values": [], "default": "", "meaning": "The address of the one server this domain's Reflection lives on; filled in when Reflection is switched on.", "changed_by": "manager" },
                { "key": "reflect_trigger", "kind": "choice", "declared": null, "effective": "off", "values": ["off", "webhook"], "default": "off", "meaning": "Send a signed webhook when reflect work is waiting.", "changed_by": "manager" },
                { "key": "evolve_trigger", "kind": "choice", "declared": null, "effective": "off", "values": ["off", "webhook"], "default": "off", "meaning": "Send a signed webhook when maintenance findings pile up.", "changed_by": "manager" },
                { "key": "team", "kind": "text", "declared": null, "effective": "", "values": [], "default": "", "meaning": "Marks a team domain shared through GitHub; its Reflection is switched on only at the team server.", "changed_by": "manager" },
                { "key": "evolve_home", "kind": "text", "declared": null, "effective": "", "values": [], "default": "", "meaning": "The address of the one server whose scheduled evolve runs work this team domain; filled in by its first scheduled evolve run.", "changed_by": "manager" },
                { "key": "provisioning", "kind": "choice", "declared": null, "effective": "ask", "values": ["ask", "allow"], "default": "ask", "meaning": "Whether people who made no decision get what this domain ships (skills, commands, agents and MCP servers) without being asked.", "changed_by": "manager" }
            ],
            "starters": starters_json()
        }),
        "{body}"
    );
}

/// The provisioning section lists what the declared folders ship on the
/// server's disk, one row per artifact with its optional mark, and nothing
/// about on or off: that is each machine's own decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_manifest_answer_lists_the_provisioned_artifacts_with_their_marks() {
    let fixture = serve_anonymous().await;
    write_manifest(
        &fixture,
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n\n## Provisioning\n\n- skills: skills\n- commands: cmds\n",
    );
    let root = fixture._tmp.path().join("eng");
    for (name, body) in [
        (
            "storm-warnings",
            "---\nname: storm-warnings\ndescription: Warn.\nmetadata:\n  provision: optional\n---\n\nBody.\n",
        ),
        (
            "lighthouse",
            "---\nname: lighthouse\ndescription: Shine.\n---\n\nBody.\n",
        ),
    ] {
        let dir = root.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
    }
    std::fs::create_dir_all(root.join("cmds")).unwrap();
    std::fs::write(root.join("cmds/deploy.md"), "Deploy it.\n").unwrap();

    let body: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/manifest")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        body["sections"]["provisioning"]["artifacts"],
        serde_json::json!([
            { "key": "skills/lighthouse", "kind": "skills", "name": "lighthouse", "optional": false },
            { "key": "skills/storm-warnings", "kind": "skills", "name": "storm-warnings", "optional": true },
            { "key": "commands/deploy", "kind": "commands", "name": "deploy", "optional": false }
        ]),
        "{body}"
    );
}

/// The artifact listing is read from the source folders, not from the
/// MANIFEST, so the read's validator covers it too: a new artifact or a
/// changed optional mark answers a conditional read with the full body, not a
/// 304 that would leave the Provisioning card showing the old list. The
/// `checksum` in the body stays the MANIFEST's own, the token a save compares.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_manifest_validator_follows_the_artifact_listing() {
    let fixture = serve_anonymous().await;
    let manifest = "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n\n## Provisioning\n\n- skills: skills\n";
    write_manifest(&fixture, manifest);
    let skills = fixture._tmp.path().join("eng/skills");
    let write_skill = |name: &str, optional: bool| {
        let dir = skills.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mark = if optional {
            "metadata:\n  provision: optional\n"
        } else {
            ""
        };
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: A skill.\n{mark}---\n\nBody.\n"),
        )
        .unwrap();
    };
    write_skill("lighthouse", false);
    let path = "/api/v1/domains/eng/manifest";

    let first = get(fixture.addr, path).await;
    let first_tag = header(&first, "etag");
    let first_body: serde_json::Value = first.json().await.unwrap();
    assert_eq!(
        get_if_none_match(fixture.addr, path, &first_tag)
            .await
            .status(),
        304,
        "nothing moved"
    );

    // A new skill on disk, the MANIFEST unchanged.
    write_skill("storm-warnings", false);
    let resp = get_if_none_match(fixture.addr, path, &first_tag).await;
    assert_eq!(resp.status(), 200, "a new artifact is not a 304");
    let second_tag = header(&resp, "etag");
    assert_ne!(second_tag, first_tag);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["sections"]["provisioning"]["artifacts"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{body}"
    );
    assert_eq!(
        body["checksum"], first_body["checksum"],
        "the save checksum is the MANIFEST's alone"
    );
    assert_eq!(
        get_if_none_match(fixture.addr, path, &second_tag)
            .await
            .status(),
        304
    );

    // The same skills, one now marked optional.
    write_skill("storm-warnings", true);
    let resp = get_if_none_match(fixture.addr, path, &second_tag).await;
    assert_eq!(resp.status(), 200, "a changed mark is not a 304");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["sections"]["provisioning"]["artifacts"][1]["optional"], true,
        "{body}"
    );
}

/// A MANIFEST with only the required sections answers `null` for the two
/// optional ones and the local default for the switch; one missing a
/// required section names it, and routing falls back to Scope, then to
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domain_manifest_names_what_it_lacks() {
    let fixture = serve_anonymous().await;

    // The fixture's own MANIFEST: Scope and When to Use, nothing else.
    let body: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/manifest")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        sections_without_the_scaffold(&body),
        serde_json::json!({
            "scope": ["Everything about eng"],
            "when_to_use": ["Route here for eng questions"],
            "routing": "when_to_use",
            "missing": [],
            "provisioning": null,
            "tag_aliases": null,
            "policies": [
                { "key": "generated_indexes", "kind": "choice", "declared": null, "effective": "local", "values": ["local", "shared"], "default": "local", "meaning": "Whether the generated folder listings travel with a share.", "changed_by": "manager" },
                { "key": "sharing", "kind": "choice", "declared": null, "effective": "proposal", "values": ["proposal", "direct"], "default": "proposal", "meaning": "Whether a share opens a proposal for review or commits straight to the branch.", "changed_by": "manager" },
                { "key": "domain_name", "kind": "text", "declared": null, "effective": "eng", "values": [], "default": "", "meaning": "The name this domain is known by everywhere; links from other domains use it.", "changed_by": "manager" },
                { "key": "read_only", "kind": "choice", "declared": null, "effective": "off", "values": ["off", "on"], "default": "off", "meaning": "Whether every change to this domain through Crystalline is refused; pulls from the team still apply.", "changed_by": "manager" },
                { "key": "reflection", "kind": "choice", "declared": null, "effective": "off", "values": ["off", "on"], "default": "off", "meaning": "Whether this domain keeps a Reflection: documents for people under reflections/.", "changed_by": "manager" },
                { "key": "reflection_home", "kind": "text", "declared": null, "effective": "", "values": [], "default": "", "meaning": "The address of the one server this domain's Reflection lives on; filled in when Reflection is switched on.", "changed_by": "manager" },
                { "key": "reflect_trigger", "kind": "choice", "declared": null, "effective": "off", "values": ["off", "webhook"], "default": "off", "meaning": "Send a signed webhook when reflect work is waiting.", "changed_by": "manager" },
                { "key": "evolve_trigger", "kind": "choice", "declared": null, "effective": "off", "values": ["off", "webhook"], "default": "off", "meaning": "Send a signed webhook when maintenance findings pile up.", "changed_by": "manager" },
                { "key": "team", "kind": "text", "declared": null, "effective": "", "values": [], "default": "", "meaning": "Marks a team domain shared through GitHub; its Reflection is switched on only at the team server.", "changed_by": "manager" },
                { "key": "evolve_home", "kind": "text", "declared": null, "effective": "", "values": [], "default": "", "meaning": "The address of the one server whose scheduled evolve runs work this team domain; filled in by its first scheduled evolve run.", "changed_by": "manager" },
                { "key": "provisioning", "kind": "choice", "declared": null, "effective": "ask", "values": ["ask", "allow"], "default": "ask", "meaning": "Whether people who made no decision get what this domain ships (skills, commands, agents and MCP servers) without being asked.", "changed_by": "manager" }
            ],
            "starters": starters_json()
        }),
        "{body}"
    );

    write_manifest(
        &fixture,
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n",
    );
    let body: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/manifest")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["sections"]["routing"], "scope", "{body}");
    assert_eq!(body["sections"]["when_to_use"], serde_json::json!([]));
    assert_eq!(
        body["sections"]["missing"],
        serde_json::json!(["When to Use"])
    );

    write_manifest(
        &fixture,
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\nNothing routes here yet.\n",
    );
    let body: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/manifest")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["sections"]["routing"], "none", "{body}");
    assert_eq!(
        body["sections"]["missing"],
        serde_json::json!(["Scope", "When to Use"])
    );
}

/// A MANIFEST the format layer will not parse has no policies to report, and
/// says so with an empty array rather than with the registry's defaults: a
/// document nobody can read declares nothing, and a card that drew the
/// defaults from it would be telling a reader what holds when nothing does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unparseable_manifest_declares_no_policies() {
    let fixture = serve_anonymous().await;
    // A frontmatter block the YAML layer refuses: the quote is never closed.
    write_manifest(
        &fixture,
        "---\ntitle: \"eng\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n",
    );

    let body: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/manifest")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        body["sections"]["policies"],
        serde_json::json!([]),
        "{body}"
    );
    assert_eq!(
        body["sections"]["missing"],
        serde_json::json!(["Scope", "When to Use"]),
        "{body}"
    );
    // The startable sections come from the registry, not from the document,
    // so they are there for the MANIFEST that most needs them: a reader
    // looking at a broken file still learns what the file can say.
    assert_eq!(body["sections"]["starters"], starters_json(), "{body}");
    // And so does the whole-document scaffold: a MANIFEST nobody can read is
    // exactly the one somebody may want to start again from a clean one.
    assert!(
        body["sections"]["starter_document"]
            .as_str()
            .expect("the scaffold travels with the sections")
            .starts_with("---\n"),
        "{body}"
    );
    assert!(
        body["sections"]["starters"]
            .as_array()
            .expect("starters travel with the sections")
            .iter()
            .any(|stanza| stanza["section"] == "Tag Aliases"),
        "every startable section is offered, declared or not: {body}"
    );
}

/// Every problem bullet the core crate flags rides along with its kind and
/// its reason, in the order the crate reports them: the parse is the crate's
/// and this surface adds nothing to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domain_manifest_lists_its_problem_bullets() {
    let fixture = serve_anonymous().await;
    write_manifest(
        &fixture,
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n\n## Provisioning\n\n- skills: skills\n- widgets: w\n- skills: other\n- nonsense\n\n## Tag Aliases\n\n- a -> a\n- x -> Not_Canonical\n- broken\n- foo -> bar\n- bar -> baz\n",
    );

    let body: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/manifest")
        .await
        .json()
        .await
        .unwrap();
    let provisioning = &body["sections"]["provisioning"];
    assert_eq!(
        provisioning["decls"],
        serde_json::json!([{ "kind": "skills", "path": "skills" }]),
        "{body}"
    );
    assert_eq!(
        provisioning["problems"],
        serde_json::json!([
            {
                "kind": "unknown_type",
                "bullet": "widgets: w",
                "reason": "unknown provisioning type `widgets`, expected one of skills, commands, agents or mcps"
            },
            {
                "kind": "duplicate_type",
                "bullet": "skills: other",
                "reason": "duplicate `skills` declaration, the first one wins"
            },
            {
                "kind": "malformed",
                "bullet": "nonsense",
                "reason": "expected a `type: path` shape, no colon found in `nonsense`"
            }
        ]),
        "{body}"
    );
    let aliases = &body["sections"]["tag_aliases"];
    assert_eq!(
        aliases["decls"],
        serde_json::json!([
            { "alias": "x", "canonical": "Not_Canonical" },
            { "alias": "foo", "canonical": "bar" },
            { "alias": "bar", "canonical": "baz" }
        ]),
        "a non-canonical target and a chained alias are kept as decls: {body}"
    );
    assert_eq!(
        aliases["problems"],
        serde_json::json!([
            {
                "kind": "self_alias",
                "bullet": "a -> a",
                "reason": "`a` is aliased to itself, nothing to merge"
            },
            {
                "kind": "non_canonical_target",
                "bullet": "x -> Not_Canonical",
                "reason": "canonical `Not_Canonical` is not a lowercase-with-hyphens tag"
            },
            {
                "kind": "malformed",
                "bullet": "broken",
                "reason": "expected an `old -> canonical` shape, no `->` arrow found in `broken`"
            },
            {
                "kind": "chained_alias",
                "bullet": "foo -> bar",
                "reason": "canonical `bar` is itself an alias, resolution stays a single hop"
            }
        ]),
        "{body}"
    );
}

/// The listing is `search_engrams` with no query behind a query string: the
/// filters select, and the page envelope the engine already writes comes
/// through unchanged so a client can page without a second shape to learn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engram_list_filters_and_carries_the_page_envelope() {
    let fixture = serve_anonymous().await;

    let all: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        all["total"], 4,
        "the MANIFEST and the three seeded engrams: {all}"
    );
    assert_eq!(all["page"], 1, "the envelope names the page: {all}");
    assert_eq!(all["limit"], 10, "and the page size: {all}");
    assert_eq!(all["count"], 4, "and what this page holds: {all}");

    // A comma-separated tag list is split, and every tag has to match: `eng` is
    // on all three, `nested` on two, so the intersection is the nested pair.
    let tagged: serde_json::Value =
        get(fixture.addr, "/api/v1/domains/eng/engrams?tags=eng,nested")
            .await
            .json()
            .await
            .unwrap();
    assert_eq!(tagged["total"], 2, "only the tagged pair: {tagged}");
    assert_eq!(
        hit_permalinks(&tagged),
        vec!["notes/beta".to_string(), "notes/deep/gamma".to_string()],
        "{tagged}"
    );

    let typed: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams?type=guide")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(hit_permalinks(&typed), vec!["notes/beta".to_string()]);

    let statused: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams?status=draft")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(statused["total"], 0, "nothing is a draft here: {statused}");

    // Paging: two pages of two over the same filtered set, disjoint and
    // covering it.
    let first: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams?limit=2&page=1")
        .await
        .json()
        .await
        .unwrap();
    let second: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams?limit=2&page=2")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(second["page"], 2);
    assert_eq!(second["limit"], 2);
    assert_eq!(second["total"], 4, "the total spans the pages: {second}");
    let mut paged = hit_permalinks(&first);
    paged.extend(hit_permalinks(&second));
    assert_eq!(paged.len(), 4, "two pages of two: {first} {second}");
    let mut unique = paged.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 4, "the pages do not overlap: {paged:?}");

    // The page size is the server's to bound. This listing is a filter-only
    // search, whose SQL carries whole engram bodies through a sorter that the
    // database bounds by exactly this number, so a client-chosen `limit` is a
    // client-chosen amount of memory. An enormous one is clamped and the
    // envelope reports the clamp, the same contract the inbound route states.
    let huge: serde_json::Value = get(
        fixture.addr,
        "/api/v1/domains/eng/engrams?limit=18446744073709551615",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(
        huge["limit"], 100,
        "an enormous page size is clamped to the ceiling and reported as clamped: {huge}"
    );
    assert_eq!(huge["total"], 4, "and the total is still the truth: {huge}");
}

/// The listing takes a folder, and a folder is a folder rather than a string:
/// `path=notes` lists everything under `notes/` and never the sibling
/// `notes-misc/`, whose name merely starts the same way.
///
/// This is what a center pane pages a big folder from: the folder narrows the
/// same filter-only search the rest of the query string narrows, so `total`
/// stays exact under it and paging works unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engram_list_scopes_to_a_folder() {
    let fixture = serve_anonymous_with(&[
        "notes-misc/zeta.md".to_string(),
        "notes/deep/delta.md".to_string(),
    ])
    .await;

    let under_notes: serde_json::Value =
        get(fixture.addr, "/api/v1/domains/eng/engrams?path=notes")
            .await
            .json()
            .await
            .unwrap();
    assert_eq!(
        hit_permalinks(&under_notes),
        vec![
            "notes/beta".to_string(),
            "notes/deep/delta".to_string(),
            "notes/deep/gamma".to_string()
        ],
        "the folder and its descendants, and not notes-misc: {under_notes}"
    );
    assert_eq!(
        under_notes["total"], 3,
        "the total counts the folder exactly: {under_notes}"
    );

    // The sibling is reachable under its own name, which is the other half of
    // the segment-safety contract.
    let misc: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams?path=notes-misc")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(hit_permalinks(&misc), vec!["notes-misc/zeta".to_string()]);

    // A nested folder, with or without the slashes a client may send.
    for path in ["notes/deep", "/notes/deep/", "notes%2Fdeep"] {
        let deep: serde_json::Value = get(
            fixture.addr,
            &format!("/api/v1/domains/eng/engrams?path={path}"),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(deep["total"], 2, "path={path}: {deep}");
    }

    // An absent or empty folder is the whole domain, which is what every
    // client that never sends the parameter keeps getting.
    let all: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(all["total"], 6, "the MANIFEST and five engrams: {all}");
    let empty: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams?path=")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(empty["total"], 6, "an empty folder is no folder: {empty}");

    // It narrows the other filters rather than replacing them.
    let typed: serde_json::Value = get(
        fixture.addr,
        "/api/v1/domains/eng/engrams?path=notes&type=guide",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(hit_permalinks(&typed), vec!["notes/beta".to_string()]);

    // And it pages: the total is the folder's, not the domain's.
    let page: serde_json::Value = get(
        fixture.addr,
        "/api/v1/domains/eng/engrams?path=notes&limit=2&page=2",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(page["total"], 3, "{page}");
    assert_eq!(page["count"], 1, "the last page of three: {page}");
}

/// The listing's order is the client's to name: `sort` is `recorded` (the
/// default) or `path`, `dir` is `asc` or `desc`, and a value outside those
/// is a 400 naming the parameter. Every fixture engram was recorded on one
/// day, so the recorded order falls through to its tie-break, the path in
/// byte order, where `MANIFEST.md` sorts before `alpha.md` because a capital
/// is the smaller byte; the reversed name order proves the pair reaches the
/// store, and the engine test beside `engine_writes.rs` proves the dates do.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engram_list_takes_sort_and_dir() {
    let fixture = serve_anonymous().await;
    let by_path = vec![
        "manifest".to_string(),
        "alpha".to_string(),
        "notes/beta".to_string(),
        "notes/deep/gamma".to_string(),
    ];

    for query in [
        "",
        "?sort=recorded",
        "?sort=recorded&dir=desc",
        "?sort=recorded&dir=asc",
        "?sort=path",
        "?sort=path&dir=asc",
    ] {
        let page: serde_json::Value =
            get(fixture.addr, &format!("/api/v1/domains/eng/engrams{query}"))
                .await
                .json()
                .await
                .unwrap();
        assert_eq!(hit_permalinks(&page), by_path, "query `{query}`: {page}");
    }

    let reversed: serde_json::Value = get(
        fixture.addr,
        "/api/v1/domains/eng/engrams?sort=path&dir=desc",
    )
    .await
    .json()
    .await
    .unwrap();
    let mut expected = by_path.clone();
    expected.reverse();
    assert_eq!(hit_permalinks(&reversed), expected, "Z to A: {reversed}");

    // The order decides which rows land on a page, so paging is exact under it.
    let page: serde_json::Value = get(
        fixture.addr,
        "/api/v1/domains/eng/engrams?sort=path&dir=desc&limit=3&page=2",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(
        hit_permalinks(&page),
        vec!["manifest".to_string()],
        "{page}"
    );
    assert_eq!(page["total"], 4, "{page}");

    let bad_sort = get(fixture.addr, "/api/v1/domains/eng/engrams?sort=sideways").await;
    assert_eq!(bad_sort.status(), 400);
    let problem: serde_json::Value = bad_sort.json().await.unwrap();
    assert_eq!(
        problem["detail"], "`sort` must be `recorded` or `path`, not `sideways`",
        "{problem}"
    );

    let bad_dir = get(fixture.addr, "/api/v1/domains/eng/engrams?dir=up").await;
    assert_eq!(bad_dir.status(), 400);
    let problem: serde_json::Value = bad_dir.json().await.unwrap();
    assert_eq!(
        problem["detail"], "`dir` must be `asc` or `desc`, not `up`",
        "{problem}"
    );
}

/// The tree is a navigation aid, not the listing, so a level it cannot show
/// whole is cut at `TREE_LEVEL_CAP` and says so.
///
/// The two additive fields carry that: `total` is what the level really holds
/// and `truncated` says the rows were cut. What is never cut is `folders` - a
/// reader whose level was truncated must still be able to descend into every
/// folder under it, so the folder list is derived from the paths themselves
/// rather than from the rows that survived the cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn domain_tree_caps_a_level_and_keeps_its_folders() {
    let cap = crystalline_service::engine::TREE_LEVEL_CAP;
    let mut extra: Vec<String> = (0..cap + 1).map(|i| format!("big/e{i:05}.md")).collect();
    extra.push("big/inner/deep.md".to_string());
    let fixture = serve_anonymous_with(&extra).await;

    let big: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/tree?path=big")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        big["engrams"].as_array().unwrap().len(),
        cap,
        "the level is cut at the cap"
    );
    assert_eq!(big["truncated"], true, "and says so: {}", big["truncated"]);
    assert_eq!(
        big["total"],
        cap + 1,
        "the count is the level's own, so a client knows what it is not seeing"
    );
    assert_eq!(
        big["folders"].as_array().unwrap(),
        &["inner"],
        "a truncated level still names every folder under it"
    );

    // A depth nobody could mean is clamped rather than turned into a pattern
    // proportional to it: the level answers, cut and honest about it.
    let absurd: serde_json::Value = get(
        fixture.addr,
        "/api/v1/domains/eng/tree?path=big&depth=100000",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(absurd["truncated"], true, "{}", absurd["total"]);
    assert_eq!(
        absurd["total"],
        cap + 2,
        "everything under big, the nested one included"
    );

    // A level that fits is not truncated, and carries the same two fields: a
    // client reads one shape, never two.
    let root: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/tree")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(root["truncated"], false, "{root}");
    assert_eq!(
        root["total"], 2,
        "the MANIFEST and the one root engram: {root}"
    );
    assert_eq!(
        root["folders"].as_array().unwrap(),
        &["big", "notes"],
        "{root}"
    );
}

/// The two states a client must be able to tell apart, which is why the
/// listing resolves the domain in its path rather than passing it to the
/// search filter and reporting whatever comes back: a domain nobody
/// registered is missing, and a registered domain that holds nothing is
/// empty. A filter that selects nothing is the empty case too - the path
/// segment names a resource, the query only narrows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_domain_lists_empty_and_an_unknown_one_is_a_404() {
    let fixture = serve_anonymous().await;

    let empty = get(fixture.addr, "/api/v1/domains/void/engrams").await;
    assert_eq!(empty.status(), 200, "a registered domain answers");
    let body: serde_json::Value = empty.json().await.unwrap();
    assert_eq!(body["total"], 0, "and holds nothing: {body}");
    assert!(hit_permalinks(&body).is_empty(), "{body}");

    let filtered: serde_json::Value = get(fixture.addr, "/api/v1/domains/eng/engrams?tags=nothing")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        filtered["total"], 0,
        "a filter that selects nothing is empty, not missing: {filtered}"
    );

    let unknown = get(fixture.addr, "/api/v1/domains/ghost/engrams").await;
    assert_eq!(unknown.status(), 404, "an unregistered domain is missing");
    assert_eq!(
        unknown.headers()["content-type"],
        "application/problem+json"
    );
    let body: serde_json::Value = unknown.json().await.unwrap();
    assert_eq!(body["title"], "not found");
    let detail = body["detail"].as_str().unwrap();
    assert!(detail.contains("ghost"), "{detail}");
    assert!(detail.contains("eng"), "the valid set is named: {detail}");
}

/// The detail route answers with the engram itself - its frontmatter, its
/// markdown and the graph the engine resolves around it - plus an `ETag` a
/// later conditional write can present. The validator is the SHA-256 of the
/// markdown, quoted as RFC 9110 requires of a strong one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engram_detail_carries_the_source_and_a_strong_etag() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/engrams/alpha").await;
    assert_eq!(resp.status(), 200);
    let etag = resp
        .headers()
        .get("etag")
        .expect("the detail response carries an ETag")
        .to_str()
        .unwrap()
        .to_string();
    let cache_control = header(&resp, "cache-control");
    let body: serde_json::Value = resp.json().await.unwrap();

    assert_eq!(body["domain"], "eng");
    assert_eq!(body["permalink"], "alpha");
    assert_eq!(body["title"], "Alpha");
    assert_eq!(body["url"], "crystalline://eng/alpha");
    assert_eq!(
        body["frontmatter"]["title"], "Alpha",
        "the frontmatter is part of the answer: {body}"
    );
    assert_eq!(body["frontmatter"]["permalink"], "alpha");

    let on_disk = fixture.engram_bytes("alpha.md");
    assert_eq!(
        body["content"].as_str().unwrap().as_bytes(),
        on_disk.as_slice(),
        "the content is the markdown as written: {body}"
    );
    // The anonymous viewer reads it as read-only, so its tag ends in `-ro`.
    assert_eq!(
        etag,
        format!(
            "\"{}-{}-ro\"",
            sha256_hex(&on_disk),
            crystalline_core::VERSION
        ),
        "the ETag is the quoted SHA-256 of that markdown, versioned"
    );
    assert!(
        etag.starts_with('"') && etag.ends_with('"') && !etag.starts_with("W/"),
        "a strong validator, quoted: {etag}"
    );
    assert_eq!(
        cache_control, "no-cache",
        "the ETag is this response's whole freshness story, so a cache has to \
         come back and ask rather than guess a lifetime for it"
    );
}

/// **The detail payload names the page this caller opens the engram at**,
/// worked out from the request's own `Host` rather than from the bind: an
/// answer served to a browser has to carry the address that browser is at.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_detail_payload_carries_the_page_url_for_the_host_it_was_asked_at() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/engrams/alpha").await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();

    let web = body["web_url"]
        .as_str()
        .unwrap_or_else(|| panic!("the detail payload carries a page address: {body}"));
    assert_eq!(
        web,
        format!("http://{}/d/eng/e/alpha", fixture.addr),
        "the origin the request arrived at, port and all: {web}"
    );
    assert_eq!(
        body["url"], "crystalline://eng/alpha",
        "the agent's own address is untouched: {body}"
    );
    assert!(
        body.get("web_url_note").is_none(),
        "a resolved address says nothing about the setting: {body}"
    );
}

/// A client that already holds the engram's checksum is answered 304 with no
/// body, and a stale token still serves the full engram. Both statuses carry
/// `Cache-Control: no-cache`, the same pairing the attachment reads ship.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engram_detail_honours_if_none_match() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/engrams/alpha").await;
    let etag = header(&resp, "etag");

    let resp = get_if_none_match(fixture.addr, "/api/v1/domains/eng/engrams/alpha", &etag).await;
    assert_eq!(resp.status(), 304);
    assert_eq!(header(&resp, "etag"), etag, "a 304 still names the version");
    assert_eq!(
        header(&resp, "cache-control"),
        "no-cache",
        "and it repeats the directive, so the stored response keeps having to \
         revalidate rather than becoming heuristically fresh on this answer"
    );
    assert!(
        resp.bytes().await.unwrap().is_empty(),
        "a 304 carries no body"
    );

    // A stale token is not a match, so the engram comes back in full.
    let resp = get_if_none_match(
        fixture.addr,
        "/api/v1/domains/eng/engrams/alpha",
        "\"0000000000\"",
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(header(&resp, "cache-control"), "no-cache");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["permalink"], "alpha");
}

/// The same incident the manifest test pins, for the engram detail route: an
/// older version's tag, and the bare checksum a pre-versioning client
/// remembers, are both a miss - only the current versioned tag answers 304.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engram_detail_if_none_match_is_scoped_to_this_versions_shape() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/engrams/alpha").await;
    let etag = header(&resp, "etag");
    let checksum = etag.trim_matches('"').rsplit_once('-').unwrap().0;

    let current = get_if_none_match(fixture.addr, "/api/v1/domains/eng/engrams/alpha", &etag).await;
    assert_eq!(current.status(), 304);

    let older = get_if_none_match(
        fixture.addr,
        "/api/v1/domains/eng/engrams/alpha",
        &format!("\"{checksum}-0.18.1\""),
    )
    .await;
    assert_eq!(older.status(), 200, "an older version's tag is not today's");
    let body: serde_json::Value = older.json().await.unwrap();
    assert_eq!(body["permalink"], "alpha");

    let bare = get_if_none_match(
        fixture.addr,
        "/api/v1/domains/eng/engrams/alpha",
        &format!("\"{checksum}\""),
    )
    .await;
    assert_eq!(
        bare.status(),
        200,
        "a bare checksum is not the versioned tag"
    );
}

/// A permalink is a path, not a segment: the route captures the rest of the URL
/// so an engram two folders down is reachable by the permalink it carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engram_detail_resolves_a_permalink_with_folders() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/engrams/notes/deep/gamma").await;
    assert_eq!(resp.status(), 200, "a nested permalink resolves");
    let etag = resp.headers()["etag"].to_str().unwrap().to_string();
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["permalink"], "notes/deep/gamma");
    assert_eq!(body["path"], "notes/deep/gamma.md");
    // Read as the anonymous viewer, so read-only: the tag ends in `-ro`.
    assert_eq!(
        etag,
        format!(
            "\"{}-{}-ro\"",
            sha256_hex(&fixture.engram_bytes("notes/deep/gamma.md")),
            crystalline_core::VERSION
        )
    );
}

/// An engram nobody wrote is a 404 problem detail, the same shape every other
/// failure on this surface has, and the engine's own message says what was
/// looked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_permalink_is_a_404_problem_detail() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/engrams/notes/ghost").await;
    assert_eq!(resp.status(), 404);
    assert_eq!(resp.headers()["content-type"], "application/problem+json");
    assert!(
        resp.headers().get("etag").is_none(),
        "a failure carries no validator"
    );
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], 404);
    assert_eq!(body["title"], "not found");
    let detail = body["detail"].as_str().unwrap();
    assert!(detail.contains("notes/ghost"), "{detail}");
    assert!(detail.contains("eng"), "{detail}");
}

/// What points at an engram comes back in the page envelope every listing on
/// this surface uses, with the referencing engram's address rather than only
/// its path, and with the per-relation summary a client draws its chips from.
///
/// The fixture domain holds one inbound reference - Beta declares
/// `relates_to [[Alpha]]` - which is enough to pin the shape end to end. What
/// paging and ordering do across many references is pinned at the store level,
/// on both backends, where the fixture can hold as many as the assertions need.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_references_carry_the_page_envelope_and_the_relation_summary() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/inbound/alpha").await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();

    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["page"], 1, "{body}");
    assert_eq!(body["limit"], 10, "{body}");
    assert_eq!(body["count"], 1, "{body}");
    assert_eq!(
        body["types"],
        serde_json::json!([{ "rel": "relates_to", "count": 1 }]),
        "the summary is one entry per relation type pointing here: {body}"
    );
    let hit = &body["hits"][0];
    assert_eq!(hit["domain"], "eng", "{body}");
    assert_eq!(
        hit["permalink"], "notes/beta",
        "a hit is addressed, so a client can link to it: {body}"
    );
    assert_eq!(hit["title"], "Beta", "{body}");
    assert_eq!(hit["path"], "notes/beta.md", "{body}");
    assert_eq!(
        hit["status"], "current",
        "with its lifecycle, so a retired linker reads as one: {body}"
    );
    assert_eq!(hit["rel"], "relates_to", "{body}");
}

/// `rel` and `q` narrow the page and its total, and neither touches the
/// summary: it is the map a reader filters with, so it may not redraw itself
/// while it is being used.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_references_filter_without_changing_the_summary() {
    let fixture = serve_anonymous().await;
    let summary = serde_json::json!([{ "rel": "relates_to", "count": 1 }]);

    let matched = get(fixture.addr, "/api/v1/domains/eng/inbound/alpha?q=BET").await;
    let body: serde_json::Value = matched.json().await.unwrap();
    assert_eq!(body["total"], 1, "q matches the title, folded: {body}");
    assert_eq!(body["hits"][0]["permalink"], "notes/beta", "{body}");

    for path in [
        // A relation type nothing points here with.
        "/api/v1/domains/eng/inbound/alpha?rel=links_to",
        // Text no linker's title or path carries.
        "/api/v1/domains/eng/inbound/alpha?q=nobody",
        // A page past the end, which is empty rather than an error.
        "/api/v1/domains/eng/inbound/alpha?page=9",
    ] {
        let resp = get(fixture.addr, path).await;
        assert_eq!(resp.status(), 200, "{path}");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["count"], 0, "{path}: {body}");
        assert_eq!(
            body["hits"],
            serde_json::json!([]),
            "{path} selects nothing: {body}"
        );
        assert_eq!(
            body["types"], summary,
            "{path} leaves the summary alone: {body}"
        );
    }
}

/// How much of an index one request may materialize is not the caller's to
/// choose, and a number too big for the database's own integer is answered
/// rather than obeyed.
///
/// Both halves matter. An enormous `limit` is clamped to the ceiling and the
/// envelope says so, instead of being cast to a negative bound that SQLite reads
/// as "no limit" and Postgres refuses; an enormous `page` is an empty page
/// carrying the true total, instead of a wrapped offset serving page one under
/// any page number.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_paging_bounds_are_the_servers_to_set() {
    let fixture = serve_anonymous().await;

    let resp = get(
        fixture.addr,
        "/api/v1/domains/eng/inbound/alpha?limit=18446744073709551615",
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["limit"], 100,
        "the page size is clamped to the ceiling, and reported as clamped: {body}"
    );
    assert_eq!(body["count"], 1, "{body}");
    assert_eq!(body["total"], 1, "{body}");

    let resp = get(
        fixture.addr,
        "/api/v1/domains/eng/inbound/alpha?page=18446744073709551615&limit=1",
    )
    .await;
    assert_eq!(resp.status(), 200, "a huge page number is not a 500");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["hits"],
        serde_json::json!([]),
        "a page past the end is empty, not page one: {body}"
    );
    assert_eq!(body["count"], 0, "{body}");
    assert_eq!(body["total"], 1, "the total is still the truth: {body}");

    // The ordinary page still echoes what it was given, so the clamp above is a
    // ceiling rather than a fixed answer.
    let resp = get(
        fixture.addr,
        "/api/v1/domains/eng/inbound/alpha?page=2&limit=1",
    )
    .await;
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["page"], 2, "{body}");
    assert_eq!(body["limit"], 1, "{body}");
    assert_eq!(body["hits"], serde_json::json!([]), "{body}");
}

/// The same 404s the detail route answers, for the same reasons: a path segment
/// names a resource, and an engram retired out from under an open page is told
/// plainly rather than answered with an empty panel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_inbound_targets_are_404_problem_details() {
    let fixture = serve_anonymous().await;
    for (path, needle) in [
        ("/api/v1/domains/eng/inbound/notes/ghost", "notes/ghost"),
        ("/api/v1/domains/ghost/inbound/alpha", "ghost"),
    ] {
        let resp = get(fixture.addr, path).await;
        assert_eq!(resp.status(), 404, "{path} must be a 404");
        assert_eq!(resp.headers()["content-type"], "application/problem+json");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["status"], 404, "{path}: {body}");
        assert!(
            body["detail"].as_str().unwrap().contains(needle),
            "{path}: {body}"
        );
    }
}

/// A domain nobody registered is a 404 problem detail that names the domains
/// that do exist, the same answer the engine's other verbs give.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_domain_is_a_404_problem_detail() {
    let fixture = serve_anonymous().await;
    for path in [
        "/api/v1/domains/ghost/tree",
        "/api/v1/domains/ghost/manifest",
        "/api/v1/domains/ghost/engrams",
    ] {
        let resp = get(fixture.addr, path).await;
        assert_eq!(resp.status(), 404, "{path} must be a 404");
        assert_eq!(resp.headers()["content-type"], "application/problem+json");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["status"], 404);
        assert_eq!(body["title"], "not found");
        let detail = body["detail"].as_str().unwrap();
        assert!(detail.contains("ghost"), "{detail}");
        assert!(detail.contains("eng"), "the valid set is named: {detail}");
    }
}

/// axum's own extractor rejections are rendered in the same problem+json
/// contract as everything else, so a client never has to parse a plain-text
/// body it was not expecting: a query parameter of the wrong type is a 400
/// problem detail rather than `Failed to deserialize query string` in text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_query_parameter_is_a_problem_detail() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/domains/eng/tree?depth=deep").await;
    assert_eq!(resp.status(), 400);
    assert_eq!(resp.headers()["content-type"], "application/problem+json");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], 400);
    assert_eq!(body["title"], "invalid request");
    assert!(
        body["detail"].as_str().unwrap().contains("query"),
        "the detail says what was wrong: {body}"
    );
}

/// A method a route does not serve is a 405 problem detail rather than axum's
/// empty default, and it still carries the `Allow` header the HTTP spec asks
/// for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_method_is_a_405_problem_detail() {
    let fixture = serve_anonymous().await;
    // `PUT` rather than `POST`: the domain listing serves a POST now (domain
    // registration), so the probe has to be a method the path genuinely does
    // not serve, or this would test a handler's 415 instead of the router's
    // 405.
    let resp = client()
        .put(format!("http://{}/api/v1/domains", fixture.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 405);
    assert_eq!(resp.headers()["content-type"], "application/problem+json");
    assert!(
        resp.headers()
            .get("allow")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("GET")),
        "a 405 names the methods that do work: {:?}",
        resp.headers()
    );
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], 405);
    assert_eq!(body["title"], "method not allowed");
}

/// The same contract on the way in: a login body axum cannot deserialize is a
/// problem detail, whether it is unparseable, the wrong shape or sent without a
/// JSON content type.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_request_body_is_a_problem_detail() {
    let fixture = serve_with_ada(AuthOptions::default()).await;
    let url = format!("http://{}/api/v1/auth/login", fixture.addr);
    let cases = [
        // Unparseable JSON.
        (
            client()
                .post(&url)
                .header("content-type", "application/json")
                .body("{"),
            400,
        ),
        // Parseable, but not the shape the handler takes.
        (
            client().post(&url).json(&serde_json::json!({"name": 7})),
            422,
        ),
        // No JSON content type at all.
        (client().post(&url).body("name=ada"), 415),
    ];
    for (request, expected) in cases {
        let resp = request.send().await.unwrap();
        assert_eq!(resp.status(), expected);
        assert_eq!(resp.headers()["content-type"], "application/problem+json");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["status"], expected);
        assert!(
            !body["detail"].as_str().unwrap().is_empty(),
            "the detail says what was wrong: {body}"
        );
    }
}

/// Search is `search_engrams` behind a query string: the text selects on the
/// body rather than on a title, every filter narrows the same way the MCP tool's
/// does, and the engine's page envelope comes through unchanged.
///
/// The word searched for lives only in the fixture bodies, so a hit proves the
/// content was matched rather than the permalink the URL already carries. The
/// fixture has no embeddings and the test engine no provider, so hybrid resolves
/// to its text fallback and the response says so in `mode`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_finds_engrams_by_their_content() {
    let fixture = serve_anonymous().await;

    let resp = get(fixture.addr, "/api/v1/search?q=rule").await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["mode"], "text",
        "hybrid falls back to text with no embeddings to search: {body}"
    );
    assert_eq!(body["page"], 1, "the page envelope is the engine's: {body}");
    assert_eq!(body["limit"], 10, "{body}");
    assert_eq!(
        body["total"], 3,
        "the three bodies, not the MANIFEST: {body}"
    );
    let mut found = hit_permalinks(&body);
    found.sort();
    assert_eq!(
        found,
        vec![
            "alpha".to_string(),
            "notes/beta".to_string(),
            "notes/deep/gamma".to_string()
        ],
        "{body}"
    );

    // Every filter, mapped one for one onto the search parameters.
    let typed: serde_json::Value = get(fixture.addr, "/api/v1/search?q=rule&type=guide")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(hit_permalinks(&typed), vec!["notes/beta".to_string()]);

    let tagged: serde_json::Value = get(fixture.addr, "/api/v1/search?q=rule&tags=eng,nested")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        tagged["total"], 2,
        "a comma list is split and every tag must match: {tagged}"
    );

    let statused: serde_json::Value = get(fixture.addr, "/api/v1/search?q=rule&status=draft")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(statused["total"], 0, "nothing is a draft here: {statused}");

    let recent: serde_json::Value = get(fixture.addr, "/api/v1/search?q=rule&after=2026-06-01")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        recent["total"], 0,
        "everything was recorded before that: {recent}"
    );

    let titled: serde_json::Value = get(fixture.addr, "/api/v1/search?q=Alpha&search_type=title")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        titled["mode"], "title",
        "the mode asked for is used: {titled}"
    );
    assert_eq!(hit_permalinks(&titled), vec!["alpha".to_string()]);

    let bounded: serde_json::Value = get(
        fixture.addr,
        "/api/v1/search?q=rule&search_type=text&min_similarity=0.5&limit=2&page=2",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(bounded["page"], 2, "{bounded}");
    assert_eq!(bounded["limit"], 2, "{bounded}");
    assert_eq!(bounded["total"], 3, "the total spans the pages: {bounded}");
    assert_eq!(bounded["count"], 1, "the tail of three: {bounded}");
}

/// A domain in the query string is a filter, not a resource: it narrows what is
/// searched and an unmatched name narrows it to nothing. That is what separates
/// it from a domain in a path segment, which names a resource and 404s when
/// nobody registered it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_domain_filter_narrows_rather_than_404s() {
    let fixture = serve_anonymous().await;

    let scoped: serde_json::Value = get(fixture.addr, "/api/v1/search?q=rule&domains=eng")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(scoped["total"], 3, "{scoped}");

    let elsewhere: serde_json::Value = get(fixture.addr, "/api/v1/search?q=rule&domains=void")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        elsewhere["total"], 0,
        "the other registered domain holds nothing: {elsewhere}"
    );

    let unknown = get(fixture.addr, "/api/v1/search?q=rule&domains=ghost").await;
    assert_eq!(
        unknown.status(),
        200,
        "an unregistered name in a filter selects nothing, it does not 404"
    );
    let body: serde_json::Value = unknown.json().await.unwrap();
    assert_eq!(body["total"], 0, "{body}");

    // The list is split on commas, so both names are asked for at once.
    let both: serde_json::Value = get(fixture.addr, "/api/v1/search?q=rule&domains=eng,void")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(both["total"], 3, "{both}");

    let activity: serde_json::Value = get(fixture.addr, "/api/v1/activity?domains=ghost")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        activity["count"], 0,
        "the same rule on activity: {activity}"
    );

    let vocab = get(fixture.addr, "/api/v1/vocabulary?domain=ghost").await;
    assert_eq!(vocab.status(), 200, "and on the vocabulary");
    let body: serde_json::Value = vocab.json().await.unwrap();
    assert!(body["tags"].as_array().unwrap().is_empty(), "{body}");
}

/// A value the engine refuses is a 422 problem detail carrying the engine's own
/// message, so the caller is told which values do work rather than being handed
/// a bare status.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_search_type_is_a_422_carrying_the_engines_message() {
    let fixture = serve_anonymous().await;
    let resp = get(fixture.addr, "/api/v1/search?q=rule&search_type=nope").await;
    assert_eq!(resp.status(), 422);
    assert_eq!(resp.headers()["content-type"], "application/problem+json");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], 422);
    assert_eq!(body["title"], "invalid request");
    let detail = body["detail"].as_str().unwrap();
    assert!(
        detail.contains("unknown search_type 'nope'"),
        "the engine's own message arrives verbatim: {detail}"
    );
    assert!(
        detail.contains("hybrid, text, semantic, title or permalink"),
        "and it names what does work: {detail}"
    );
}

/// The vocabulary endpoint hands back what the domains are written in: the tags
/// in use with their counts, the observation categories and the relation types.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vocabulary_lists_the_tags_and_relation_types_in_use() {
    let fixture = serve_anonymous().await;

    let resp = get(fixture.addr, "/api/v1/vocabulary").await;
    assert_eq!(resp.status(), 200);
    let all: serde_json::Value = resp.json().await.unwrap();
    assert!(
        all["domain"].is_null(),
        "no domain was asked for, so none is echoed: {all}"
    );
    let tags = names(&all["tags"]);
    for tag in ["eng", "root", "nested", "manifest"] {
        assert!(tags.contains(&tag.to_string()), "{tag} missing from {all}");
    }
    let eng = all["tags"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "eng")
        .expect("the shared tag is listed");
    assert_eq!(eng["engrams"], 3, "it tags the three seeded engrams: {all}");
    assert!(
        names(&all["relation_types"]).contains(&"relates_to".to_string()),
        "the one relation the fixture declares: {all}"
    );
    // The engram types and statuses in use, counted the same way and always
    // present. The fixture is two `engram`s, one `guide` and the `manifest`,
    // all of them `current`.
    assert_eq!(
        all["types"],
        serde_json::json!([
            { "name": "engram", "count": 2 },
            { "name": "guide", "count": 1 },
            { "name": "manifest", "count": 1 },
        ]),
        "types count the fixture's engrams, most-used first then name: {all}"
    );
    assert_eq!(
        all["statuses"],
        serde_json::json!([{ "name": "current", "count": 4 }]),
        "every fixture engram is written in the one status: {all}"
    );

    let scoped: serde_json::Value = get(fixture.addr, "/api/v1/vocabulary?domain=void")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(scoped["domain"], "void", "the scope is echoed: {scoped}");
    assert!(
        scoped["tags"].as_array().unwrap().is_empty(),
        "the empty domain is written in nothing yet: {scoped}"
    );
    // Both new lists are present rather than omitted on an empty domain, so a
    // client can read them without a null check.
    assert_eq!(
        scoped["types"],
        serde_json::json!([]),
        "the empty domain reports an empty type list, not a missing one: {scoped}"
    );
    assert_eq!(
        scoped["statuses"],
        serde_json::json!([]),
        "and an empty status list: {scoped}"
    );

    // The other half of the scope, which the empty domain cannot show: a scope
    // onto a domain that holds something reports what that domain is written
    // in. The fixture puts everything in `eng`, so the scoped counts and the
    // unscoped ones agree here - the assertion that matters is that the filter
    // returns the domain's real vocabulary rather than an empty list, which is
    // the failure an unwired scope produces.
    let seeded: serde_json::Value = get(fixture.addr, "/api/v1/vocabulary?domain=eng")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(seeded["domain"], "eng", "the scope is echoed: {seeded}");
    assert_eq!(
        seeded["types"],
        serde_json::json!([
            { "name": "engram", "count": 2 },
            { "name": "guide", "count": 1 },
            { "name": "manifest", "count": 1 },
        ]),
        "the seeded domain's own types, counted: {seeded}"
    );
    assert_eq!(
        seeded["statuses"],
        serde_json::json!([{ "name": "current", "count": 4 }]),
        "and its own statuses: {seeded}"
    );
    let seeded_tags = names(&seeded["tags"]);
    for tag in ["eng", "root", "nested", "manifest"] {
        assert!(
            seeded_tags.contains(&tag.to_string()),
            "{tag} missing from the scoped tags: {seeded}"
        );
    }
    assert!(
        names(&seeded["relation_types"]).contains(&"relates_to".to_string()),
        "and the relation the fixture declares: {seeded}"
    );
}

/// Context walks the graph out from a `crystalline://` anchor: the anchor comes
/// back as a seed node, its neighbors come back beside it, and the edges between
/// them say how they are related.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_returns_the_anchor_and_its_neighborhood() {
    let fixture = serve_anonymous().await;

    let resp = get(
        fixture.addr,
        "/api/v1/context?anchor=crystalline://eng/alpha",
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["anchor"], "crystalline://eng/alpha");
    assert_eq!(body["depth"], 1, "one hop by default: {body}");
    let nodes = body["nodes"].as_array().unwrap();
    assert_eq!(nodes[0]["permalink"], "alpha", "the anchor leads: {body}");
    assert_eq!(nodes[0]["seed"], true, "and is marked as the seed: {body}");
    assert!(
        node_permalinks(&body).contains(&"notes/beta".to_string()),
        "the engram relating to it comes with: {body}"
    );
    let edges = body["edges"].as_array().unwrap();
    assert!(
        edges.iter().any(|e| e["rel_type"] == "relates_to"),
        "the edge says how they are related: {body}"
    );

    // `max_related` caps the neighborhood, `domains` filters it, and `depth` is
    // passed through to the traversal.
    let alone: serde_json::Value = get(
        fixture.addr,
        "/api/v1/context?anchor=crystalline://eng/alpha&max_related=0&depth=2",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(alone["depth"], 2, "{alone}");
    assert_eq!(
        node_permalinks(&alone),
        vec!["alpha".to_string()],
        "the seed alone: {alone}"
    );

    let filtered: serde_json::Value = get(
        fixture.addr,
        "/api/v1/context?anchor=crystalline://eng/alpha&domains=void",
    )
    .await
    .json()
    .await
    .unwrap();
    assert!(
        node_permalinks(&filtered).is_empty(),
        "a domain filter that matches nothing keeps nothing: {filtered}"
    );
}

/// The three ways an anchor can be wrong, each answered in the same problem+json
/// contract: absent is a rejected request, unparseable is one the server
/// understood and refused, and one pointing at nothing is missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_context_anchor_is_a_problem_detail() {
    let fixture = serve_anonymous().await;

    let missing = get(fixture.addr, "/api/v1/context").await;
    assert_eq!(missing.status(), 400, "the anchor is required");
    assert_eq!(
        missing.headers()["content-type"],
        "application/problem+json"
    );
    let body: serde_json::Value = missing.json().await.unwrap();
    assert!(
        body["detail"].as_str().unwrap().contains("anchor"),
        "the detail names the parameter: {body}"
    );

    let malformed = get(fixture.addr, "/api/v1/context?anchor=alpha").await;
    assert_eq!(malformed.status(), 422);
    let body: serde_json::Value = malformed.json().await.unwrap();
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("not a crystalline:// URL"),
        "the engine's own message: {body}"
    );

    let unknown = get(
        fixture.addr,
        "/api/v1/context?anchor=crystalline://eng/ghost",
    )
    .await;
    assert_eq!(unknown.status(), 404);
    let body: serde_json::Value = unknown.json().await.unwrap();
    assert_eq!(body["title"], "not found");
    assert!(body["detail"].as_str().unwrap().contains("ghost"), "{body}");
}

/// Activity is the recency window behind a query string: the timeframe decides
/// what is recent enough to report, and the type and domain filters narrow it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activity_respects_the_timeframe_and_its_filters() {
    let fixture = serve_anonymous().await;

    // The fixture was recorded on a fixed past date, so a one-day window reaches
    // nothing and a wide one reaches everything: the window is what changes the
    // answer.
    let today = get(fixture.addr, "/api/v1/activity?timeframe=1d").await;
    assert_eq!(today.status(), 200);
    let body: serde_json::Value = today.json().await.unwrap();
    assert_eq!(body["timeframe"], "1d", "the window is echoed: {body}");
    assert_eq!(body["count"], 0, "nothing was recorded yesterday: {body}");

    let ever: serde_json::Value = get(fixture.addr, "/api/v1/activity?timeframe=20y")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        ever["count"], 4,
        "the MANIFEST and the three seeded engrams: {ever}"
    );
    let permalinks: Vec<&str> = ever["engrams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["permalink"].as_str().unwrap())
        .collect();
    assert!(permalinks.contains(&"alpha"), "{ever}");

    let typed: serde_json::Value = get(fixture.addr, "/api/v1/activity?timeframe=20y&types=guide")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(typed["count"], 1, "only the guide: {typed}");
    assert_eq!(typed["engrams"][0]["permalink"], "notes/beta");

    let multi: serde_json::Value = get(
        fixture.addr,
        "/api/v1/activity?timeframe=20y&types=guide,manifest&domains=eng",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(multi["count"], 2, "a comma list is split: {multi}");

    let default: serde_json::Value = get(fixture.addr, "/api/v1/activity")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        default["timeframe"], "7d",
        "the engine's own default, not a second one here: {default}"
    );
}

/// The graph endpoint answers the same neighborhood `/context` walks, in the
/// shape a renderer draws: nodes carrying what labels and styles them, edges
/// carrying their direction and relation type, and a flag saying whether the
/// node cap cut anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graph_returns_the_nodes_and_typed_edges_around_an_anchor() {
    let fixture = serve_anonymous().await;

    let resp = get(fixture.addr, "/api/v1/graph?anchor=crystalline://eng/alpha").await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let permalinks = node_permalinks(&body);
    assert_eq!(permalinks[0], "alpha", "the anchor leads: {body}");
    assert!(
        permalinks.contains(&"notes/beta".to_string()),
        "the engram relating to it comes with: {body}"
    );
    assert_eq!(body["truncated"], false, "nothing was cut: {body}");

    // What a client draws a node with, all of it in the node itself.
    let anchor = &body["nodes"][0];
    assert_eq!(anchor["domain"], "eng");
    assert_eq!(anchor["title"], "Alpha");
    assert_eq!(anchor["status"], "current");
    assert_eq!(anchor["type"], "engram");
    let anchor_id = anchor["id"].as_i64().expect("a node carries its id");

    // The edge points from Beta, which declared the relation, at the anchor.
    let edges = body["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 1, "the one relation the fixture holds: {body}");
    assert_eq!(edges[0]["rel_type"], "relates_to");
    assert_eq!(edges[0]["to"], anchor_id, "and it points at Alpha: {body}");

    // The node cap is a real bound, and a cut slice says it was cut.
    let capped: serde_json::Value = get(
        fixture.addr,
        "/api/v1/graph?anchor=crystalline://eng/alpha&max_nodes=1",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(
        node_permalinks(&capped),
        vec!["alpha".to_string()],
        "the anchor alone: {capped}"
    );
    assert_eq!(capped["truncated"], true, "{capped}");
    assert!(
        capped["edges"].as_array().unwrap().is_empty(),
        "an edge whose other end was cut is cut too: {capped}"
    );

    // A second hop is served rather than refused, clamped or not.
    let deep = get(
        fixture.addr,
        "/api/v1/graph?anchor=crystalline://eng/alpha&depth=9",
    )
    .await;
    assert_eq!(
        deep.status(),
        200,
        "an over-deep request is clamped, not refused"
    );
}

/// The three ways an anchor can be wrong, answered here exactly as `/context`
/// answers them: a rejected request, one the server understood and refused, and
/// one pointing at nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_graph_anchor_is_a_problem_detail() {
    let fixture = serve_anonymous().await;

    let missing = get(fixture.addr, "/api/v1/graph").await;
    assert_eq!(missing.status(), 400, "the anchor is required");
    assert_eq!(
        missing.headers()["content-type"],
        "application/problem+json"
    );
    let body: serde_json::Value = missing.json().await.unwrap();
    assert!(
        body["detail"].as_str().unwrap().contains("anchor"),
        "the detail names the parameter: {body}"
    );

    let malformed = get(fixture.addr, "/api/v1/graph?anchor=alpha").await;
    assert_eq!(malformed.status(), 422);
    let body: serde_json::Value = malformed.json().await.unwrap();
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("not a crystalline:// URL"),
        "the engine's own message: {body}"
    );

    let unknown = get(fixture.addr, "/api/v1/graph?anchor=crystalline://eng/ghost").await;
    assert_eq!(unknown.status(), 404);
    assert_eq!(
        unknown.headers()["content-type"],
        "application/problem+json"
    );
    let body: serde_json::Value = unknown.json().await.unwrap();
    assert_eq!(body["title"], "not found");
    assert!(body["detail"].as_str().unwrap().contains("ghost"), "{body}");
}

/// Every user route is admin-only, and the refusal is about the role rather
/// than about the CSRF token: each request below carries a valid one, so a
/// viewer and an editor are refused on what they are, not on what they sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_routes_are_refused_to_a_viewer_and_an_editor() {
    for role in [Role::Viewer, Role::Editor] {
        let fixture = serve_with_auth(AuthOptions::default()).await;
        fixture
            .auth
            .add_user("ada", "Ada", None, role, "s3cret-s3cret")
            .await
            .unwrap();
        let (token, csrf) = login(fixture.addr, "ada", "s3cret-s3cret").await;
        let cases = [
            (reqwest::Method::GET, "/api/v1/users", None),
            (
                reqwest::Method::POST,
                "/api/v1/users",
                Some(
                    serde_json::json!({"name": "bob", "role": "viewer", "password": "hunter2-hunter2"}),
                ),
            ),
            (
                reqwest::Method::PATCH,
                "/api/v1/users/ada",
                Some(serde_json::json!({"role": "admin"})),
            ),
            (
                reqwest::Method::POST,
                "/api/v1/users/ada/password",
                Some(serde_json::json!({"password": "hunter2-hunter2"})),
            ),
            (reqwest::Method::DELETE, "/api/v1/users/ada", None),
        ];
        for (method, path, body) in cases {
            let mut request = as_session(fixture.addr, method.clone(), path, &token, &csrf);
            if let Some(body) = &body {
                request = request.json(body);
            }
            let resp = request.send().await.unwrap();
            assert_eq!(
                resp.status(),
                403,
                "a {role} must not reach {method} {path}"
            );
            assert_eq!(resp.headers()["content-type"], "application/problem+json");
            let detail: serde_json::Value = resp.json().await.unwrap();
            assert_eq!(detail["status"], 403);
        }
        let users = fixture.auth.list_users().await.unwrap();
        assert_eq!(users.len(), 1, "nothing a {role} sent changed anything");
        assert_eq!(users[0].role, role, "including its own row");
    }
}

/// `GET /users` searches, filters, sorts and pages: one fixture with every
/// sign-in kind, a disabled account, a GitHub link and a mix of seen and never
/// seen accounts, asked every way the route answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_user_listing_searches_filters_sorts_and_pages() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;
    let auth = &fixture.auth;
    auth.add_user(
        "ada",
        "Ada Lovelace",
        Some("ada@example.com"),
        Role::Viewer,
        "pw",
    )
    .await
    .unwrap();
    auth.add_user("zoe", "Zoë Müller", None, Role::Editor, "pw")
        .await
        .unwrap();
    auth.provision_linked_user(
        "https://idp.example",
        "sub-1",
        "sso",
        Some("Sam Single-Signon"),
        None,
        Role::Viewer,
        100,
    )
    .await
    .unwrap();
    auth.add_token_only_user("bot", "Build Bot", None, Role::Editor, "ci")
        .await
        .unwrap();
    auth.ensure_user("prox", Role::Viewer, 100).await.unwrap();
    auth.set_disabled("zoe", true).await.unwrap();
    auth.link_github("ada", "github.com", 7, "ada-gh")
        .await
        .unwrap();
    auth.mark_seen("ada").await.unwrap();

    let list = |query: &str| {
        let path = format!("/api/v1/users{query}");
        let (token, csrf) = (token.clone(), csrf.clone());
        async move {
            let resp = as_session(addr, reqwest::Method::GET, &path, &token, &csrf)
                .send()
                .await
                .unwrap();
            let status = resp.status().as_u16();
            let body: serde_json::Value = resp.json().await.unwrap();
            (status, body)
        }
    };
    let names = |query: &str| {
        let answer = list(query);
        async move {
            let (status, body) = answer.await;
            assert_eq!(status, 200, "{body}");
            user_names(&body)
        }
    };

    // No parameters: everyone, by name, with the new fields, and the total.
    let (status, all) = list("").await;
    assert_eq!(status, 200);
    assert_eq!(
        user_names(&all),
        ["ada", "bot", "prox", "root", "sso", "zoe"]
    );
    assert_eq!(all["total"], 6);
    let row = |name: &str| {
        all["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(row("ada")["sign_in"], "password");
    assert_eq!(row("ada")["github_linked"], true);
    assert_eq!(row("bot")["sign_in"], "token_only");
    assert_eq!(row("bot")["github_linked"], false);
    assert_eq!(row("prox")["sign_in"], "proxy");
    assert_eq!(row("sso")["sign_in"], "oidc");

    // q: prefix and word prefix, case and accents folded, exact email.
    assert_eq!(names("?q=ada").await, ["ada"]);
    assert_eq!(names("?q=LOVE").await, ["ada"]);
    assert_eq!(names("?q=muller").await, ["zoe"]);
    assert_eq!(names("?q=zo%C3%AB").await, ["zoe"]);
    assert_eq!(names("?q=signon").await, ["sso"]);
    assert_eq!(names("?q=ada%40example.com").await, ["ada"]);
    assert!(names("?q=ada%40example").await.is_empty());
    assert!(names("?q=nobody").await.is_empty());

    // Filters.
    assert_eq!(names("?role=editor").await, ["bot", "zoe"]);
    assert_eq!(names("?state=disabled").await, ["zoe"]);
    assert_eq!(
        names("?state=active").await,
        ["ada", "bot", "prox", "root", "sso"]
    );
    assert_eq!(names("?kind=token_only").await, ["bot"]);
    assert_eq!(names("?kind=proxy").await, ["prox"]);
    assert_eq!(names("?kind=oidc").await, ["sso"]);
    assert_eq!(names("?kind=password").await, ["ada", "root", "zoe"]);
    assert_eq!(names("?github=true").await, ["ada"]);
    assert_eq!(
        names("?github=false").await,
        ["bot", "prox", "root", "sso", "zoe"]
    );
    assert_eq!(
        names("?seen_after=2000-01-01T00:00:00Z").await,
        ["ada", "prox", "root"],
        "an account never seen is after nothing"
    );
    assert!(
        names("?seen_before=2000-01-01T00:00:00Z").await.is_empty(),
        "and before nothing"
    );
    assert_eq!(
        names("?seen_before=2100-01-01T00:00:00Z").await,
        ["ada", "prox", "root"]
    );
    assert_eq!(names("?role=viewer&kind=password").await, ["ada"]);
    assert_eq!(
        names("?kind=password&state=active&role=viewer&github=true&q=ada").await,
        ["ada"]
    );

    // Sorting, with name as the tiebreak.
    assert_eq!(
        names("?sort=name&dir=desc").await,
        ["zoe", "sso", "root", "prox", "bot", "ada"]
    );
    assert_eq!(
        names("?sort=display").await,
        ["ada", "bot", "prox", "root", "sso", "zoe"]
    );
    assert_eq!(
        names("?sort=role").await,
        ["ada", "prox", "sso", "bot", "zoe", "root"]
    );
    assert_eq!(
        names("?sort=role&dir=desc").await,
        ["root", "bot", "zoe", "ada", "prox", "sso"]
    );
    assert_eq!(
        names("?sort=state").await,
        ["ada", "bot", "prox", "root", "sso", "zoe"]
    );
    assert_eq!(
        names("?sort=state&dir=desc").await,
        ["zoe", "ada", "bot", "prox", "root", "sso"]
    );
    assert_eq!(
        names("?sort=kind").await,
        ["sso", "ada", "root", "zoe", "prox", "bot"]
    );

    // Never seen sorts last whichever way the sort runs.
    let asc = names("?sort=last_seen").await;
    let desc = names("?sort=last_seen&dir=desc").await;
    assert_eq!(asc[3..], ["bot", "sso", "zoe"]);
    assert_eq!(desc[3..], ["bot", "sso", "zoe"]);
    let mut seen_asc = asc[..3].to_vec();
    seen_asc.reverse();
    assert_eq!(seen_asc, desc[..3]);
    let mut seen_sorted = asc[..3].to_vec();
    seen_sorted.sort();
    assert_eq!(seen_sorted, ["ada", "prox", "root"]);

    // Paging: the total is the match count, whatever the page.
    let (_, page) = list("?limit=2&page=2").await;
    assert_eq!(user_names(&page), ["prox", "root"]);
    assert_eq!(page["total"], 6);
    let (_, page) = list("?limit=2").await;
    assert_eq!(user_names(&page), ["ada", "bot"], "page defaults to 1");
    let (_, page) = list("?limit=4&page=2").await;
    assert_eq!(user_names(&page), ["sso", "zoe"]);
    let (_, page) = list("?limit=2&page=9").await;
    assert!(user_names(&page).is_empty());
    assert_eq!(page["total"], 6);
    let (_, page) = list("?role=editor&limit=1&page=2&sort=name").await;
    assert_eq!(user_names(&page), ["zoe"]);
    assert_eq!(page["total"], 2, "the total counts the filtered set");
    let (_, page) = list("?page=2").await;
    assert_eq!(
        page["users"].as_array().unwrap().len(),
        6,
        "no limit, no paging"
    );

    // Malformed asks are refused.
    for bad in [
        "?limit=0",
        "?limit=501",
        "?page=0&limit=2",
        "?kind=carrier-pigeon",
        "?sort=shoe-size",
        "?seen_before=yesterday",
        "?seen_after=2026-13-45",
    ] {
        let (status, _) = list(bad).await;
        assert_eq!(status, 400, "{bad}");
    }
}

/// A name the store keeps for itself is the admin's to change, not the
/// server's failure: 422 with the store's own sentence, never the hidden 500.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reserved_account_name_is_a_422_with_the_stores_sentence() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let refused = as_session(
        fixture.addr,
        reqwest::Method::POST,
        "/api/v1/users",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({
        "name": "owner",
        "display": "Owner",
        "role": "editor",
        "password": "hunter2-hunter2",
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(refused.status(), 422);
    let body: serde_json::Value = refused.json().await.unwrap();
    let detail = body["detail"].as_str().unwrap();
    assert!(detail.contains("pick another name"), "{detail}");
    assert!(body.get("request_id").is_none(), "{body}");
}

/// The admin round trip: create an account, see it in the listing, edit it,
/// and remove it again. The response carries the account as stored - the name
/// folded, no password material - and the listing is the `{"users": [...]}`
/// envelope the CLI's `users list --json` already prints.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_creates_lists_edits_and_removes_an_account() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;

    let created = as_session(addr, reqwest::Method::POST, "/api/v1/users", &token, &csrf)
        .json(&serde_json::json!({
            "name": "  BoB ",
            "display": "Bob",
            "email": "bob@example.com",
            "role": "editor",
            "password": "hunter2-hunter2",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let body: serde_json::Value = created.json().await.unwrap();
    assert_eq!(
        body["user"]["name"], "bob",
        "the store folds the name: {body}"
    );
    assert_eq!(body["user"]["display"], "Bob");
    assert_eq!(body["user"]["email"], "bob@example.com");
    assert_eq!(body["user"]["role"], "editor");
    assert_eq!(body["user"]["disabled"], false);
    assert_eq!(
        user_fields(&body["user"]),
        vec![
            "disabled",
            "display",
            "email",
            "github_linked",
            "last_seen",
            "name",
            "reflection",
            "role",
            "sign_in"
        ],
        "no password material may reach the client: {body}"
    );

    let listed = as_session(addr, reqwest::Method::GET, "/api/v1/users", &token, &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(listed.status(), 200);
    let body: serde_json::Value = listed.json().await.unwrap();
    assert_eq!(
        user_names(&body),
        vec!["bob".to_string(), "root".to_string()],
        "every account, by name: {body}"
    );
    assert_eq!(
        user_fields(&body["users"][0]),
        vec![
            "disabled",
            "display",
            "email",
            "github_linked",
            "last_seen",
            "name",
            "reflection",
            "role",
            "sign_in"
        ],
        "the listing carries no hashes either: {body}"
    );

    let patched = as_session(
        addr,
        reqwest::Method::PATCH,
        "/api/v1/users/bob",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({"role": "viewer", "disabled": true}))
    .send()
    .await
    .unwrap();
    assert_eq!(patched.status(), 200);
    let body: serde_json::Value = patched.json().await.unwrap();
    assert_eq!(body["user"]["role"], "viewer", "{body}");
    assert_eq!(body["user"]["disabled"], true, "{body}");

    // Re-enable, then reset the password on its own route, which the store
    // only proves by accepting it at login.
    let re_enabled = as_session(
        addr,
        reqwest::Method::PATCH,
        "/api/v1/users/bob",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({"disabled": false}))
    .send()
    .await
    .unwrap();
    assert_eq!(re_enabled.status(), 200);
    let repaired = as_session(
        addr,
        reqwest::Method::POST,
        "/api/v1/users/bob/password",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({"password": "corrected horse"}))
    .send()
    .await
    .unwrap();
    assert_eq!(repaired.status(), 200);
    let (bob_token, _) = login(addr, "bob", "corrected horse").await;
    let me: serde_json::Value = client()
        .get(format!("http://{addr}/api/v1/auth/me"))
        .header("cookie", format!("fluid_session={bob_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["user"]["name"], "bob", "the new password works: {me}");

    let removed = as_session(
        addr,
        reqwest::Method::DELETE,
        "/api/v1/users/bob",
        &token,
        &csrf,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(removed.status(), 204);
    assert!(
        removed.bytes().await.unwrap().is_empty(),
        "204 carries no body"
    );

    let body: serde_json::Value =
        as_session(addr, reqwest::Method::GET, "/api/v1/users", &token, &csrf)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    assert_eq!(user_names(&body), vec!["root".to_string()], "{body}");
}

/// The Reflection level on the users routes: `POST` takes `role: none` and
/// `reflection`, `PATCH` changes `reflection` on its own (`default` clears
/// it), and a body that changes nothing names the four fields it could send.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_sets_knowledge_none_and_the_reflection_level() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;

    let created = as_session(addr, reqwest::Method::POST, "/api/v1/users", &token, &csrf)
        .json(&serde_json::json!({
            "name": "nora",
            "role": "none",
            "reflection": "contributor",
            "password": "hunter2-hunter2",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let body: serde_json::Value = created.json().await.unwrap();
    assert_eq!(body["user"]["role"], "none", "{body}");
    assert_eq!(body["user"]["reflection"], "contributor", "{body}");

    let patch = |body: serde_json::Value| {
        as_session(
            addr,
            reqwest::Method::PATCH,
            "/api/v1/users/nora",
            &token,
            &csrf,
        )
        .json(&body)
        .send()
    };
    let cleared = patch(serde_json::json!({"reflection": "default"}))
        .await
        .unwrap();
    assert_eq!(cleared.status(), 200);
    let body: serde_json::Value = cleared.json().await.unwrap();
    assert_eq!(body["user"]["reflection"], "default", "{body}");
    assert_eq!(
        body["user"]["role"], "none",
        "the role is untouched: {body}"
    );

    let nothing = patch(serde_json::json!({})).await.unwrap();
    assert_eq!(nothing.status(), 422);
    let body: serde_json::Value = nothing.json().await.unwrap();
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("send role, reflection, disabled or display"),
        "{body}"
    );
}

/// An admin cannot lock itself out by hand: deleting or disabling its own
/// account is refused as a conflict, and the refusal reads differently from the
/// last-admin one - here another admin exists, so the installation is in no
/// danger and only the caller's own session is being protected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_cannot_delete_or_disable_itself() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;
    fixture
        .auth
        .add_user("ada", "Ada", None, Role::Admin, "s3cret-s3cret")
        .await
        .unwrap();

    for (method, path, body) in [
        (reqwest::Method::DELETE, "/api/v1/users/root", None),
        (
            reqwest::Method::PATCH,
            "/api/v1/users/root",
            Some(serde_json::json!({"disabled": true})),
        ),
        // The same account by another spelling: the comparison folds, so a
        // capitalized path is not a way around the check.
        (reqwest::Method::DELETE, "/api/v1/users/ROOT", None),
    ] {
        let mut request = as_session(addr, method.clone(), path, &token, &csrf);
        if let Some(body) = &body {
            request = request.json(body);
        }
        let resp = request.send().await.unwrap();
        assert_eq!(resp.status(), 409, "{method} {path} must be refused");
        assert_eq!(resp.headers()["content-type"], "application/problem+json");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["title"], "conflict");
        let detail = body["detail"].as_str().unwrap();
        assert!(
            detail.contains("your own account"),
            "the refusal says whose account it is: {body}"
        );
        assert!(
            !detail.contains("last admin"),
            "and it is not the last-admin refusal: {body}"
        );
    }

    let users = fixture.auth.list_users().await.unwrap();
    let root = users.iter().find(|u| u.name == "root").unwrap();
    assert!(!root.disabled, "the account is untouched and still enabled");
    assert_eq!(root.role, Role::Admin);
}

/// The store's last-admin guard reaches the wire as a 409 carrying its own
/// message. There is deliberately no escape hatch: an installation must never
/// be lockable out of its own user management over HTTP, and the CLI is the
/// recovery path. Self-demotion is the way to ask for it, since any other admin
/// caller would itself be a remaining admin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demoting_the_last_admin_is_refused_with_the_stores_message() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;

    let refused = as_session(
        addr,
        reqwest::Method::PATCH,
        "/api/v1/users/root",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({"role": "viewer"}))
    .send()
    .await
    .unwrap();
    assert_eq!(refused.status(), 409);
    assert_eq!(
        refused.headers()["content-type"],
        "application/problem+json"
    );
    let body: serde_json::Value = refused.json().await.unwrap();
    assert_eq!(body["title"], "conflict");
    let detail = body["detail"].as_str().unwrap();
    assert!(
        detail.contains("last admin"),
        "the store's own words: {body}"
    );
    assert!(
        detail.contains("add or enable another admin first"),
        "including what to do about it: {body}"
    );

    let users = fixture.auth.list_users().await.unwrap();
    assert_eq!(users[0].role, Role::Admin, "the demotion did not land");

    // With a second admin in place the same request goes through, so what
    // refused it was the guard and not the route.
    fixture
        .auth
        .add_user("ada", "Ada", None, Role::Admin, "s3cret-s3cret")
        .await
        .unwrap();
    let ok = as_session(
        addr,
        reqwest::Method::PATCH,
        "/api/v1/users/root",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({"role": "viewer"}))
    .send()
    .await
    .unwrap();
    assert_eq!(ok.status(), 200);
    let body: serde_json::Value = ok.json().await.unwrap();
    assert_eq!(body["user"]["role"], "viewer", "{body}");
}

/// A mutating admin request from a cookie session carries the CSRF token like
/// every other one: without it the middleware refuses before the handler runs,
/// and no account is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creating_an_account_needs_the_csrf_token() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;
    let body = serde_json::json!({"name": "bob", "role": "viewer", "password": "hunter2-hunter2"});

    let refused = client()
        .post(format!("http://{addr}/api/v1/users"))
        .header("cookie", format!("fluid_session={token}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(
        refused.headers()["content-type"],
        "application/problem+json"
    );
    assert_eq!(
        fixture.auth.list_users().await.unwrap().len(),
        1,
        "the refused request created nothing"
    );

    let ok = as_session(addr, reqwest::Method::POST, "/api/v1/users", &token, &csrf)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 201, "with the token it goes through");
}

/// The settlement, from the other side: a trusted-header admin that has not
/// called `/auth/me` carries no token, and every mutating request it sends is
/// refused - the JSON one it means to send as much as the form-shaped one a
/// cross-site page could. Before this task the header alone was enough and what
/// kept a cross-site form off these routes was the JSON content type the API
/// demands; that argument is now a second line of defence rather than the only
/// one, so a request that clears it is still refused without the token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_trusted_header_mutation_without_a_token_is_refused() {
    let fixture = serve_with_auth(AuthOptions {
        trusted_header: Some("remote-user"),
        ..AuthOptions::default()
    })
    .await;
    let addr = fixture.addr;
    fixture
        .auth
        .ensure_user("proxy", Role::Viewer, usize::MAX)
        .await
        .unwrap();
    fixture.auth.set_role("proxy", Role::Admin).await.unwrap();
    let url = format!("http://{addr}/api/v1/users");

    for content_type in [
        "application/x-www-form-urlencoded",
        "text/plain",
        "application/json",
    ] {
        let resp = client()
            .post(&url)
            .header("remote-user", "proxy")
            .header("content-type", content_type)
            .body(r#"{"name":"bob","role":"admin","password":"hunter2-hunter2"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            403,
            "a {content_type} body must not be acted on without the token"
        );
        assert_eq!(resp.headers()["content-type"], "application/problem+json");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(
            body["detail"].as_str().unwrap().contains("/auth/me"),
            "the refusal says where the token comes from: {body}"
        );
    }
    let names: Vec<String> = fixture
        .auth
        .list_users()
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.name)
        .collect();
    assert_eq!(names, vec!["proxy".to_string()], "nothing was created");
}

/// Nothing between this server and the browser may keep an auth answer.
///
/// `GET /auth/me` is the one that matters: a 200 answer to a GET carrying no
/// freshness information is exactly what a shared cache may store on a
/// heuristic, and the trusted-header mode puts a reverse proxy in front of this
/// surface by definition. A cached probe would hand the next user through that
/// proxy the previous one's identity, CSRF token and session cookie. Login and
/// logout carry the same material, so they are marked the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_auth_endpoints_are_never_cached() {
    let fixture = serve_with_ada(AuthOptions {
        anonymous: true,
        ..AuthOptions::default()
    })
    .await;
    let addr = fixture.addr;

    let anonymous_probe = get(addr, "/api/v1/auth/me").await;
    assert_eq!(anonymous_probe.status(), 200);
    assert_eq!(
        anonymous_probe.headers()["cache-control"],
        "no-store",
        "the probe must never be served from a cache"
    );

    let login = client()
        .post(format!("http://{addr}/api/v1/auth/login"))
        .json(&serde_json::json!({"name": "ada", "password": "s3cret-s3cret"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    assert_eq!(login.headers()["cache-control"], "no-store");
    let token = session_cookie(&login).unwrap();
    let body: serde_json::Value = login.json().await.unwrap();
    let csrf = body["csrf"].as_str().unwrap().to_string();

    // The probe that carries a real identity and reissues its token, which is
    // the answer with the most to lose.
    let session_probe = client()
        .get(format!("http://{addr}/api/v1/auth/me"))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(session_probe.status(), 200);
    assert_eq!(session_probe.headers()["cache-control"], "no-store");

    let logout = as_session(
        addr,
        reqwest::Method::POST,
        "/api/v1/auth/logout",
        &token,
        &csrf,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(logout.status(), 200);
    assert_eq!(logout.headers()["cache-control"], "no-store");
}

/// The probe ensures a session rather than issuing one per call.
///
/// A trusted-header client that keeps no cookie jar - a script, a health check,
/// a second tab opened before the first answer landed - would otherwise add a
/// session row every time it asked who it was. It reuses instead, which also
/// means every caller of one identity is handed the same token: the second tab
/// keeps working rather than being outvoted by whichever `Set-Cookie` arrived
/// last. The token alone authorizes the write, because in this mode the header
/// is what names the identity and the cookie carries nothing it does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_probes_reuse_one_session_for_a_trusted_header_identity() {
    let fixture = serve_with_auth(AuthOptions {
        trusted_header: Some("remote-user"),
        ..AuthOptions::default()
    })
    .await;
    let addr = fixture.addr;
    fixture
        .auth
        .add_user("root", "Root", None, Role::Admin, "rootpw-rootpw")
        .await
        .unwrap();
    assert_eq!(fixture.auth.session_count().await.unwrap(), 0);

    // A session that has already lapsed. Resolving a cookie is what usually
    // prunes, and a cookieless probe never resolves one, so the probe has to
    // clear this itself or a lapsed SSO session leaves a row behind for good.
    fixture.auth.create_session("root", -1).await.unwrap();
    assert_eq!(fixture.auth.session_count().await.unwrap(), 1);

    // The first probe issues the session; four more, each as cookieless as the
    // first, reuse it.
    let mut tokens = Vec::new();
    let mut cookies = Vec::new();
    for _ in 0..5 {
        let probe = client()
            .get(format!("http://{addr}/api/v1/auth/me"))
            .header("remote-user", "root")
            .send()
            .await
            .unwrap();
        assert_eq!(probe.status(), 200);
        cookies.push(session_cookie(&probe));
        let body: serde_json::Value = probe.json().await.unwrap();
        tokens.push(body["csrf"].as_str().unwrap().to_string());
    }
    assert_eq!(
        fixture.auth.session_count().await.unwrap(),
        1,
        "five probes, one session: the probe must not mint per call, and the \
         expired row must be gone rather than counted alongside"
    );
    assert!(
        cookies[0].is_some(),
        "the first probe issued the session, so it set the cookie"
    );
    assert!(
        cookies[1..].iter().all(Option::is_none),
        "a reused session has no unhashed token left to put in a cookie"
    );
    assert!(
        tokens.iter().all(|t| *t == tokens[0]),
        "every probe of one identity is handed the same token: {tokens:?}"
    );

    // The token from the last probe, which never saw a cookie, authorizes a
    // write on its own. This is the second tab, and the cookieless client.
    let created = client()
        .post(format!("http://{addr}/api/v1/users"))
        .header("remote-user", "root")
        .header("x-csrf-token", tokens.last().unwrap())
        .json(&serde_json::json!({"name": "bob", "role": "viewer", "password": "pw-long-enough"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    assert_eq!(
        fixture.auth.session_count().await.unwrap(),
        1,
        "and the write added no session either"
    );

    // A wrong token is still refused, so the fallback is a lookup and not a
    // way past the check.
    let refused = client()
        .post(format!("http://{addr}/api/v1/users"))
        .header("remote-user", "root")
        .header("x-csrf-token", "not-the-token")
        .json(&serde_json::json!({"name": "cyd", "role": "viewer", "password": "pw-long-enough"}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
}

/// A cookie that belongs to somebody else does not survive the probe.
///
/// This is the fixation rule login applies, on the path that needs it just as
/// much: behind an SSO proxy the header names who the caller is, so a cookie
/// planted on them names somebody else by definition, and leaving it live would
/// keep a session the victim never asked for open on their browser. The
/// judgement is on who the cookie belongs to rather than on whether the request
/// resolved a token, because an identity that already holds a session arrives
/// with a token either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_foreign_cookie_does_not_survive_the_probe() {
    let fixture = serve_with_auth(AuthOptions {
        trusted_header: Some("remote-user"),
        ..AuthOptions::default()
    })
    .await;
    let addr = fixture.addr;
    fixture
        .auth
        .add_user("root", "Root", None, Role::Admin, "rootpw-rootpw")
        .await
        .unwrap();
    fixture
        .auth
        .add_user("ada", "Ada", None, Role::Viewer, "s3cret-s3cret")
        .await
        .unwrap();
    let (adas_cookie, _) = login(addr, "ada", "s3cret-s3cret").await;
    assert_eq!(
        fixture.auth.session_owner(&adas_cookie).await.unwrap(),
        Some("ada".to_string())
    );

    // Root probes with Ada's cookie on it: root's own session is issued, and
    // Ada's is retired rather than left live beside it.
    let probe = client()
        .get(format!("http://{addr}/api/v1/auth/me"))
        .header("remote-user", "root")
        .header("cookie", format!("fluid_session={adas_cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), 200);
    let own = session_cookie(&probe).expect("the probe issued root a session");
    let body: serde_json::Value = probe.json().await.unwrap();
    assert_eq!(body["user"]["name"], "root", "the header is the authority");
    assert!(
        fixture
            .auth
            .session_owner(&adas_cookie)
            .await
            .unwrap()
            .is_none(),
        "the foreign session was retired"
    );

    // And it is gone for real: the cookie no longer authenticates anybody.
    let stale = client()
        .get(format!("http://{addr}/api/v1/domains"))
        .header("cookie", format!("fluid_session={adas_cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), 401);

    // The identity's own cookie is not collateral: probing again with the
    // session this call issued leaves it alone.
    let again = client()
        .get(format!("http://{addr}/api/v1/auth/me"))
        .header("remote-user", "root")
        .header("cookie", format!("fluid_session={own}"))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 200);
    assert_eq!(
        fixture.auth.session_owner(&own).await.unwrap(),
        Some("root".to_string()),
        "a caller's own session survives its own probe"
    );
}

/// The settlement end to end: a trusted-header admin is minted a session by
/// the probe, and only the minted token authorizes a mutation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_trusted_header_identity_is_minted_a_csrf_token_by_the_probe() {
    let fixture = serve_with_auth(AuthOptions {
        trusted_header: Some("x-forwarded-user"),
        ..AuthOptions::default()
    })
    .await;
    fixture
        .auth
        .add_user("root", "Root", None, Role::Admin, "rootpw-rootpw")
        .await
        .unwrap();

    // Without the probe: refused, told where the token comes from.
    let refused = client()
        .post(format!("http://{}/api/v1/users", fixture.addr))
        .header("x-forwarded-user", "root")
        .json(&serde_json::json!({"name": "bob", "role": "viewer", "password": "pw-long-enough"}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);

    // The probe mints a session and hands the token back.
    let probe = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("x-forwarded-user", "root")
        .send()
        .await
        .unwrap();
    let cookie = session_cookie(&probe).expect("the probe set a session cookie");
    let body: serde_json::Value = probe.json().await.unwrap();
    let csrf = body["csrf"].as_str().expect("the probe carries the token");

    // Header + cookie + token: the mutation goes through.
    let created = client()
        .post(format!("http://{}/api/v1/users", fixture.addr))
        .header("x-forwarded-user", "root")
        .header("cookie", format!("fluid_session={cookie}"))
        .header("x-csrf-token", csrf)
        .json(&serde_json::json!({"name": "bob", "role": "viewer", "password": "pw-long-enough"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);

    // A second probe with the cookie reissues the same token, not a new session.
    let again = client()
        .get(format!("http://{}/api/v1/auth/me", fixture.addr))
        .header("x-forwarded-user", "root")
        .header("cookie", format!("fluid_session={cookie}"))
        .send()
        .await
        .unwrap();
    assert!(
        session_cookie(&again).is_none(),
        "no second mint while the session lives"
    );
    let again: serde_json::Value = again.json().await.unwrap();
    assert_eq!(again["csrf"].as_str().unwrap(), csrf);
}

/// The anonymous viewer never reaches these routes, which is what keeps the
/// CSRF-less anonymous identity off every mutating admin path: it has no
/// account, so it is told to authenticate rather than being served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_anonymous_viewer_cannot_reach_the_user_routes() {
    let fixture = serve_anonymous().await;
    let addr = fixture.addr;

    let listed = get(addr, "/api/v1/users").await;
    assert_eq!(listed.status(), 401);
    assert_eq!(listed.headers()["content-type"], "application/problem+json");

    let created = client()
        .post(format!("http://{addr}/api/v1/users"))
        .json(&serde_json::json!({"name": "bob", "role": "admin", "password": "hunter2-hunter2"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 401);
    assert!(
        fixture.auth.list_users().await.unwrap().is_empty(),
        "nothing was created"
    );
}

/// The ways a user request can be wrong, each answered with the status a client
/// can branch on: a name already taken is a conflict, an account nobody created
/// is a 404, and a request the server understood but cannot act on is a 422.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_request_failures_are_classified() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;

    let duplicate = as_session(addr, reqwest::Method::POST, "/api/v1/users", &token, &csrf)
        .json(&serde_json::json!({"name": "Root", "role": "admin", "password": "hunter2-hunter2"}))
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), 409, "the name is taken");
    let body: serde_json::Value = duplicate.json().await.unwrap();
    assert!(
        body["detail"].as_str().unwrap().contains("root"),
        "the refusal names the account: {body}"
    );
    assert!(
        !body["detail"].as_str().unwrap().contains("UNIQUE"),
        "in product copy rather than in the database's words: {body}"
    );

    for (path, body, expected) in [
        (
            "/api/v1/users",
            serde_json::json!({"name": "  ", "role": "viewer", "password": "hunter2-hunter2"}),
            422,
        ),
        (
            "/api/v1/users",
            serde_json::json!({"name": "bob", "role": "viewer", "password": ""}),
            422,
        ),
        (
            "/api/v1/users",
            serde_json::json!({"name": "bob", "role": "wizard", "password": "hunter2-hunter2"}),
            422,
        ),
    ] {
        let resp = as_session(addr, reqwest::Method::POST, path, &token, &csrf)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), expected, "POST {body} must be refused");
        assert_eq!(resp.headers()["content-type"], "application/problem+json");
    }

    for (method, body) in [
        (
            reqwest::Method::PATCH,
            Some(serde_json::json!({"role": "viewer"})),
        ),
        (reqwest::Method::DELETE, None),
    ] {
        let mut request = as_session(addr, method.clone(), "/api/v1/users/ghost", &token, &csrf);
        if let Some(body) = &body {
            request = request.json(body);
        }
        let resp = request.send().await.unwrap();
        assert_eq!(resp.status(), 404, "{method} on an unknown account");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["title"], "not found");
        assert!(body["detail"].as_str().unwrap().contains("ghost"), "{body}");
    }

    // The password route is classified the same way: unknown account is 404,
    // and an empty replacement is 422 before the store is ever asked.
    let unknown = as_session(
        addr,
        reqwest::Method::POST,
        "/api/v1/users/ghost/password",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({"password": "hunter2-hunter2"}))
    .send()
    .await
    .unwrap();
    assert_eq!(unknown.status(), 404);
    let body: serde_json::Value = unknown.json().await.unwrap();
    assert_eq!(body["title"], "not found");
    assert!(body["detail"].as_str().unwrap().contains("ghost"), "{body}");

    let empty = as_session(
        addr,
        reqwest::Method::POST,
        "/api/v1/users/root/password",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({"password": ""}))
    .send()
    .await
    .unwrap();
    assert_eq!(empty.status(), 422);

    let nothing = as_session(
        addr,
        reqwest::Method::PATCH,
        "/api/v1/users/root",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({}))
    .send()
    .await
    .unwrap();
    assert_eq!(nothing.status(), 422, "a patch that changes nothing");
    let body: serde_json::Value = nothing.json().await.unwrap();
    assert!(
        body["detail"].as_str().unwrap().contains("role"),
        "the detail names what it takes: {body}"
    );
}

/// An admin resetting an account's password signs that account out. A session
/// never presents a password again, so a reset that left the old cookie live
/// would evict nobody - which is the whole point of resetting one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_password_reset_revokes_the_targets_sessions() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;
    fixture
        .auth
        .add_user("ada", "Ada", None, Role::Viewer, "s3cret-s3cret")
        .await
        .unwrap();
    let (ada, _) = login(addr, "ada", "s3cret-s3cret").await;
    let signed_in = client()
        .get(format!("http://{addr}/api/v1/domains"))
        .header("cookie", format!("fluid_session={ada}"))
        .send()
        .await
        .unwrap();
    assert_eq!(signed_in.status(), 200, "the session works to begin with");

    let reset = as_session(
        addr,
        reqwest::Method::POST,
        "/api/v1/users/ada/password",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({"password": "corrected horse"}))
    .send()
    .await
    .unwrap();
    assert_eq!(reset.status(), 200);

    let after = client()
        .get(format!("http://{addr}/api/v1/domains"))
        .header("cookie", format!("fluid_session={ada}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        after.status(),
        401,
        "the cookie from before the reset is dead"
    );
    // And the account is usable again with the password the admin set.
    login(addr, "ada", "corrected horse").await;
}

/// An admin resetting its own password is not a special case: the store call
/// is unconditional on whose account it names, so the caller's own session is
/// revoked exactly like any other target's would be, this one included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_resetting_its_own_password_revokes_its_own_session() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;

    let reset = as_session(
        addr,
        reqwest::Method::POST,
        "/api/v1/users/root/password",
        &token,
        &csrf,
    )
    .json(&serde_json::json!({"password": "corrected horse"}))
    .send()
    .await
    .unwrap();
    assert_eq!(reset.status(), 200);

    let after = client()
        .get(format!("http://{addr}/api/v1/domains"))
        .header("cookie", format!("fluid_session={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        after.status(),
        401,
        "the admin's own cookie from before the reset is dead"
    );
    // And the account is usable again with the password it just set.
    login(addr, "root", "corrected horse").await;
}

/// Disabling revokes rather than hides: re-enabling the account must not hand
/// back the cookies it held, or disabling a compromised account and enabling it
/// again would restore the intruder's session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabling_and_re_enabling_does_not_restore_the_old_sessions() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;
    fixture
        .auth
        .add_user("ada", "Ada", None, Role::Viewer, "s3cret-s3cret")
        .await
        .unwrap();
    let (ada, _) = login(addr, "ada", "s3cret-s3cret").await;

    for disabled in [true, false] {
        let resp = as_session(
            addr,
            reqwest::Method::PATCH,
            "/api/v1/users/ada",
            &token,
            &csrf,
        )
        .json(&serde_json::json!({ "disabled": disabled }))
        .send()
        .await
        .unwrap();
        assert_eq!(resp.status(), 200, "setting disabled={disabled}");
    }

    let after = client()
        .get(format!("http://{addr}/api/v1/domains"))
        .header("cookie", format!("fluid_session={ada}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        after.status(),
        401,
        "the session was deleted, not hidden while the flag was set"
    );
    // The account is enabled again, so a fresh login works.
    login(addr, "ada", "s3cret-s3cret").await;
}

/// Creating accounts is argon2 work like logging in, and it goes through the
/// same limiter. Asserted as liveness rather than as timing: every concurrent
/// request is answered and every account exists afterwards, which is what a
/// limiter that queues (rather than drops or deadlocks) looks like from
/// outside. The bound itself is asserted on the mechanism in
/// `rest::tests::the_login_limiter_caps_every_caller_that_hashes`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_account_creations_all_answer() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    let addr = fixture.addr;

    let mut tasks = Vec::new();
    for n in 0..12 {
        let (token, csrf) = (token.clone(), csrf.clone());
        tasks.push(tokio::spawn(async move {
            as_session(addr, reqwest::Method::POST, "/api/v1/users", &token, &csrf)
                .json(&serde_json::json!({
                    "name": format!("user{n}"),
                    "role": "viewer",
                    "password": "hunter2-hunter2",
                }))
                .send()
                .await
                .unwrap()
                .status()
        }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap(), 201, "every creation is answered");
    }
    assert_eq!(
        fixture.auth.list_users().await.unwrap().len(),
        13,
        "twelve new accounts beside the admin"
    );
}

/// An instance with `auth.anonymous` on and `auth.mcp` left off, serving one
/// domain registered as `local` whose MANIFEST names it `name`, under the
/// `aliases` given, with one engram at `ops/runbook`.
async fn anonymous_instance(local: &str, name: &str, aliases: &[&str]) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join(local);
    std::fs::create_dir_all(dir.join("ops")).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        crystalline_core::manifest_template(name, "2026-01-01"),
    )
    .unwrap();
    std::fs::write(
        dir.join("ops/runbook.md"),
        "---\ntype: engram\ntitle: Runbook\npermalink: ops/runbook\ntags:\n  - t\n\
         status: current\nrecorded_at: 2026-01-01\n---\n\n# Runbook\n\nthe rollback steps\n",
    )
    .unwrap();
    let mut entry = DomainEntry::file(dir);
    entry.aliases = aliases.iter().map(|a| a.to_string()).collect();
    let mut cfg = GlobalConfig {
        auth: Some(AuthConfig {
            anonymous: Some(true),
            ..AuthConfig::default()
        }),
        service: Some(ServiceConfig {
            response_format: Some(ResponseFormat::Json),
            ..ServiceConfig::default()
        }),
        ..GlobalConfig::default()
    };
    cfg.domains.insert(local.to_string(), entry);
    let config_path = tmp.path().join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap())),
        cfg,
        None,
        Some(config_path),
    ));
    engine.sync(None).await.unwrap();
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    let addr = serve_test_router(engine, auth.clone());
    Fixture {
        addr,
        auth,
        _tmp: tmp,
    }
}

/// [`anonymous_instance`] over one domain named `name` everywhere, with no
/// alias.
async fn anonymous_instance_with_one_domain(name: &str) -> Fixture {
    anonymous_instance(name, name, &[]).await
}

/// A domain path answers to the domain's canonical name and to its alias
/// exactly as it answers to its local name, the query string included.
#[tokio::test]
async fn a_domain_path_answers_to_the_canonical_name_and_an_alias() {
    let fixture = anonymous_instance("eng-knowledge", "eng", &["old-eng"]).await;
    let addr = fixture.addr;

    let body = |path: String| async move {
        let resp = get(addr, &path).await;
        let status = resp.status();
        let text = resp.text().await.unwrap();
        assert_eq!(status, 200, "GET {path}: {text}");
        text
    };
    let local = body("/api/v1/domains/eng-knowledge/tree?depth=2".to_string()).await;
    assert!(local.contains("ops/runbook"), "{local}");
    for spelling in ["eng", "old-eng"] {
        assert_eq!(
            body(format!("/api/v1/domains/{spelling}/tree?depth=2")).await,
            local,
            "{spelling} is the same domain"
        );
    }
    // Every other domain route too, the ones that hand the engine a bare name
    // (the MANIFEST, the attachment list) as much as the ones whose params
    // the engine localizes itself.
    for route in ["engrams/ops/runbook", "manifest", "attachments"] {
        let local = body(format!("/api/v1/domains/eng-knowledge/{route}")).await;
        for spelling in ["eng", "old-eng"] {
            assert_eq!(
                body(format!("/api/v1/domains/{spelling}/{route}")).await,
                local,
                "{route} under {spelling}"
            );
        }
    }
}

/// B-1 item 3: REST refuses every write of the anonymous viewer, so every
/// domain it reads carries `read_only: true`, whatever the MCP open tier may
/// write on an instance with auth.mcp off.
#[tokio::test]
async fn the_anonymous_viewer_reads_every_domain_as_read_only() {
    let fixture = anonymous_instance_with_one_domain("eng").await;
    let addr = fixture.addr;
    let listed: serde_json::Value = get(addr, "/api/v1/domains").await.json().await.unwrap();
    let row = listed["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "eng")
        .unwrap();
    assert_eq!(row["read_only"], true, "{row}");
    let tree: serde_json::Value = get(addr, "/api/v1/domains/eng/tree?depth=1")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(tree["read_only"], true, "{tree}");
    let read: serde_json::Value = get(addr, "/api/v1/domains/eng/engrams/ops/runbook")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(read["read_only"], true, "{read}");

    // A signed-in editor on the same instance writes the domain, so nothing
    // it reads carries the mark.
    fixture
        .auth
        .add_user("bob", "Bob", None, Role::Editor, "pw")
        .await
        .unwrap();
    let (token, csrf) = login(addr, "bob", "pw").await;
    for path in [
        "/api/v1/domains",
        "/api/v1/domains/eng/tree?depth=1",
        "/api/v1/domains/eng/engrams/ops/runbook",
    ] {
        let resp = as_session(addr, reqwest::Method::GET, path, &token, &csrf)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "GET {path}");
        let body: serde_json::Value = resp.json().await.unwrap();
        let marked = if path == "/api/v1/domains" {
            body["domains"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == "eng")
                .unwrap()["read_only"]
                .clone()
        } else {
            body["read_only"].clone()
        };
        assert!(marked.is_null(), "GET {path} as the editor: {body}");
    }
}

/// The engram read's tag follows who reads it: the anonymous viewer's
/// read-only answer is tagged apart, so its cached tag never answers 304 to a
/// signed-in editor, while a write still takes that tag as its precondition.
#[tokio::test]
async fn the_engram_etag_and_vary_follow_who_reads_it() {
    let fixture = anonymous_instance_with_one_domain("eng").await;
    let addr = fixture.addr;
    let path = "/api/v1/domains/eng/engrams/ops/runbook";
    let anonymous = get(addr, path).await;
    assert_eq!(anonymous.status(), 200);
    assert_eq!(header(&anonymous, "vary"), "Cookie, Authorization");
    let anonymous_tag = header(&anonymous, "etag");
    assert!(anonymous_tag.ends_with("-ro\""), "{anonymous_tag}");

    fixture
        .auth
        .add_user("bob", "Bob", None, Role::Editor, "pw")
        .await
        .unwrap();
    let (token, csrf) = login(addr, "bob", "pw").await;
    let session = |method: reqwest::Method| as_session(addr, method, path, &token, &csrf);

    let fresh = session(reqwest::Method::GET)
        .header("if-none-match", &anonymous_tag)
        .send()
        .await
        .unwrap();
    assert_eq!(fresh.status(), 200, "the anonymous tag is not the editor's");
    assert_eq!(header(&fresh, "vary"), "Cookie, Authorization");
    let editor_tag = header(&fresh, "etag");
    assert!(!editor_tag.contains("-ro"), "{editor_tag}");
    let body: serde_json::Value = fresh.json().await.unwrap();
    assert!(body.get("read_only").is_none(), "{body}");

    let cached = session(reqwest::Method::GET)
        .header("if-none-match", &editor_tag)
        .send()
        .await
        .unwrap();
    assert_eq!(cached.status(), 304);
    assert_eq!(header(&cached, "vary"), "Cookie, Authorization");

    let content = body["content"]
        .as_str()
        .unwrap()
        .replace("the rollback steps", "the rollback steps, checked");
    let put = session(reqwest::Method::PUT)
        .header("if-match", &anonymous_tag)
        .json(&serde_json::json!({ "content": content }))
        .send()
        .await
        .unwrap();
    let status = put.status();
    assert_eq!(status, 200, "{}", put.text().await.unwrap());
}

const LOCKED: &str =
    "'eng' is read-only; its owner or a manager switches read_only off in the domain policies";

fn lock_eng(fixture: &Fixture) {
    let path = fixture._tmp.path().join("eng/MANIFEST.md");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replacen("\n---\n", "\nread_only: on\n---\n", 1)).unwrap();
}

/// The status and the problem document's `detail` of a refused request.
async fn problem(resp: reqwest::Response) -> (u16, String) {
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    (
        status,
        body["detail"].as_str().unwrap_or_default().to_string(),
    )
}

/// Every REST write route answers a read-only domain with 403 and the one
/// sentence; the MANIFEST editor is refused too (decision D4); the owner's
/// switch-off is the one change it takes, after which the listing row carries
/// no `read_only` key at all (spec A-5).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_write_routes_refuse_a_read_only_domain_with_403_and_the_sentence() {
    let (fixture, token, csrf) = serve_as_admin(AuthOptions::default()).await;
    lock_eng(&fixture);
    let addr = fixture.addr;
    let session =
        |method: reqwest::Method, path: &str| as_session(addr, method, path, &token, &csrf);
    let alpha = FIXTURE_ENGRAMS[0].markdown();
    let detail = session(reqwest::Method::GET, "/api/v1/domains/eng/engrams/alpha")
        .send()
        .await
        .unwrap();
    let etag = header(&detail, "etag");
    let put = session(reqwest::Method::PUT, "/api/v1/domains/eng/engrams/alpha")
        .header("if-match", &etag)
        .json(&serde_json::json!({ "content": alpha }));
    assert_eq!(
        problem(put.send().await.unwrap()).await,
        (403, LOCKED.to_string())
    );
    let create = session(reqwest::Method::POST, "/api/v1/domains/eng/engrams")
        .json(&serde_json::json!({ "title": "Beta", "content": "Beta body." }));
    assert_eq!(
        problem(create.send().await.unwrap()).await,
        (403, LOCKED.to_string())
    );
    let delete = session(reqwest::Method::DELETE, "/api/v1/domains/eng/engrams/alpha")
        .header("if-match", &etag);
    assert_eq!(
        problem(delete.send().await.unwrap()).await,
        (403, LOCKED.to_string())
    );
    let file = session(
        reqwest::Method::PUT,
        "/api/v1/domains/eng/files/assets/a.txt",
    )
    .header("content-type", "text/plain")
    .body("x");
    assert_eq!(
        problem(file.send().await.unwrap()).await,
        (403, LOCKED.to_string())
    );
    let policy = session(reqwest::Method::PATCH, "/api/v1/domains/eng/manifest")
        .json(&serde_json::json!({ "sharing": "direct" }));
    assert_eq!(
        problem(policy.send().await.unwrap()).await,
        (403, LOCKED.to_string())
    );
    let read = session(reqwest::Method::GET, "/api/v1/domains/eng/manifest")
        .send()
        .await
        .unwrap();
    let manifest_etag = header(&read, "etag");
    let manifest_path = fixture._tmp.path().join("eng/MANIFEST.md");
    let locked_text = std::fs::read_to_string(&manifest_path).unwrap();
    let editor_put = session(reqwest::Method::PUT, "/api/v1/domains/eng/manifest")
        .header("if-match", &manifest_etag)
        .json(&serde_json::json!({
            "markdown": locked_text.replace("read_only: on", "read_only: off")
        }));
    assert_eq!(
        problem(editor_put.send().await.unwrap()).await,
        (403, LOCKED.to_string()),
        "the MANIFEST editor is not the way back (D4)"
    );

    let listed: serde_json::Value = session(reqwest::Method::GET, "/api/v1/domains")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let eng = listed["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "eng")
        .unwrap();
    assert_eq!(eng["read_only"], true);

    // The owner's switch-off is the one change it takes.
    let off = session(reqwest::Method::PATCH, "/api/v1/domains/eng/manifest")
        .json(&serde_json::json!({ "read_only": "off" }));
    assert_eq!(off.send().await.unwrap().status().as_u16(), 200);
    let listed: serde_json::Value = session(reqwest::Method::GET, "/api/v1/domains")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let eng = listed["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "eng")
        .unwrap();
    assert!(
        eng.get("read_only").is_none(),
        "a writable row carries no key: {eng}"
    );
    assert_eq!(
        std::fs::read_to_string(fixture._tmp.path().join("eng/alpha.md")).unwrap(),
        alpha,
        "no refused write reached the folder"
    );
}

/// A domain the index holds without a MANIFEST says so, beside a count that
/// has none in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_domain_with_engrams_and_no_manifest_says_so() {
    let (tmp, engine) = build_engine_with(AuthOptions::default(), &[]).await;
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("root", "Root", None, Role::Admin, "rootpw-rootpw")
        .await
        .unwrap();
    let addr = serve_test_router(engine, auth);
    let (token, csrf) = login(addr, "root", "rootpw-rootpw").await;
    let session =
        |method: reqwest::Method, path: &str| as_session(addr, method, path, &token, &csrf);

    let created = session(reqwest::Method::POST, "/api/v1/domains/void/engrams")
        .json(&serde_json::json!({ "title": "First", "content": "The first body." }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status().as_u16(), 201);
    let listed: serde_json::Value = session(reqwest::Method::GET, "/api/v1/domains")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let void = listed["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "void")
        .unwrap();
    assert_eq!(void["engrams"], 1, "{void}");
    assert_eq!(void["has_manifest"], false, "{void}");
}

/// When only the read of the MANIFEST names fails, the listing keeps its count
/// and says nothing about a MANIFEST, instead of a wrong "no".
///
/// The names query is the one of the two that reads `engram.path`, so renaming
/// that column breaks it and leaves the counts alone. Sequential: the store
/// that wrote the rows is closed before the column is renamed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_of_the_manifest_names_leaves_the_field_out() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("index.db");
    let dir = tmp.path().join("eng");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- eng\n\n## When to Use\n\n- eng questions\n",
    )
    .unwrap();
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("eng".to_string(), DomainEntry::file(dir));
    let config_path = tmp.path().join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("root", "Root", None, Role::Admin, "rootpw-rootpw")
        .await
        .unwrap();
    let engine_now = async || {
        let store = TursoStore::open(&db).await.unwrap();
        Arc::new(Engine::new(
            Arc::new(StoreLock::new(store)),
            cfg.clone(),
            None,
            Some(config_path.clone()),
        ))
    };
    let engine = engine_now().await;
    engine.sync(None).await.unwrap();
    drop(engine);
    {
        let name = db.to_string_lossy().to_string();
        let raw = match turso::Builder::new_local(&name)
            .experimental_multiprocess_wal(true)
            .build()
            .await
        {
            Ok(raw) => raw,
            Err(_) => turso::Builder::new_local(&name).build().await.unwrap(),
        };
        raw.connect()
            .unwrap()
            .execute_batch("ALTER TABLE engram RENAME COLUMN path TO path_gone;")
            .await
            .unwrap();
    }

    let addr = serve_test_router(engine_now().await, auth);
    let (token, csrf) = login(addr, "root", "rootpw-rootpw").await;
    let listed: serde_json::Value =
        as_session(addr, reqwest::Method::GET, "/api/v1/domains", &token, &csrf)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    let eng = &listed["domains"][0];
    assert_eq!(eng["engrams"], 1, "the count is still read: {eng}");
    assert!(eng.get("has_manifest").is_none(), "{eng}");
}

/// A write whose client goes away before it is served still finishes, and the
/// store takes the next write. The store's lock is held so the save waits
/// inside its handler; the client gives up on it there and drops the
/// connection, which drops the handler's future unless the write runs on a
/// task of its own; then the lock is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rest_write_whose_client_goes_away_still_finishes() {
    let (tmp, engine) = build_engine_with(AuthOptions::default(), &[]).await;
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("root", "Root", None, Role::Admin, "rootpw-rootpw")
        .await
        .unwrap();
    let addr = serve_test_router(engine.clone(), auth);
    let (token, csrf) = login(addr, "root", "rootpw-rootpw").await;
    let session =
        |method: reqwest::Method, path: &str| as_session(addr, method, path, &token, &csrf);

    let created = session(reqwest::Method::POST, "/api/v1/domains/void/engrams")
        .json(&serde_json::json!({ "title": "Held", "content": "The held body." }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        created.status().as_u16(),
        201,
        "{}",
        created.text().await.unwrap()
    );
    let detail = session(reqwest::Method::GET, "/api/v1/domains/void/engrams/held")
        .send()
        .await
        .unwrap();
    let etag = header(&detail, "etag");
    let body: serde_json::Value = detail.json().await.unwrap();
    let content = format!(
        "{}\nA line the gone client sent.\n",
        body["content"].as_str().unwrap()
    );

    let store = engine.store();
    let held = store.lock().await;
    let gone = session(reqwest::Method::PUT, "/api/v1/domains/void/engrams/held")
        .header("if-match", &etag)
        .json(&serde_json::json!({ "content": content }))
        .timeout(std::time::Duration::from_millis(500))
        .send()
        .await;
    assert!(gone.is_err(), "the save waits for the store: {gone:?}");
    // Time for the server to see the connection close.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    drop(held);

    let domain = store.lock().await.domain_id("void").await.unwrap().unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let rows = store
            .lock()
            .await
            .all_engram_contents(domain)
            .await
            .unwrap();
        if rows
            .iter()
            .any(|r| r.content.contains("A line the gone client sent."))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the save a gone client sent is written"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let after = session(reqwest::Method::POST, "/api/v1/domains/void/engrams")
        .json(&serde_json::json!({ "title": "After", "content": "The body after." }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        after.status().as_u16(),
        201,
        "{}",
        after.text().await.unwrap()
    );
}

/// What each operation of the API counts as, in the spelling of
/// `MOUNTED_OPERATIONS`; `opened` counts only with the header of an opening. A
/// new route is added here once somebody has decided it: to an action when a
/// person reads, searches, writes, discusses or shares with it, else to
/// [`NOT_COUNTED`]. `~` stands for `/domains/{domain}`.
const COUNTED: &[(Action, bool, &[&str])] = &[
    (
        Action::Search,
        true,
        &["GET /search", "GET ~/reflection/search"],
    ),
    (
        Action::Read,
        true,
        &[
            "GET ~/engrams/{permalink}",
            "GET ~/reflections/{path}",
            "GET ~/kept/{id}",
        ],
    ),
    (
        Action::Read,
        false,
        &["GET ~/history/version", "GET ~/archive"],
    ),
    (
        Action::Write,
        false,
        &[
            "POST ~/engrams",
            "PUT ~/engrams/{permalink}",
            "DELETE ~/engrams/{permalink}",
            "PUT ~/files/{path}",
            "DELETE ~/files/{path}",
            "PUT ~/manifest",
            "POST ~/retire",
            "POST ~/move",
            "POST ~/history/restore",
            "POST ~/archive/import",
            "POST ~/changes/discard",
            "POST ~/sync/conflicts/{id}/resolve",
            "POST ~/drafts/conflicts/{id}/resolve",
            "POST ~/evolve/ack",
            "DELETE ~/evolve/ack",
            "PUT ~/reflections/{path}",
            "DELETE ~/reflections/{path}",
            "PUT ~/reflection/assets/{path}",
            "DELETE ~/reflection/assets/{path}",
            "POST ~/reflection/move",
            "POST ~/reflection/move-asset",
            "POST ~/reflection/retire",
            "POST ~/reflection/restore",
            "POST ~/reflection/mark-stale",
        ],
    ),
    (
        Action::Discuss,
        false,
        &[
            "POST ~/reflection/threads",
            "POST ~/reflection/threads/{id}/{action}",
        ],
    ),
    (
        Action::Share,
        false,
        &[
            "POST ~/sync/share",
            "POST ~/sync/proposals/{number}/withdraw",
            "POST ~/draft-links",
            "POST ~/reflection/disclose",
        ],
    ),
];

/// The operations that are no action of a person: a screen loads them by
/// itself, or they are about settings, accounts and access.
const NOT_COUNTED: &[&str] = &[
    "GET /openapi.json",
    "POST /auth/login",
    "POST /auth/logout",
    "GET /auth/me",
    "POST /auth/setup",
    "GET /auth/oidc/login",
    "POST /auth/oidc/login",
    "GET /auth/oidc/callback",
    "GET /auth/providers",
    "POST /oauth/register",
    "GET /oauth/authorize",
    "GET /oauth/authorizations/{id}",
    "POST /oauth/authorizations/{id}",
    "POST /oauth/token",
    "POST /oauth/revoke",
    "GET /me/identity-links",
    "DELETE /me/identity-links/{issuer}",
    "GET /domains",
    "POST /domains",
    "DELETE /domains/{domain}",
    "POST ~/rename",
    "POST ~/rename/finish",
    "POST ~/rename/keep",
    "PUT ~/review",
    "GET ~/drafts",
    "PUT ~/visibility",
    "GET ~/members",
    "PUT ~/members/{principal}",
    "DELETE ~/members/{principal}",
    "GET ~/reflection-collaborators",
    "PUT ~/reflection-collaborators/{account}",
    "DELETE ~/reflection-collaborators/{account}",
    "PUT ~/owner",
    "GET ~/kept",
    "GET ~/kept/{id}/file",
    "DELETE ~/kept/{id}",
    "GET ~/sync",
    "POST ~/sync",
    "GET ~/sync/changes",
    "GET ~/sync/share",
    "GET ~/sync/conflicts/{id}",
    "GET ~/drafts/conflicts",
    "GET ~/drafts/conflicts/{id}",
    "GET ~/changes",
    "GET ~/changes/{path}",
    "POST ~/archive/preview",
    "GET ~/attachments",
    "GET ~/files/{path}",
    "GET ~/tree",
    "GET ~/manifest",
    "PATCH ~/manifest",
    "GET ~/engrams",
    "GET ~/inbound/{permalink}",
    "GET ~/history",
    "POST /validate",
    "GET /sync",
    "GET /events",
    "GET /collab/{domain}/{permalink}",
    "GET /collab-reflection/{domain}/{path}",
    "GET /vocabulary",
    "GET /context",
    "GET /activity",
    "GET /graph",
    "GET ~/automation",
    "GET /evolve",
    "GET /evolve-home/moves",
    "GET ~/evolve-home/move",
    "POST ~/evolve-home/move",
    "DELETE ~/evolve-home/move",
    "GET /reflection/domains",
    "GET /reflection/missed",
    "GET /reflection/takeovers",
    "GET ~/reflection",
    "POST ~/reflection/restore/skip",
    "GET ~/reflection/takeover",
    "POST ~/reflection/takeover",
    "DELETE ~/reflection/takeover",
    "POST ~/reflection/takeover/resolve",
    "GET ~/reflection/tree",
    "PATCH ~/reflection/settings",
    "GET ~/reflection/clock",
    "GET ~/reflection/threads",
    "GET ~/reflection/queue",
    "GET ~/reflection/review",
    "GET ~/reflection/summary",
    "GET ~/reflection/assets",
    "GET ~/reflection/assets/{path}",
    "GET /accounts/search",
    "GET /users",
    "POST /users",
    "POST /users/bulk",
    "GET /users/{name}",
    "PATCH /users/{name}",
    "DELETE /users/{name}",
    "DELETE /users/{name}/drafts",
    "GET /users/{name}/writes",
    "PUT /users/{name}/writes",
    "POST /users/{name}/password",
    "DELETE /users/{name}/github-link",
    "GET /agents",
    "POST /agents",
    "DELETE /agents/{name}",
    "POST /agents/{name}/tokens",
    "DELETE /agents/{name}/tokens/{id}",
    "GET /invites",
    "POST /invites",
    "DELETE /invites/{id}",
    "POST /invites/confirm",
    "POST /invites/redeem",
    "GET /settings/github",
    "GET /github/access",
    "DELETE /settings/github",
    "POST /settings/github/connect",
    "POST /settings/github/token",
    "POST /settings/github/app/manifest",
    "GET /github/app/created",
    "GET /github/app/setup",
    "GET /github/domain-name",
    "GET /me/github-identity",
    "DELETE /me/github-identity",
    "POST /me/github-identity/connect",
    "PUT /me/github-identity/token",
    "GET /me/github-link",
    "DELETE /me/github-link",
    "POST /me/github-link/start",
    "GET /github/link/callback",
    "GET /github/link/go",
    "POST /github/webhook",
    "PATCH /me",
    "GET /me/mcp-tokens",
    "POST /me/mcp-tokens",
    "POST /me/mcp-tokens/{id}/rotate",
    "DELETE /me/mcp-tokens/{id}",
    "GET /me/oauth-grants",
    "DELETE /me/oauth-grants/{id}",
    "GET ~/draft-links",
    "DELETE /draft-links/{id}",
    "POST /draft-links/accept",
    "POST /draft-links/join",
    "POST /draft-links/leave",
];

/// The table the usage metrics are counted by, whole. The paths are compared
/// with the spelling of the router too, which is what a request is matched
/// under.
#[test]
fn every_operation_has_a_decision() {
    let spelled = |op: &str| op.replace('~', "/domains/{domain}");
    let decision = |op: &str| {
        let (method, path) = op.split_once(' ').unwrap();
        // The router marks a path that goes on over slashes.
        let route = path
            .replace("{permalink}", "{*permalink}")
            .replace("{path}", "{*path}");
        let method: axum::http::Method = method.parse().unwrap();
        (action_of(&method, &route), route)
    };
    let router = include_str!("../../../rest/src/lib.rs");
    let mut decided = std::collections::BTreeSet::new();
    for (action, only_when_opened, ops) in COUNTED {
        for op in *ops {
            let op = spelled(op);
            let (counted, route) = decision(&op);
            let expected = Counted {
                action: *action,
                only_when_opened: *only_when_opened,
            };
            assert_eq!(counted, Some(expected), "{op}");
            assert!(router.contains(&format!("\"{route}\"")), "{route}");
            assert!(decided.insert(op.clone()), "{op} is named twice");
        }
    }
    for op in NOT_COUNTED {
        let op = spelled(op);
        assert_eq!(decision(&op).0, None, "{op}");
        assert!(decided.insert(op.clone()), "{op} is named twice");
    }
    let mounted: std::collections::BTreeSet<String> = crate::support::MOUNTED_OPERATIONS
        .iter()
        .map(|op| op.replacen("/api/v1", "", 1))
        .collect();
    assert_eq!(mounted, decided);
}

/// An engine with an accounts store of one editor and one viewer, served, and
/// what they did.
async fn serve_people(
    opts: AuthOptions,
) -> (
    tempfile::TempDir,
    std::net::SocketAddr,
    Arc<Engine>,
    Arc<AuthStore>,
) {
    let (tmp, engine) = build_engine_with(opts, &[]).await;
    let auth = AuthStore::open(&tmp.path().join("web-auth.db")).await;
    let auth = Arc::new(auth.unwrap());
    for (name, role) in [("eddy", Role::Editor), ("vera", Role::Viewer)] {
        auth.add_user(name, name, None, role, "s3cret-s3cret")
            .await
            .unwrap();
    }
    let addr = serve_test_router(engine.clone(), auth.clone());
    (tmp, addr, engine, auth)
}

/// A person's session, to send requests with or without the header that says
/// that they opened the page.
struct Tab {
    addr: std::net::SocketAddr,
    token: String,
    csrf: String,
}

impl Tab {
    async fn of(addr: std::net::SocketAddr, name: &str) -> Tab {
        let (token, csrf) = login(addr, name, "s3cret-s3cret").await;
        Tab { addr, token, csrf }
    }

    async fn get(&self, path: &str, opened: Option<&str>) -> u16 {
        let get = reqwest::Method::GET;
        let mut request = as_session(self.addr, get, path, &self.token, &self.csrf);
        if let Some(value) = opened {
            request = request.header("X-Crystalline-Opened", value);
        }
        request.send().await.unwrap().status().as_u16()
    }

    async fn create(&self, title: &str) -> u16 {
        let path = "/api/v1/domains/eng/engrams";
        let post = reqwest::Method::POST;
        let body = serde_json::json!({ "title": title, "content": "A line." });
        let request = as_session(self.addr, post, path, &self.token, &self.csrf);
        let response = request.json(&body).send().await.unwrap();
        response.status().as_u16()
    }
}

const ALPHA_PATH: &str = "/api/v1/domains/eng/engrams/alpha";

/// Only what a person opened or changed counts: a read without the header is
/// a tab that refreshes itself, and a miss or a refusal is nothing.
#[tokio::test]
async fn usage_counts_what_a_person_does_on_the_web() {
    let (_tmp, addr, engine, auth) = serve_people(AuthOptions::default()).await;
    let counted = crate::support::CountedUse::start(&engine, &auth);
    let (eddy, vera) = (Tab::of(addr, "eddy").await, Tab::of(addr, "vera").await);

    assert_eq!(eddy.get(ALPHA_PATH, None).await, 200);
    assert_eq!(eddy.get(ALPHA_PATH, Some("0")).await, 200);
    let missing = "/api/v1/domains/eng/engrams/no-such-engram";
    assert_eq!(eddy.get(missing, Some("1")).await, 404);
    assert_eq!(vera.create("Refused").await, 403);
    // The header says nothing where a screen loads by itself.
    let tree = "/api/v1/domains/eng/tree";
    assert_eq!(eddy.get(tree, Some("1")).await, 200);
    let search = "/api/v1/search?q=rule&search_type=text";
    assert_eq!(eddy.get(search, None).await, 200);

    assert_eq!(eddy.get(ALPHA_PATH, Some("1")).await, 200);
    assert_eq!(vera.get(search, Some("1")).await, 200);
    assert_eq!(eddy.create("Accepted").await, 201);

    assert_eq!(
        counted.actions().await,
        ["read web", "search web", "write web"]
    );
}

/// Somebody without an account is no person who can be counted.
#[tokio::test]
async fn usage_leaves_out_an_anonymous_reader() {
    let opts = AuthOptions {
        anonymous: true,
        ..AuthOptions::default()
    };
    let (_tmp, addr, engine, auth) = serve_people(opts).await;
    let counted = crate::support::CountedUse::start(&engine, &auth);
    let request = client()
        .get(format!("http://{addr}{ALPHA_PATH}"))
        .header("X-Crystalline-Opened", "1");
    assert_eq!(request.send().await.unwrap().status(), 200);
    let eddy = Tab::of(addr, "eddy").await;
    assert_eq!(eddy.create("Accepted").await, 201);
    assert_eq!(counted.actions().await, ["write web"]);
}

/// With the usage metrics off the header does nothing and no row is written,
/// also while the other metrics are on.
#[tokio::test]
async fn usage_off_counts_nothing() {
    let (_tmp, addr, _engine, auth) = serve_people(AuthOptions::default()).await;
    let recording = record_all(Metrics { domains: false });
    let eddy = Tab::of(addr, "eddy").await;
    assert_eq!(eddy.get(ALPHA_PATH, Some("1")).await, 200);
    assert_eq!(eddy.create("Accepted").await, 201);
    assert!(!recording.points("http.server.request.duration").is_empty());
    assert_eq!(recording.points("crystalline.users.actions"), []);
    assert_eq!(auth.account_uses(0).await.unwrap(), []);
}
