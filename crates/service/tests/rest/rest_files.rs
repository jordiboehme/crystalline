//! Endpoint tests for the attachment file routes: the bytes surface at
//! `/api/v1/domains/{domain}/files/{*path}` and the metadata listing at
//! `/api/v1/domains/{domain}/attachments`.
//!
//! Driven over a live listener through the production router construction, like
//! the rest of the REST suite, so the mount point and the shared auth layers are
//! exercised rather than a hand-built sub-router.
//!
//! Two things this file is deliberately literal about. The security headers on a
//! read are asserted as exact strings rather than as "present": a served
//! attachment is the one place this API hands a browser bytes somebody uploaded,
//! and `nosniff` plus a `default-src 'none'; sandbox` policy is what keeps an
//! uploaded SVG from executing in the instance's origin. And the auth matrix is
//! walked per route rather than assumed from the router, because a wildcard route
//! is exactly the shape that gets registered below a guard by accident.
//!
//! Every fixture holds a [`crate::support::ScratchStateDir`]: an attachment write marks
//! its domain pending in the maintenance state file, which lives under the state
//! directory, so a run must never reach the developer's own.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use crystalline_core::config::{
    AuthConfig, DomainEntry, GlobalConfig, ResponseFormat, ReviewMode, ServiceConfig,
};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::Engine;
use crystalline_service::daemon::http_router;
use crystalline_service::rest::{AuthStore, Role};

const ALPHA: &str = "---\ntype: engram\ntitle: Alpha\npermalink: alpha\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Alpha\n\nA rule about alpha.\n";

/// A PNG stand-in: the bytes never have to decode, only to round-trip, so this
/// is a short binary blob with a NUL in it - which is what would break a
/// text-shaped path through the surface.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00binary\x00bytes";

/// A PDF stand-in, for the second inline mime.
const PDF: &[u8] = b"%PDF-1.7\n\x00trailer\n";

/// A slide deck stand-in: the mime that must arrive as a download.
const PPTX: &[u8] = b"PK\x03\x04\x00deck";

/// What a file-routes test server varies.
#[derive(Default)]
struct Options {
    /// `auth.anonymous`: serve a request that carries no identity.
    anonymous: bool,
    /// `service.read_only`: refuse every mutation.
    read_only: bool,
    /// Serve a second file domain `rev` that reviews changes before they land,
    /// carrying one reviewed attachment of its own.
    review: bool,
}

struct Fixture {
    addr: std::net::SocketAddr,
    /// The temp directory the `eng` domain lives under, for a test asserting
    /// that an upload landed as a real file.
    root: std::path::PathBuf,
    /// Where this engine keeps its overlays, so a test can say that a draft
    /// file landed in its uploader's own folder and nowhere near the domain's.
    state: std::path::PathBuf,
    /// Held for the test's duration: an attachment write marks its domain
    /// pending in the maintenance state file, and this redirects the state
    /// directory into a scratch home so nothing here reaches the developer's.
    _state: crate::support::ScratchStateDir,
    _tmp: tempfile::TempDir,
}

/// Write `name`'s MANIFEST into `dir`, the routing file every domain needs.
fn write_manifest(dir: &std::path::Path, name: &str) {
    std::fs::write(
        dir.join("MANIFEST.md"),
        format!(
            "---\ntype: manifest\ntitle: {name}\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# {name}\n\n## Scope\n\n- Everything about {name}\n\n## When to Use\n\n- Route here for {name} questions\n"
        ),
    )
    .unwrap();
}

/// Serve the production router over a file domain `eng` that already carries one
/// attachment on disk, plus a virtual domain `scratch` that carries none.
///
/// The planted `assets/shot.png` is what lets the read rows of the auth matrix
/// and the read-only fixture assert anything at all: neither may write, so an
/// attachment that was only ever uploaded through this API would leave them with
/// nothing to fetch.
async fn serve(opts: Options) -> Fixture {
    let scratch = crate::support::ScratchStateDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig {
        domains_root: Some(root.join("domains-root")),
        auth: Some(AuthConfig {
            trusted_header: None,
            proxy_headers: None,
            anonymous: Some(opts.anonymous),
            mcp: None,
            oauth: None,
            max_users: None,
            oidc: None,
            login: None,
            invites: None,
        }),
        ..GlobalConfig::default()
    };

    let dir = root.join("eng");
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    write_manifest(&dir, "eng");
    std::fs::write(dir.join("alpha.md"), ALPHA).unwrap();
    std::fs::write(dir.join("assets/shot.png"), PNG).unwrap();
    cfg.domains
        .insert("eng".to_string(), DomainEntry::file(dir));
    cfg.domains
        .insert("scratch".to_string(), DomainEntry::virtual_domain());
    if opts.review {
        let rev = root.join("rev");
        std::fs::create_dir_all(rev.join("assets")).unwrap();
        write_manifest(&rev, "rev");
        std::fs::write(rev.join("assets/shot.png"), PNG).unwrap();
        let mut entry = DomainEntry::file(rev);
        entry.review = Some(ReviewMode::Overlay);
        cfg.domains.insert("rev".to_string(), entry);
    }
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        read_only: Some(opts.read_only),
        ..ServiceConfig::default()
    });

    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    // `service.read_only` is resolved by the daemon rather than by the engine's
    // constructor, so the fixture applies it the way `serve` does.
    let state = root.join("state");
    let engine = Arc::new(
        Engine::new(
            Arc::new(StoreLock::new(store)),
            cfg,
            None,
            Some(config_path),
        )
        .with_read_only(opts.read_only)
        .with_state_dir(state.clone()),
    );
    engine.sync(None).await.unwrap();

    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("root", "Root", None, Role::Admin, "rootpw")
        .await
        .unwrap();
    auth.add_user("eddy", "Eddy", None, Role::Editor, "eddypw")
        .await
        .unwrap();
    // A second admin, because the archive routes are admin only and the one
    // thing worth asking there is what two different accounts are told about
    // one path.
    auth.add_user("ada", "Ada", None, Role::Admin, "adapw")
        .await
        .unwrap();
    auth.add_user("vera", "Vera", None, Role::Viewer, "verapw")
        .await
        .unwrap();

    let router = http_router(
        engine,
        Arc::new(AtomicUsize::new(0)),
        &[],
        auth.clone(),
        None,
    )
    .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    Fixture {
        addr,
        root: tmp.path().to_path_buf(),
        state,
        _state: scratch,
        _tmp: tmp,
    }
}

/// A client with proxy discovery disabled: the target is loopback, where a
/// system proxy must never be consulted anyway.
fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// Log in, returning (session cookie value, csrf token).
async fn login(addr: std::net::SocketAddr, name: &str, password: &str) -> (String, String) {
    let resp = client()
        .post(format!("http://{addr}/api/v1/auth/login"))
        .json(&serde_json::json!({"name": name, "password": password}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "login as {name} must succeed");
    let cookie = resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("fluid_session="))
        .and_then(|v| v.split(';').next())
        .and_then(|v| v.strip_prefix("fluid_session="))
        .unwrap()
        .to_string();
    let body: serde_json::Value = resp.json().await.unwrap();
    (cookie, body["csrf"].as_str().unwrap().to_string())
}

/// A request carrying a session and its token, the browser shape.
fn as_session(
    addr: std::net::SocketAddr,
    method: reqwest::Method,
    path: &str,
    session: &(String, String),
) -> reqwest::RequestBuilder {
    client()
        .request(method, format!("http://{addr}{path}"))
        .header("cookie", format!("fluid_session={}", session.0))
        .header("x-csrf-token", &session.1)
}

/// Upload `bytes` to `path`, returning the response.
async fn put(
    addr: std::net::SocketAddr,
    session: &(String, String),
    path: &str,
    bytes: &'static [u8],
) -> reqwest::Response {
    as_session(addr, reqwest::Method::PUT, path, session)
        .body(bytes)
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

/// The upload lands, the read hands the bytes back, and every security header a
/// browser needs is on the answer exactly as spelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_round_trips_with_the_security_headers() {
    let fx = serve(Options::default()).await;
    let editor = login(fx.addr, "eddy", "eddypw").await;

    let resp = put(
        fx.addr,
        &editor,
        "/api/v1/domains/eng/files/assets/deep/diagram.png",
        PNG,
    )
    .await;
    assert_eq!(resp.status(), 200, "an editor uploads an attachment");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["path"], "assets/deep/diagram.png");
    assert_eq!(body["mime"], "image/png");
    assert_eq!(body["size"], PNG.len());
    assert_eq!(body["sha256"], crate::support::sha256_hex(PNG));

    // The bytes really landed under the domain root, in a subfolder the upload
    // created.
    assert_eq!(
        std::fs::read(fx.root.join("eng/assets/deep/diagram.png")).unwrap(),
        PNG
    );

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/eng/files/assets/deep/diagram.png",
        &editor,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(header(&resp, "content-type"), "image/png");
    assert_eq!(
        header(&resp, "etag"),
        format!("\"{}\"", crate::support::sha256_hex(PNG)),
        "the ETag is the strong quoted sha256 of the bytes served"
    );
    assert_eq!(header(&resp, "x-content-type-options"), "nosniff");
    assert_eq!(
        header(&resp, "content-security-policy"),
        "default-src 'none'; sandbox"
    );
    assert_eq!(header(&resp, "content-disposition"), "inline");
    assert_eq!(
        header(&resp, "cache-control"),
        "no-cache",
        "the ETag is this response's whole freshness story, so a cache has to \
         come back and ask rather than guess a lifetime for it"
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), PNG);
}

/// A cached client that offers the ETag it holds is told the bytes have not
/// changed, and is sent none of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_matching_if_none_match_is_answered_304_with_no_body() {
    let fx = serve(Options::default()).await;
    let viewer = login(fx.addr, "vera", "verapw").await;
    let etag = format!("\"{}\"", crate::support::sha256_hex(PNG));

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/eng/files/assets/shot.png",
        &viewer,
    )
    .header("if-none-match", &etag)
    .send()
    .await
    .unwrap();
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

    // A stale token is not a match, so the bytes come back in full.
    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/eng/files/assets/shot.png",
        &viewer,
    )
    .header("if-none-match", "\"0000000000\"")
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), PNG);
}

/// What a browser does with the bytes follows the mime and nothing else: images,
/// PDFs and text render in place, the office formats download under their own
/// filename.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_disposition_follows_the_mime() {
    let fx = serve(Options::default()).await;
    let editor = login(fx.addr, "eddy", "eddypw").await;

    for (path, bytes, mime, disposition) in [
        ("assets/shot.png", PNG, "image/png", "inline".to_string()),
        (
            "assets/deck.pdf",
            PDF,
            "application/pdf",
            "inline".to_string(),
        ),
        (
            "assets/data.json",
            b"{\"a\":1}" as &'static [u8],
            "application/json",
            "inline".to_string(),
        ),
        (
            "assets/talks/deck.pptx",
            PPTX,
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "attachment; filename=\"deck.pptx\"".to_string(),
        ),
    ] {
        let url = format!("/api/v1/domains/eng/files/{path}");
        let resp = put(fx.addr, &editor, &url, bytes).await;
        assert_eq!(resp.status(), 200, "uploading {path}");
        let resp = as_session(fx.addr, reqwest::Method::GET, &url, &editor)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "reading {path}");
        assert_eq!(header(&resp, "content-type"), mime, "the mime of {path}");
        assert_eq!(
            header(&resp, "content-disposition"),
            disposition,
            "the disposition of {path}"
        );
        assert_eq!(resp.bytes().await.unwrap().as_ref(), bytes);
    }
}

/// A path the rules refuse never reaches storage, on either verb, and the answer
/// says which rule refused it.
///
/// The traversal case rides percent-encoded separators on purpose: a URL parser
/// resolves a literal `..` segment away before the request is even sent, so
/// `assets%2F..%2Fx.png` is the only spelling that puts the string a hostile
/// client would send in front of the handler.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_path_is_a_400_on_every_verb() {
    let fx = serve(Options::default()).await;
    let editor = login(fx.addr, "eddy", "eddypw").await;

    for (path, reason) in [
        ("assets%2F..%2Fx.png", "`.` or `..`"),
        ("assets/x.exe", "allowlisted file extension"),
        ("notes/x.png", "must start with `assets/`"),
    ] {
        let url = format!("/api/v1/domains/eng/files/{path}");

        let resp = put(fx.addr, &editor, &url, PNG).await;
        assert_eq!(resp.status(), 400, "PUT {path}");
        assert_eq!(resp.headers()["content-type"], "application/problem+json");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(
            body["detail"].as_str().unwrap().contains(reason),
            "the refusal names the rule ({reason}): {body}"
        );

        let resp = as_session(fx.addr, reqwest::Method::GET, &url, &editor)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "GET {path}");

        let resp = as_session(fx.addr, reqwest::Method::DELETE, &url, &editor)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "DELETE {path}");
    }

    // Nothing escaped: the domain root holds only the file the fixture planted.
    let listed: Vec<_> = std::fs::read_dir(fx.root.join("eng/assets"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(listed, vec!["shot.png".to_string()]);
    assert!(!fx.root.join("eng/x.png").exists(), "nothing climbed out");
}

/// A well-formed path nobody stored anything at is a 404, not a 400: the
/// difference is what tells a client whether to fix the request or to stop
/// asking.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_absent_attachment_is_a_404() {
    let fx = serve(Options::default()).await;
    let editor = login(fx.addr, "eddy", "eddypw").await;

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/eng/files/assets/nothing-here.png",
        &editor,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 404);
    assert_eq!(resp.headers()["content-type"], "application/problem+json");

    let resp = as_session(
        fx.addr,
        reqwest::Method::DELETE,
        "/api/v1/domains/eng/files/assets/nothing-here.png",
        &editor,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 404, "deleting what is not there is a miss");

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/nosuch/files/assets/shot.png",
        &editor,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 404, "an unregistered domain is a miss too");
}

/// A delete takes the file and the row with it: the read that follows is a miss
/// and the listing no longer carries it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_removes_the_bytes_and_the_row() {
    let fx = serve(Options::default()).await;
    let editor = login(fx.addr, "eddy", "eddypw").await;

    let resp = as_session(
        fx.addr,
        reqwest::Method::DELETE,
        "/api/v1/domains/eng/files/assets/shot.png",
        &editor,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 204);
    assert!(
        resp.bytes().await.unwrap().is_empty(),
        "204 carries nothing"
    );
    assert!(!fx.root.join("eng/assets/shot.png").exists());

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/eng/files/assets/shot.png",
        &editor,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 404);

    let listing = attachments(fx.addr, &editor, "eng").await;
    assert!(
        listing.as_array().unwrap().is_empty(),
        "the listing forgot it too: {listing}"
    );
}

/// The listing: every attachment the domain carries, ordered by path, with the
/// metadata a page renders a file row from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_listing_is_complete_and_ordered() {
    let fx = serve(Options::default()).await;
    let editor = login(fx.addr, "eddy", "eddypw").await;

    // Uploaded out of order, so the ordering is the route's rather than the
    // insertion sequence's.
    for path in [
        "assets/zulu.png",
        "assets/alpha/deck.pptx",
        "assets/mike.pdf",
    ] {
        let resp = put(
            fx.addr,
            &editor,
            &format!("/api/v1/domains/eng/files/{path}"),
            PNG,
        )
        .await;
        assert_eq!(resp.status(), 200, "uploading {path}");
    }

    let listing = attachments(fx.addr, &editor, "eng").await;
    let paths: Vec<&str> = listing
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec![
            "assets/alpha/deck.pptx",
            "assets/mike.pdf",
            "assets/shot.png",
            "assets/zulu.png",
        ],
        "sorted by path, and the file the fixture planted on disk is in it: \
         {listing}"
    );

    let row = &listing.as_array().unwrap()[2];
    assert_eq!(row["mime"], "image/png");
    assert_eq!(row["size"], PNG.len());
    assert_eq!(row["sha256"], crate::support::sha256_hex(PNG));
    assert!(
        !row["modified"].as_str().unwrap().is_empty(),
        "every row carries its modification instant: {row}"
    );

    // A domain that carries nothing answers with an empty list rather than a
    // miss.
    let empty = attachments(fx.addr, &editor, "scratch").await;
    assert!(empty.as_array().unwrap().is_empty(), "{empty}");
}

/// An empty listing and an absent domain are two different answers: a
/// registered domain holding nothing is `200` with no rows (asserted above),
/// and a domain nobody registered is a miss.
///
/// Asserted on the listing route in its own right rather than inferred from the
/// bytes route's unknown-domain case: the two reach `domain_source` through
/// different engine verbs, and a client that branched on the difference would
/// have nothing pinning it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listing_an_unregistered_domain_is_a_404() {
    let fx = serve(Options::default()).await;
    let editor = login(fx.addr, "eddy", "eddypw").await;

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/nosuch/attachments",
        &editor,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 404);
    assert_eq!(resp.headers()["content-type"], "application/problem+json");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], 404);
    assert!(
        body["detail"].as_str().unwrap().contains("nosuch"),
        "the refusal names the domain that is not there: {body}"
    );
}

/// The listing of one domain, asserting the 200 on the way through.
async fn attachments(
    addr: std::net::SocketAddr,
    session: &(String, String),
    domain: &str,
) -> serde_json::Value {
    let resp = as_session(
        addr,
        reqwest::Method::GET,
        &format!("/api/v1/domains/{domain}/attachments"),
        session,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200, "GET the {domain} attachments");
    let body: serde_json::Value = resp.json().await.unwrap();
    body["attachments"].clone()
}

/// A virtual domain has no filesystem, and the surface above the seam does not
/// care: the same upload and the same read carry the same bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_virtual_domain_round_trips_the_bytes() {
    let fx = serve(Options::default()).await;
    let editor = login(fx.addr, "eddy", "eddypw").await;

    let resp = put(
        fx.addr,
        &editor,
        "/api/v1/domains/scratch/files/assets/deck.pptx",
        PPTX,
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["sha256"], crate::support::sha256_hex(PPTX));

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/scratch/files/assets/deck.pptx",
        &editor,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        header(&resp, "content-type"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation"
    );
    assert_eq!(
        header(&resp, "content-disposition"),
        "attachment; filename=\"deck.pptx\""
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), PPTX);

    let listing = attachments(fx.addr, &editor, "scratch").await;
    assert_eq!(listing.as_array().unwrap().len(), 1, "{listing}");
    assert_eq!(listing[0]["path"], "assets/deck.pptx");
}

/// The auth matrix over all four routes: reads need a viewer, writes need an
/// editor and a CSRF token, and nothing at all is served to a caller with no
/// identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_auth_matrix_holds_on_the_file_routes() {
    let fx = serve(Options::default()).await;
    let viewer = login(fx.addr, "vera", "verapw").await;
    let editor = login(fx.addr, "eddy", "eddypw").await;
    let file = "/api/v1/domains/eng/files/assets/shot.png";
    let listing = "/api/v1/domains/eng/attachments";

    // No identity: 401 ahead of routing, on reads and writes alike.
    for (method, path) in [
        (reqwest::Method::GET, file),
        (reqwest::Method::PUT, file),
        (reqwest::Method::DELETE, file),
        (reqwest::Method::GET, listing),
    ] {
        let resp = client()
            .request(method.clone(), format!("http://{}{path}", fx.addr))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "{method} {path} with no identity");
    }

    // A viewer reads both routes and writes neither.
    for path in [file, listing] {
        let resp = as_session(fx.addr, reqwest::Method::GET, path, &viewer)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "a viewer reads {path}");
    }
    let resp = as_session(fx.addr, reqwest::Method::PUT, file, &viewer)
        .body(PNG)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "a viewer never uploads");
    let resp = as_session(fx.addr, reqwest::Method::DELETE, file, &viewer)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "a viewer never deletes");

    // An editor without its CSRF token is refused before any handler logic, and
    // so is one echoing the wrong token.
    for token in [None, Some("wrong")] {
        for method in [reqwest::Method::PUT, reqwest::Method::DELETE] {
            let mut req = client()
                .request(method.clone(), format!("http://{}{file}", fx.addr))
                .header("cookie", format!("fluid_session={}", editor.0))
                .body(PNG);
            if let Some(token) = token {
                req = req.header("x-csrf-token", token);
            }
            assert_eq!(
                req.send().await.unwrap().status(),
                403,
                "{method} with csrf {token:?}"
            );
        }
    }

    // And the editor, with the token, is served.
    let resp = put(fx.addr, &editor, file, PNG).await;
    assert_eq!(resp.status(), 200, "an editor uploads");
    let resp = as_session(fx.addr, reqwest::Method::DELETE, file, &editor)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204, "and deletes");

    // An anonymous instance serves the reads to a caller who carries nothing and
    // still refuses the writes: an anonymous identity can never write.
    let anon = serve(Options {
        anonymous: true,
        ..Options::default()
    })
    .await;
    for path in [file, listing] {
        let resp = client()
            .get(format!("http://{}{path}", anon.addr))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "the anonymous viewer reads {path}");
    }
    for method in [reqwest::Method::PUT, reqwest::Method::DELETE] {
        let resp = client()
            .request(method.clone(), format!("http://{}{file}", anon.addr))
            .body(PNG)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            401,
            "{method} as the anonymous viewer: told to log in, never served"
        );
    }
}

/// A read-only instance still serves the bytes it holds - that is what a mirror
/// is for - and refuses every change to them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_instance_serves_reads_and_refuses_writes() {
    let fx = serve(Options {
        read_only: true,
        ..Options::default()
    })
    .await;
    let admin = login(fx.addr, "root", "rootpw").await;
    let file = "/api/v1/domains/eng/files/assets/shot.png";

    let resp = as_session(fx.addr, reqwest::Method::GET, file, &admin)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), PNG);

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/eng/attachments",
        &admin,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);

    let resp = put(fx.addr, &admin, file, PNG).await;
    assert_eq!(resp.status(), 403, "read-only refuses the strongest caller");
    let resp = as_session(fx.addr, reqwest::Method::DELETE, file, &admin)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    assert!(
        fx.root.join("eng/assets/shot.png").exists(),
        "and the bytes are still there"
    );
}

/// **An upload into a domain that reviews changes is that account's draft.**
///
/// The one route a person adds a file through, on the one kind of domain where
/// adding a file is not the same as giving it to the team: the answer says
/// `draft`, the bytes come back to the account that sent them and to nobody
/// else, and a deletion hides the reviewed file from its deleter alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_into_a_reviewing_domain_answers_draft_true_and_serves_it_to_its_uploader_only() {
    let fx = serve(Options {
        review: true,
        ..Options::default()
    })
    .await;
    let eddy = login(fx.addr, "eddy", "eddypw").await;
    let root = login(fx.addr, "root", "rootpw").await;

    let resp = put(
        fx.addr,
        &eddy,
        "/api/v1/domains/rev/files/assets/plan.png",
        PDF,
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["draft"], serde_json::json!(true));
    assert_eq!(body["path"], serde_json::json!("assets/plan.png"));
    assert!(
        !fx.root.join("rev/assets/plan.png").exists(),
        "the folder the team reviewed never saw it"
    );
    assert!(
        fx.state
            .join("overlays/rev/eddy/files/assets/plan.png")
            .is_file(),
        "it stands in eddy's own files overlay"
    );

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/rev/files/assets/plan.png",
        &eddy,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        header(&resp, "etag"),
        format!("\"{}\"", body["sha256"].as_str().unwrap()),
        "the validator is the checksum the upload answered"
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), PDF);

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/rev/files/assets/plan.png",
        &root,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(
        resp.status(),
        404,
        "another account is told there is nothing"
    );

    // A path the attachment rules refuse is still a 400 naming the rule on
    // this branch, not the 500 an unmapped engine error would give.
    let resp = put(
        fx.addr,
        &eddy,
        "/api/v1/domains/rev/files/notes/plan.png",
        PNG,
    )
    .await;
    assert_eq!(
        resp.status(),
        400,
        "a malformed path is the caller's to correct, in review mode too"
    );

    // The listing differs by session, which is the same statement said about
    // the metadata surface rather than the bytes.
    for (session, expected) in [
        (&eddy, vec!["assets/plan.png", "assets/shot.png"]),
        (&root, vec!["assets/shot.png"]),
    ] {
        let listed: serde_json::Value = as_session(
            fx.addr,
            reqwest::Method::GET,
            "/api/v1/domains/rev/attachments",
            session,
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        let paths: Vec<&str> = listed["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, expected);
    }

    // And a delete of the REVIEWED file: 204, absent for its deleter, exactly
    // where it was for everybody else.
    let resp = as_session(
        fx.addr,
        reqwest::Method::DELETE,
        "/api/v1/domains/rev/files/assets/shot.png",
        &eddy,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 204);
    assert!(fx.root.join("rev/assets/shot.png").is_file());
    for (session, expected) in [(&eddy, 404), (&root, 200)] {
        let resp = as_session(
            fx.addr,
            reqwest::Method::GET,
            "/api/v1/domains/rev/files/assets/shot.png",
            session,
        )
        .send()
        .await
        .unwrap();
        assert_eq!(resp.status(), expected);
    }
}

/// **A domain that takes changes directly answers exactly what it answered
/// before the overlay existed**: four keys, no `draft`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_into_a_direct_domain_carries_no_draft_key() {
    let fx = serve(Options::default()).await;
    let eddy = login(fx.addr, "eddy", "eddypw").await;

    let resp = put(
        fx.addr,
        &eddy,
        "/api/v1/domains/eng/files/assets/new.png",
        PNG,
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let mut keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        vec!["mime", "path", "sha256", "size"],
        "no `draft` key on a direct domain's upload: {body}"
    );
}

/// **The validator on a draft file describes exactly the bytes that went out.**
///
/// A strong `ETag` is a promise about the body it rides with, and a client that
/// caches on it will serve those bytes again without asking. The reviewed arm
/// hashes the bytes it just read and says so in its own doc; the overlay arm
/// has to make the same promise, so the checksum is compared against an
/// independent derivation - the same bytes uploaded to a domain that takes
/// changes directly, whose receipt hashes them through the base path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_files_etag_describes_exactly_the_bytes_it_served() {
    let fx = serve(Options {
        review: true,
        ..Options::default()
    })
    .await;
    let eddy = login(fx.addr, "eddy", "eddypw").await;

    // The same bytes through the base path, for the checksum they really have.
    let direct = put(
        fx.addr,
        &eddy,
        "/api/v1/domains/eng/files/assets/twin.pptx",
        PPTX,
    )
    .await;
    assert_eq!(direct.status(), 200);
    let direct: serde_json::Value = direct.json().await.unwrap();
    let sha = direct["sha256"].as_str().unwrap().to_string();
    assert!(direct.get("draft").is_none(), "the twin is not a draft");

    let resp = put(
        fx.addr,
        &eddy,
        "/api/v1/domains/rev/files/assets/twin.pptx",
        PPTX,
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["draft"], serde_json::json!(true));
    assert_eq!(
        body["sha256"].as_str(),
        Some(sha.as_str()),
        "an upload's receipt hashes the same bytes the same way on both kinds of domain"
    );

    let resp = as_session(
        fx.addr,
        reqwest::Method::GET,
        "/api/v1/domains/rev/files/assets/twin.pptx",
        &eddy,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    let etag = header(&resp, "etag");
    let served = resp.bytes().await.unwrap();
    assert_eq!(served.as_ref(), PPTX, "the bytes are the ones that went up");
    assert_eq!(
        etag,
        format!("\"{sha}\""),
        "and the validator is the checksum of exactly those bytes"
    );
}

/// Build a zip in memory, for the archive preview below.
fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        for (name, bytes) in entries {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }
    cursor.into_inner()
}

/// **An import preview compares an archive against what the person running it
/// sees, their own draft files included.**
///
/// The collision screen is the archive's one attachment question, and in review
/// mode the answer differs by account: a file root has drafted is already there
/// for root, and is not there at all for ada. Saying otherwise in either
/// direction would have an importer replace bytes they cannot see, or be told a
/// path is free that their own next read would answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archive_preview_reports_a_collision_on_the_importers_own_draft_file_alone() {
    let fx = serve(Options {
        review: true,
        ..Options::default()
    })
    .await;
    let root = login(fx.addr, "root", "rootpw").await;
    let ada = login(fx.addr, "ada", "adapw").await;

    let resp = put(
        fx.addr,
        &root,
        "/api/v1/domains/rev/files/assets/mine.png",
        PNG,
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["draft"], serde_json::json!(true));

    let archive = zip_of(&[("assets/mine.png", PDF), ("assets/shot.png", PDF)]);
    for (session, who, mine) in [(&root, "root", "collides"), (&ada, "ada", "new")] {
        let resp = as_session(
            fx.addr,
            reqwest::Method::POST,
            "/api/v1/domains/rev/archive/preview",
            session,
        )
        .header("content-type", "application/zip")
        .body(archive.clone())
        .send()
        .await
        .unwrap();
        assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
        let report: serde_json::Value = resp.json().await.unwrap();
        let status = |path: &str| -> String {
            report["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["path"] == path)
                .unwrap_or_else(|| panic!("no entry for {path}: {report}"))["status"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(
            status("assets/mine.png"),
            mine,
            "the draft file is root's own and nobody else's, for {who}"
        );
        assert_eq!(
            status("assets/shot.png"),
            "collides",
            "and the file the team reviewed collides for both, for {who}"
        );
    }
}

/// Upload `bytes` to `path` with `If-None-Match` set to `value`.
async fn put_if_none_match(
    addr: std::net::SocketAddr,
    session: &(String, String),
    path: &str,
    bytes: &'static [u8],
    value: &str,
) -> reqwest::Response {
    as_session(addr, reqwest::Method::PUT, path, session)
        .header("if-none-match", value)
        .body(bytes)
        .send()
        .await
        .unwrap()
}

/// What a create-only refusal says about `path`.
fn exists_detail(path: &str) -> String {
    format!("'{path}' {}", crystalline_service::engine::ASSET_EXISTS)
}

/// A create-only upload of the bytes a path already holds answers 200 with
/// `unchanged: true` and writes nothing, on every kind of domain; other
/// bytes still answer 412. A retry after a timeout is safe that way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_create_only_engram_upload_of_the_same_bytes_answers_unchanged() {
    let fx = serve(Options {
        review: true,
        ..Options::default()
    })
    .await;
    let eddy = login(fx.addr, "eddy", "eddypw").await;
    for domain in ["eng", "scratch", "rev"] {
        let url = format!("/api/v1/domains/{domain}/files/assets/again.png");
        let resp = put_if_none_match(fx.addr, &eddy, &url, PNG, "*").await;
        assert_eq!(resp.status(), 200, "{url}");
        let first: serde_json::Value = resp.json().await.unwrap();
        assert!(first.get("unchanged").is_none(), "{url}: {first}");
        let resp = put_if_none_match(fx.addr, &eddy, &url, PNG, "*").await;
        assert_eq!(resp.status(), 200, "{url}");
        let again: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(again["unchanged"], true, "{url}: {again}");
        assert_eq!(again["sha256"], first["sha256"], "{url}: {again}");
        assert_eq!(again["path"], first["path"], "{url}: {again}");
        let resp = put_if_none_match(fx.addr, &eddy, &url, PDF, "*").await;
        assert_eq!(resp.status(), 412, "{url}");
    }
}

/// `If-None-Match: *` makes an engram upload create-only on every kind of
/// domain: a file domain (a file the sync saw and one only the disk holds), a
/// virtual domain, and a domain that reviews changes, where what counts is
/// what the uploader's own view shows. Without the header an upload still
/// replaces, and any other value is 422.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_create_only_engram_upload_refuses_a_path_that_holds_a_file() {
    let fx = serve(Options {
        review: true,
        ..Options::default()
    })
    .await;
    let eddy = login(fx.addr, "eddy", "eddypw").await;
    std::fs::write(fx.root.join("eng/assets/late.png"), PNG).unwrap();
    for (domain, path) in [
        ("eng", "assets/shot.png"),
        ("eng", "assets/late.png"),
        ("rev", "assets/shot.png"),
    ] {
        let url = format!("/api/v1/domains/{domain}/files/{path}");
        let resp = put_if_none_match(fx.addr, &eddy, &url, PDF, "*").await;
        assert_eq!(resp.status(), 412, "{url}");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["detail"], exists_detail(path), "{url}: {body}");
    }
    assert_eq!(
        std::fs::read(fx.root.join("eng/assets/late.png")).unwrap(),
        PNG
    );
    assert_eq!(
        std::fs::read(fx.root.join("eng/assets/shot.png")).unwrap(),
        PNG
    );

    // A new path is created, once, in each kind of domain.
    for domain in ["eng", "scratch", "rev"] {
        let url = format!("/api/v1/domains/{domain}/files/assets/new.png");
        let resp = put_if_none_match(fx.addr, &eddy, &url, PNG, "*").await;
        assert_eq!(resp.status(), 200, "{url}");
        let resp = put_if_none_match(fx.addr, &eddy, &url, PDF, "*").await;
        assert_eq!(resp.status(), 412, "{url}");
        let resp = as_session(fx.addr, reqwest::Method::GET, &url, &eddy)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.bytes().await.unwrap().as_ref(), PNG, "{url}");
    }

    // A reviewed file this account deleted is gone from its view, so a
    // create-only upload there lands in its draft.
    let resp = as_session(
        fx.addr,
        reqwest::Method::DELETE,
        "/api/v1/domains/rev/files/assets/shot.png",
        &eddy,
    )
    .send()
    .await
    .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let resp = put_if_none_match(
        fx.addr,
        &eddy,
        "/api/v1/domains/rev/files/assets/shot.png",
        PDF,
        "*",
    )
    .await;
    assert_eq!(resp.status(), 200);

    let resp = put(
        fx.addr,
        &eddy,
        "/api/v1/domains/eng/files/assets/shot.png",
        PDF,
    )
    .await;
    assert_eq!(resp.status(), 200, "no header, a replace");
    let resp = put_if_none_match(
        fx.addr,
        &eddy,
        "/api/v1/domains/eng/files/assets/other.png",
        PNG,
        "\"abc\"",
    )
    .await;
    assert_eq!(resp.status(), 422);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["detail"], "If-None-Match on an upload takes only *");
    assert!(!fx.root.join("eng/assets/other.png").exists());
}
