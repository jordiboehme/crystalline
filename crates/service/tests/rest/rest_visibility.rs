//! What a private domain looks like from the outside, over the REST API.
//!
//! One property, asserted from as many angles as the surface offers: a domain
//! a caller may not see is answered exactly as a domain nobody registered.
//! Not "forbidden", not an empty result of a different shape - the same status
//! and the same words, because the existence of a private domain is the secret
//! it keeps. Beside it, the two refusals that are NOT hidden: a member whose
//! level is too low is told their level, and only an admin may change whether
//! a domain is private at all.
//!
//! Driven through the production router (`daemon::http_router`) over a live
//! loopback listener, like `rest_mcp_tokens.rs`, so the guard, the mount point
//! and the engine's private-domain resolver are all the real ones.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use crystalline_core::config::{
    AuthConfig, DomainEntry, GitHubConfig, GlobalConfig, OriginConfig, ResponseFormat,
    ServiceConfig,
};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_remote::state::OriginState;
use crystalline_service::Engine;
use crystalline_service::daemon::http_router;

use crystalline_service::rest::{AuthStore, MemberLevel, Role};
use serde_json::json;

/// One engram's markdown, with `body` as everything below the heading.
fn engram(title: &str, permalink: &str, body: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - t\n\
         status: stable\nrecorded_at: 2026-01-01\n---\n\n# {title}\n\n{body}\n"
    )
}

/// A domain's MANIFEST, which every domain needs at its root.
fn manifest(name: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: {name}\npermalink: manifest\ntags:\n  - manifest\n\
         status: stable\nrecorded_at: 2026-01-01\n---\n\n# {name}\n\n## Scope\n\n\
         - Everything about {name}\n\n## When to Use\n\n- Route here for {name} questions\n"
    )
}

/// A client for one identity: the served address plus the session cookie and
/// CSRF token it sends.
#[derive(Clone)]
struct SessionClient {
    addr: std::net::SocketAddr,
    session: Option<(String, String)>,
}

impl SessionClient {
    fn client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut req = Self::client().request(method, format!("http://{}{path}", self.addr));
        if let Some((cookie, csrf)) = &self.session {
            req = req
                .header("cookie", format!("fluid_session={cookie}"))
                .header("x-csrf-token", csrf);
        }
        req
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        self.request(reqwest::Method::GET, path)
            .send()
            .await
            .unwrap()
    }

    /// The body of a GET, as text, with the status asserted first so a failure
    /// reports what came back rather than a parse error.
    async fn get_text(&self, path: &str, expect: u16) -> String {
        let resp = self.get(path).await;
        let status = resp.status();
        let body = resp.text().await.unwrap();
        assert_eq!(status, expect, "GET {path}: {body}");
        body
    }

    async fn get_json(&self, path: &str) -> serde_json::Value {
        serde_json::from_str(&self.get_text(path, 200).await).unwrap()
    }

    async fn post_json(&self, path: &str, body: serde_json::Value) -> reqwest::Response {
        self.request(reqwest::Method::POST, path)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn put_json(&self, path: &str, body: serde_json::Value) -> reqwest::Response {
        self.request(reqwest::Method::PUT, path)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn patch_json(&self, path: &str, body: serde_json::Value) -> reqwest::Response {
        self.request(reqwest::Method::PATCH, path)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn delete(&self, path: &str) -> reqwest::Response {
        self.request(reqwest::Method::DELETE, path)
            .send()
            .await
            .unwrap()
    }
}

/// Two file domains - `open`, shared, and `lab`, which the tests make private -
/// and the four accounts the private-domain policy has words for.
struct RestCtx {
    addr: std::net::SocketAddr,
    auth: Arc<AuthStore>,
    engine: Arc<Engine>,
    _tmp: tempfile::TempDir,
}

impl RestCtx {
    /// `open` holds `alpha`; `lab` holds `secret`, which cites `open:alpha`
    /// (so the inbound list has something to hide) and links at a target
    /// nobody wrote (so the consolidation sweep has a finding to hide).
    ///
    /// The cast: `owner` (instance editor, the account the domain is made
    /// private under), `mem` (instance EDITOR, so a membership refusal cannot
    /// be mistaken for an instance-role one), `out` (instance editor, no
    /// membership), `mgr` (instance editor, manager membership) and `boss`
    /// (instance admin).
    async fn two_domains() -> RestCtx {
        RestCtx::build(false, false, false).await
    }

    /// The same domains on an instance serving the anonymous viewer tier, so
    /// the one identity that carries no account at all can be put to the same
    /// questions the accounts are.
    async fn anonymous_instance() -> RestCtx {
        RestCtx::build(false, true, false).await
    }

    /// The same two domains, both carrying a GitHub origin, on an instance
    /// with GitHub on and `share_identity = personal` - which is what puts an
    /// instance EDITOR through the share gate, so the sync summary's own
    /// filtering is what the assertions see rather than the admin gate above
    /// it. Nothing here connects: the status read reports local state and says
    /// the connection is absent.
    async fn two_team_domains() -> RestCtx {
        RestCtx::build(true, false, false).await
    }

    /// The same two team domains with `lab` in review mode, so a write by a
    /// member joins that member's own draft rather than the folder - which is
    /// what gives the drafts route something to count.
    async fn a_reviewing_team_domain() -> RestCtx {
        RestCtx::build(true, false, true).await
    }

    /// The two domains with `lab` in review mode and no GitHub origin, so
    /// a local manager's write joins their own draft.
    async fn a_reviewing_local_domain() -> RestCtx {
        RestCtx::build(false, false, true).await
    }

    /// The two domains over an accounts store whose write-list table has the
    /// wrong shape, so every write-list read fails and nothing else does.
    async fn with_a_broken_write_list() -> RestCtx {
        RestCtx::build_with(false, false, false, true, false).await
    }

    /// The two domains on a read-only instance.
    async fn read_only_instance() -> RestCtx {
        RestCtx::build_with(false, false, false, false, true).await
    }

    async fn build(team: bool, anonymous: bool, review: bool) -> RestCtx {
        RestCtx::build_with(team, anonymous, review, false, false).await
    }

    async fn build_with(
        team: bool,
        anonymous: bool,
        review: bool,
        break_write_list: bool,
        read_only: bool,
    ) -> RestCtx {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let mut cfg = GlobalConfig {
            auth: Some(AuthConfig {
                trusted_header: None,
                proxy_headers: None,
                anonymous: Some(anonymous),
                mcp: None,
                oauth: None,
                max_users: None,
                oidc: None,
                login: None,
                invites: None,
            }),
            github: team.then(|| GitHubConfig {
                enabled: Some(true),
                share_identity: Some("personal".to_string()),
                ..GitHubConfig::default()
            }),
            ..GlobalConfig::default()
        };
        let mut layout = vec![
            (
                "open",
                vec![("Alpha", "alpha", "A rule about alpha.".to_string())],
            ),
            (
                "lab",
                vec![(
                    "Secret",
                    "secret",
                    "- cites [[open:Alpha]]\n- relates_to [[Nowhere At All]]\n\nAnd a \
                     bare [[Alpha]] besides.\n"
                        .to_string(),
                )],
            ),
        ];
        if !team {
            // A third shared domain, empty, so a cross-domain move has
            // somewhere to land that everybody may write. Left out of the team
            // fixture, whose assertions count the team domains a caller sees.
            layout.push(("spare", Vec::new()));
        }
        for (name, engrams) in layout {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("MANIFEST.md"), manifest(name)).unwrap();
            for (title, permalink, body) in engrams {
                std::fs::write(
                    dir.join(format!("{permalink}.md")),
                    engram(title, permalink, &body),
                )
                .unwrap();
            }
            let entry = if team {
                DomainEntry {
                    origin: Some(OriginConfig {
                        repo: format!("acme/{name}"),
                        path: None,
                        branch: None,
                        poll_secs: None,
                    }),
                    // Written straight into the configuration rather than
                    // turned on through the verb: what a reviewing domain
                    // reports is what these tests are about, and a fixture that
                    // had to satisfy the enabling gates would be testing those.
                    review: (review && name == "lab")
                        .then_some(crystalline_core::config::ReviewMode::Overlay),
                    ..DomainEntry::file(dir)
                }
            } else {
                DomainEntry {
                    review: (review && name == "lab")
                        .then_some(crystalline_core::config::ReviewMode::Overlay),
                    ..DomainEntry::file(dir)
                }
            };
            cfg.domains.insert(name.to_string(), entry);
        }
        cfg.service = Some(ServiceConfig {
            response_format: Some(ResponseFormat::Json),
            ..ServiceConfig::default()
        });
        let config_path = root.join("config.yaml");
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
        if team {
            // The state a first pull would have left behind. Without it a
            // status read fails on the missing file instead of reporting what
            // it knows, and nothing here downloads a repository.
            for name in ["open", "lab"] {
                OriginState::new(format!("acme/{name}"), "main")
                    .save(&root.join("origins").join(name))
                    .unwrap();
            }
        }
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Arc::new(
            Engine::new(
                Arc::new(StoreLock::new(store)),
                cfg,
                None,
                Some(config_path),
            )
            .with_read_only(read_only)
            // Pinned inside the temp directory: nothing in this suite may
            // reach the developer's own state directory or credentials.
            .with_origins_dir(root.join("origins"))
            .with_token_store_dir(root.join("tokens"))
            // The removal route sweeps the overlay journal, which is a
            // recursive delete under the state directory.
            .with_state_dir(root.join("state")),
        );
        engine.sync(None).await.unwrap();
        let auth = Arc::new(AuthStore::open(&root.join("web-auth.db")).await.unwrap());
        for (name, role) in [
            ("keeper", Role::Editor),
            ("mem", Role::Editor),
            ("out", Role::Editor),
            ("mgr", Role::Editor),
            ("boss", Role::Admin),
        ] {
            auth.add_user(name, name, None, role, "s3cret")
                .await
                .unwrap();
        }
        let auth = if break_write_list {
            // No store holds the file while the table is replaced.
            drop(auth);
            break_the_write_list_table(&root.join("web-auth.db")).await;
            Arc::new(AuthStore::open(&root.join("web-auth.db")).await.unwrap())
        } else {
            auth
        };
        let addr = serve(engine.clone(), auth.clone());
        RestCtx {
            addr,
            auth,
            engine,
            _tmp: tmp,
        }
    }

    /// Close a domain, under `owner`. Straight into the accounts store rather
    /// than through the route that does it: the route is admin-only and is
    /// itself under test below, and a fixture that had to satisfy the gate it
    /// is setting up for would be testing itself.
    async fn make_private(&self, domain: &str, owner: &str) {
        self.auth
            .set_domain_visibility(domain, true, owner)
            .await
            .unwrap();
    }

    /// One more account, with the instance role `role`, for the tests that
    /// need an instance viewer.
    async fn add_account(&self, name: &str, role: Role) {
        self.auth
            .add_user(name, name, None, role, "s3cret")
            .await
            .unwrap();
    }

    async fn add_member(&self, domain: &str, account: &str, level: MemberLevel) {
        self.auth
            .upsert_domain_member(domain, account, level, None, "keeper")
            .await
            .unwrap();
    }

    /// The anonymous viewer: no cookie, no CSRF token, no account.
    fn as_anonymous(&self) -> SessionClient {
        SessionClient {
            addr: self.addr,
            session: None,
        }
    }

    async fn as_user(&self, name: &str) -> SessionClient {
        SessionClient {
            addr: self.addr,
            session: Some(login(self.addr, name, "s3cret").await),
        }
    }
}

/// Replace `path`'s `account_write_domain` table with one of the wrong shape,
/// so every write-list read fails and nothing else does. Sequential: no store
/// holds the file while this runs.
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
    conn.execute_batch(
        "DROP TABLE account_write_domain; CREATE TABLE account_write_domain (junk TEXT);",
    )
    .await
    .unwrap();
}

fn serve(engine: Arc<Engine>, auth: Arc<AuthStore>) -> std::net::SocketAddr {
    let router = http_router(engine, Arc::new(AtomicUsize::new(0)), &[], auth, None).unwrap();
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
    addr
}

async fn login(addr: std::net::SocketAddr, name: &str, password: &str) -> (String, String) {
    let resp = SessionClient::client()
        .post(format!("http://{addr}/api/v1/auth/login"))
        .json(&json!({"name": name, "password": password}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "login must succeed");
    let cookie = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|v| v.split(';').next()?.strip_prefix("fluid_session="))
        .expect("login sets the session cookie")
        .to_string();
    let body: serde_json::Value = resp.json().await.unwrap();
    let csrf = body["csrf"].as_str().expect("login returns a csrf token");
    (cookie, csrf.to_string())
}

/// The name of a domain nobody may see is absent from every listing, and every
/// route that addresses it answers the 404 an unregistered name answers - the
/// same status AND the same words, which is the part that makes it a secret
/// rather than a hint.
#[tokio::test]
async fn a_private_domain_is_absent_for_strangers_and_served_to_members() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;

    let out = ctx.as_user("out").await;
    let listed = out.get_json("/api/v1/domains").await.to_string();
    assert!(listed.contains("open"), "{listed}");
    assert!(!listed.contains("lab"), "a stranger sees no lab: {listed}");

    // Every domain-addressed read, and the unregistered name each is compared
    // against, so the two answers are asserted equal rather than merely both
    // being 404s.
    for (real, ghost) in [
        (
            "/api/v1/domains/lab/engrams",
            "/api/v1/domains/ghost/engrams",
        ),
        ("/api/v1/domains/lab/tree", "/api/v1/domains/ghost/tree"),
        (
            "/api/v1/domains/lab/automation",
            "/api/v1/domains/ghost/automation",
        ),
        (
            "/api/v1/domains/lab/manifest",
            "/api/v1/domains/ghost/manifest",
        ),
        (
            "/api/v1/domains/lab/attachments",
            "/api/v1/domains/ghost/attachments",
        ),
        (
            "/api/v1/domains/lab/engrams/secret",
            "/api/v1/domains/ghost/engrams/secret",
        ),
        (
            "/api/v1/domains/lab/files/assets/x.png",
            "/api/v1/domains/ghost/files/assets/x.png",
        ),
    ] {
        let hidden = out.get_text(real, 404).await;
        let missing = out.get_text(ghost, 404).await;
        assert_eq!(
            hidden.replace("lab", "ghost"),
            missing,
            "{real} must answer exactly what {ghost} answers"
        );
        assert!(
            !hidden.contains("forbidden") && !hidden.contains("membership"),
            "and must not hint at what it is hiding: {hidden}"
        );
    }

    // Search never names it either, and the domain filter is not a way in.
    let searched = out.get_json("/api/v1/search?q=secret").await.to_string();
    assert!(!searched.contains("Secret"), "{searched}");
    let filtered = out
        .get_json("/api/v1/search?q=secret&domains=lab")
        .await
        .to_string();
    assert!(!filtered.contains("Secret"), "{filtered}");

    // The member and the admin both see it.
    for name in ["mem", "boss", "keeper"] {
        let client = ctx.as_user(name).await;
        let listed = client.get_json("/api/v1/domains").await;
        let lab = listed["domains"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "lab")
            .unwrap_or_else(|| panic!("{name} must see lab: {listed}"));
        assert_eq!(lab["has_manifest"], true, "{name}: {lab}");
        let read = client
            .get_json("/api/v1/domains/lab/engrams/secret")
            .await
            .to_string();
        assert!(read.contains("Secret"), "{name} reads it: {read}");
    }
}

/// The membership level decides a write, and it decides it on top of the
/// instance role rather than instead of it: a stranger is told nothing, a
/// member below editor is told their level, and neither is confused with the
/// other.
#[tokio::test]
async fn membership_level_gates_writes_not_instance_role() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    // An instance EDITOR, so a refusal here can only come from the membership.
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;

    let body = json!({"title": "Fresh", "content": "# Fresh\n"});
    let mem = ctx.as_user("mem").await;
    let refused = mem
        .post_json("/api/v1/domains/lab/engrams", body.clone())
        .await;
    assert_eq!(refused.status(), 403);
    let detail = refused.text().await.unwrap();
    assert!(
        detail.contains("viewer") && detail.contains("editor access is required"),
        "the refusal names the level held and the level needed: {detail}"
    );

    let out = ctx.as_user("out").await;
    let hidden = out
        .post_json("/api/v1/domains/lab/engrams", body.clone())
        .await;
    assert_eq!(
        hidden.status(),
        404,
        "a stranger's write is refused by the domain not existing for them"
    );

    // The other half of the rule: a domain invitation widens what an account
    // may reach, never what its instance role lets it do. `mem` writes the
    // shared domain because it is an instance editor there.
    let allowed = mem.post_json("/api/v1/domains/open/engrams", body).await;
    assert_eq!(allowed.status(), 201, "{:?}", allowed.text().await);

    // And an editor member does write the private domain.
    ctx.add_member("lab", "mem", MemberLevel::Editor).await;
    let now = mem
        .post_json(
            "/api/v1/domains/lab/engrams",
            json!({"title": "Second", "content": "# Second\n"}),
        )
        .await;
    assert_eq!(now.status(), 201, "{:?}", now.text().await);
}

/// A write whose caller's write list cannot be read is refused, never let
/// through on an assumption: the REST write gate answers 500 with the
/// membership sentence, and nothing is written. The MCP twin is
/// `a_write_refuses_when_the_write_list_is_unreadable` in mcp_auth.rs.
#[tokio::test]
async fn a_rest_write_refuses_when_the_write_list_is_unreadable() {
    let ctx = RestCtx::with_a_broken_write_list().await;
    let listing = || {
        let mut names: Vec<String> = std::fs::read_dir(ctx._tmp.path().join("open"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = listing();
    let out = ctx.as_user("out").await;
    let refused = out
        .post_json(
            "/api/v1/domains/open/engrams",
            json!({"title": "Fresh", "content": "# Fresh\n"}),
        )
        .await;
    assert_eq!(refused.status(), 500);
    // A store that cannot be read is the server's failure: the caller reads
    // the request id to report, and the store's text goes to the log only.
    let id = refused.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_string();
    let body: serde_json::Value = refused.json().await.unwrap();
    assert_eq!(body["request_id"], id.as_str());
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("Report this request id to your administrator"),
        "{body}"
    );
    assert_eq!(listing(), before, "and nothing is written");
}

/// The same rule stated from the other side, and pinned on the surface whose
/// twin over MCP used to disagree with it: an account that is only an instance
/// VIEWER, invited into a private domain as its EDITOR, reads that domain and
/// writes nothing.
///
/// The invitation is what lets them reach the domain at all; the instance role
/// is what says whether reaching it is enough to change it. Both gates run, in
/// that order, and `DomainAccess::write_right` is now the one place either
/// surface reads the combined answer from - see
/// `an_instance_viewers_agent_is_refused_and_an_admins_is_not` in mcp_auth.rs
/// for the MCP half of this pair.
#[tokio::test]
async fn an_instance_viewer_invited_as_an_editor_still_cannot_write() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.auth
        .add_user("looker", "looker", None, Role::Viewer, "s3cret")
        .await
        .unwrap();
    ctx.add_member("lab", "looker", MemberLevel::Editor).await;

    let looker = ctx.as_user("looker").await;
    let read = looker
        .get_json("/api/v1/domains/lab/engrams/secret")
        .await
        .to_string();
    assert!(
        read.contains("Secret"),
        "the invitation is real and the domain reads: {read}"
    );

    let refused = looker
        .post_json(
            "/api/v1/domains/lab/engrams",
            json!({"title": "Fresh", "content": "# Fresh\n"}),
        )
        .await;
    assert_eq!(
        refused.status(),
        403,
        "an instance viewer writes nothing, whatever it was invited as"
    );

    // And the cap is the instance role rather than the domain: the same
    // account is refused on the shared domain too, where it holds no
    // membership at all.
    let shared = looker
        .post_json(
            "/api/v1/domains/open/engrams",
            json!({"title": "Fresh", "content": "# Fresh\n"}),
        )
        .await;
    assert_eq!(shared.status(), 403);
}

/// A move writes at both ends, so it is gated at both: out of a domain and
/// into one. The destination rides in the body rather than the path, which
/// changes nothing - naming a domain is not a way to learn that it exists.
#[tokio::test]
async fn a_move_is_gated_at_both_ends() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;

    // A stranger may write `open` and may not see `lab`: the destination is
    // what refuses, in the words of a domain that does not exist.
    let out = ctx.as_user("out").await;
    let into_hidden = out
        .post_json(
            "/api/v1/domains/open/move",
            json!({"permalink": "alpha", "destination": "alpha", "destination_domain": "lab"}),
        )
        .await;
    assert_eq!(into_hidden.status(), 404);
    let detail = into_hidden.text().await.unwrap();
    assert!(!detail.contains("membership"), "{detail}");

    // A viewer member may see the destination, so it is refused by level.
    let mem = ctx.as_user("mem").await;
    let into_readonly = mem
        .post_json(
            "/api/v1/domains/open/move",
            json!({"permalink": "alpha", "destination": "alpha", "destination_domain": "lab"}),
        )
        .await;
    assert_eq!(into_readonly.status(), 403);
    let detail = into_readonly.text().await.unwrap();
    assert!(detail.contains("viewer"), "{detail}");

    // And the source end: out of a domain the caller may not see at all.
    let out_of_hidden = out
        .post_json(
            "/api/v1/domains/lab/move",
            json!({"permalink": "secret", "destination": "secret", "destination_domain": "open"}),
        )
        .await;
    assert_eq!(out_of_hidden.status(), 404);

    // A spelling the gate above skips and the engine does not: an empty
    // `destination_domain` is not a domain the gate has to check, but the verb
    // reads it as a domain name all the same and looks it up. That lookup
    // raises the one error that lists every registered domain, so it has to be
    // scoped where it happens rather than in front of it - a gate can only ever
    // check the spellings it thinks of.
    let empty_destination = out
        .post_json(
            "/api/v1/domains/open/move",
            json!({"permalink": "alpha", "destination": "alpha", "destination_domain": ""}),
        )
        .await;
    let detail = empty_destination.text().await.unwrap();
    assert!(
        detail.contains("not registered"),
        "the empty name is refused as unregistered:\n{detail}"
    );
    assert!(
        !detail.contains("lab"),
        "and the registered set it lists is the caller's own:\n{detail}"
    );

    // Nothing moved.
    let boss = ctx.as_user("boss").await;
    boss.get_text("/api/v1/domains/open/engrams/alpha", 200)
        .await;
    boss.get_text("/api/v1/domains/lab/engrams/secret", 200)
        .await;
}

/// What points at an engram is a list of other domains, so it is the one read
/// whose ROWS are mostly about somewhere else. A referrer inside a hidden
/// domain is absent from the page, from the total and from the per-relation
/// summary - and the count the engram's own read reports agrees with it,
/// though the two are filtered by different machinery.
#[tokio::test]
async fn an_inbound_referrer_in_a_hidden_domain_is_not_reported() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;

    let boss = ctx.as_user("boss").await;
    let seen = boss.get_json("/api/v1/domains/open/inbound/alpha").await;
    assert_eq!(seen["total"], 1, "{seen}");
    assert!(seen.to_string().contains("Secret"), "{seen}");

    let out = ctx.as_user("out").await;
    let hidden = out.get_json("/api/v1/domains/open/inbound/alpha").await;
    assert_eq!(
        hidden["total"], 0,
        "the total counts what it showed: {hidden}"
    );
    assert!(hidden["hits"].as_array().unwrap().is_empty(), "{hidden}");
    assert!(
        hidden["types"].as_array().unwrap().is_empty(),
        "the summary would otherwise count a reference the reader may not see: {hidden}"
    );
    assert!(!hidden.to_string().contains("lab"), "{hidden}");

    // The engram's own read filters its inbound block in the engine, in Rust,
    // where this route filters in SQL. Two mechanisms, one property: they must
    // report the same number.
    let read = out.get_json("/api/v1/domains/open/engrams/alpha").await;
    let count = read["inbound"]["count"].as_u64().unwrap_or(0);
    assert_eq!(count, 0, "{read}");
    let seen_read = boss.get_json("/api/v1/domains/open/engrams/alpha").await;
    assert_eq!(
        seen_read["inbound"]["count"].as_u64().unwrap_or(0),
        seen["total"].as_u64().unwrap(),
        "the two inbound counts agree for a caller who sees everything"
    );
}

/// The consolidation queue names a domain, an engram and its evidence on every
/// row, so an unscoped sweep is a list of private domain names with their
/// contents attached.
#[tokio::test]
async fn the_evolve_queue_names_no_hidden_domain() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;

    let boss = ctx.as_user("boss").await;
    let swept = boss.get_json("/api/v1/evolve").await.to_string();
    assert!(swept.contains("lab"), "an admin sweeps everything: {swept}");

    let out = ctx.as_user("out").await;
    let scoped = out.get_json("/api/v1/evolve").await.to_string();
    assert!(!scoped.contains("lab"), "{scoped}");
    assert!(
        scoped.contains("open"),
        "and the domains it may see are still swept: {scoped}"
    );

    // Naming the domain is not a way in either: it is refused as an
    // unregistered name is.
    let named = out.get("/api/v1/evolve?domains=lab").await;
    assert_eq!(named.status(), 404);
    let ghost = out.get("/api/v1/evolve?domains=ghost").await;
    assert_eq!(ghost.status(), 404);

    // A rule that reads the graph around a visible engram must not reach into
    // a hidden domain either. An ingestion record in `lab` that fed `open/alpha`
    // makes V111 fire on alpha, which carries no resource, and its evidence
    // names the record by domain and permalink.
    let intake = boss
        .post_json(
            "/api/v1/domains/lab/engrams",
            json!({
                "title": "Intake",
                "type": "ingestion",
                "content": "# Intake\n\n- produced [[open:Alpha]]\n",
            }),
        )
        .await;
    assert_eq!(intake.status(), 201, "{:?}", intake.text().await);

    let v111_on_alpha = |queue: &serde_json::Value| {
        queue["queue"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|f| f["rule"] == "V111" && f["domain"] == "open" && f["permalink"] == "alpha")
        })
    };
    let swept = boss.get_json("/api/v1/evolve?rules=V111&limit=100").await;
    assert!(
        v111_on_alpha(&swept),
        "the probe fires for a caller who sees the record: {swept}"
    );

    let scoped = out.get_json("/api/v1/evolve?rules=V111&limit=100").await;
    assert!(
        !v111_on_alpha(&scoped),
        "a record in a hidden domain feeds nothing this caller is told about: {scoped}"
    );
    let scoped = out.get_json("/api/v1/evolve?limit=100").await.to_string();
    assert!(!scoped.contains("lab"), "{scoped}");
    assert!(!scoped.contains("intake"), "{scoped}");

    // V112 names folders, so two close folders inside the hidden domain are
    // named to a caller who sees it and never to one who does not.
    for (folder, title) in [("atlas", "Roadmap"), ("atlas-work", "Standup")] {
        let written = boss
            .post_json(
                "/api/v1/domains/lab/engrams",
                json!({ "title": title, "folder": folder, "content": "A fact about the topic.\n" }),
            )
            .await;
        assert_eq!(written.status(), 201, "{:?}", written.text().await);
    }
    let v112_in_lab = |queue: &serde_json::Value| {
        queue["queue"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|f| f["rule"] == "V112" && f["domain"] == "lab")
        })
    };
    let swept = boss.get_json("/api/v1/evolve?rules=V112&limit=100").await;
    assert!(v112_in_lab(&swept), "{swept}");
    let scoped = out.get_json("/api/v1/evolve?rules=V112&limit=100").await;
    assert!(!v112_in_lab(&scoped), "{scoped}");
    assert!(!scoped.to_string().contains("atlas"), "{scoped}");
}

/// **Privatizing a domain that is already private changes nothing.**
///
/// The write used to delete the acl row and insert one naming the caller, so an
/// admin who repeated the request - a retry, a stale client, a script that
/// closes a list of domains - became the owner, and the previous owner, who
/// holds no membership row by construction, dropped to no access at all with
/// nothing said to either of them. A `PUT` states a visibility; handing a
/// domain on is the owner route's job.
#[tokio::test]
async fn privatizing_an_already_private_domain_keeps_its_owner_and_members() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Editor).await;

    let boss = ctx.as_user("boss").await;
    let again = boss
        .put_json("/api/v1/domains/lab/visibility", json!({"private": true}))
        .await;
    assert_eq!(
        again.status(),
        204,
        "the state asked for already holds, so this is a no-op and not an error"
    );

    assert_eq!(
        ctx.auth
            .domain_visibility("lab")
            .await
            .unwrap()
            .expect("lab is still private")
            .owner,
        "keeper",
        "the admin who asked did not become the owner"
    );
    assert_eq!(
        ctx.auth.memberships_of("mem").await.unwrap(),
        vec![("lab".to_string(), MemberLevel::Editor)],
        "and nobody was evicted"
    );

    // The owner still owns it in the sense that matters: they can open it.
    let owner = ctx.as_user("keeper").await;
    let opened = owner
        .put_json("/api/v1/domains/lab/visibility", json!({"private": false}))
        .await;
    assert_eq!(opened.status(), 204, "{:?}", opened.text().await);
}

/// The two directions of the visibility verb are two different decisions.
///
/// CLOSING a shared domain is the instance's: it hands the domain to whoever
/// called, so a shared domain would otherwise be taken by whoever asked first.
/// OPENING a private one is its owner's, or an admin's: the owner already sees
/// everything in it, and opening what they closed takes nothing from anybody.
/// A manager may do neither - that is where a manager's authority ends.
#[tokio::test]
async fn the_owner_re_shares_and_only_an_admin_closes_a_domain() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mgr", MemberLevel::Manager).await;

    let mgr = ctx.as_user("mgr").await;
    let refused = mgr
        .put_json("/api/v1/domains/lab/visibility", json!({"private": false}))
        .await;
    assert_eq!(
        refused.status(),
        403,
        "a manager invites and changes levels, and never changes visibility"
    );

    let out = ctx.as_user("out").await;
    let stranger = out
        .put_json("/api/v1/domains/lab/visibility", json!({"private": true}))
        .await;
    assert_eq!(
        stranger.status(),
        403,
        "a stranger closing a domain is refused by the role gate, which runs \
         first and says nothing about which domains exist"
    );
    let stranger = out
        .put_json("/api/v1/domains/lab/visibility", json!({"private": false}))
        .await;
    assert_eq!(
        stranger.status(),
        404,
        "and opening one they cannot see is the answer an unregistered name \
         gets: this direction has to resolve the owner, so it must not confirm \
         the domain exists"
    );

    // The owner opens what the owner closed.
    let owner = ctx.as_user("keeper").await;
    let opened = owner
        .put_json("/api/v1/domains/lab/visibility", json!({"private": false}))
        .await;
    assert_eq!(opened.status(), 204, "{:?}", opened.text().await);
    let listed = out.get_json("/api/v1/domains").await.to_string();
    assert!(
        listed.contains("lab"),
        "the domain is shared again for everyone: {listed}"
    );
    assert!(
        ctx.auth.memberships_of("mgr").await.unwrap().is_empty(),
        "opening a domain forgot who was invited into it"
    );

    // And cannot close it again: a shared domain has no owner, so there is
    // nobody but the instance to ask.
    let refused = owner
        .put_json("/api/v1/domains/lab/visibility", json!({"private": true}))
        .await;
    assert_eq!(
        refused.status(),
        403,
        "closing a shared domain would hand it to the caller, so it stays the \
         instance's decision"
    );

    let boss = ctx.as_user("boss").await;
    let closed = boss
        .put_json("/api/v1/domains/lab/visibility", json!({"private": true}))
        .await;
    assert_eq!(closed.status(), 204);
    let listed = out.get_json("/api/v1/domains").await.to_string();
    assert!(!listed.contains("lab"), "{listed}");
    assert_eq!(
        ctx.auth
            .domain_visibility("lab")
            .await
            .unwrap()
            .unwrap()
            .owner,
        "boss",
        "closing a domain names the caller as its owner"
    );
}

/// A private domain's owner and its manager change its policies without
/// administering the instance; an editor member, who may write, may not.
#[tokio::test]
async fn a_private_domains_owner_and_manager_set_its_policies_and_an_editor_does_not() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mgr", MemberLevel::Manager).await;
    ctx.add_member("lab", "mem", MemberLevel::Editor).await;
    let editor = ctx.as_user("mem").await;
    let refused = editor
        .patch_json("/api/v1/domains/lab/manifest", json!({"sharing": "direct"}))
        .await;
    assert_eq!(refused.status(), 403, "{:?}", refused.text().await);
    let mgr = ctx.as_user("mgr").await;
    let set = mgr
        .patch_json("/api/v1/domains/lab/manifest", json!({"sharing": "direct"}))
        .await;
    assert_eq!(set.status(), 200, "{:?}", set.text().await);
    let owner = ctx.as_user("keeper").await;
    let set = owner
        .patch_json(
            "/api/v1/domains/lab/manifest",
            json!({"sharing": "proposal"}),
        )
        .await;
    assert_eq!(set.status(), 200, "{:?}", set.text().await);
    let stranger = ctx.as_user("out").await;
    let hidden = stranger
        .patch_json(
            "/api/v1/domains/lab/manifest",
            json!({"sharing": "proposal"}),
        )
        .await;
    assert_eq!(
        hidden.status(),
        404,
        "a domain the caller may not see is one nobody registered"
    );
}

/// The R5 sentence for `key` on `lab`.
fn lab_policy_rule(key: &str) -> String {
    format!("only a manager of 'lab', its owner or an instance admin may change `{key}`")
}

const LAB_MANIFEST_RULE: &str =
    "only a manager of 'lab', its owner or an instance admin may save its whole MANIFEST";

const LAB_RENAME_RULE: &str =
    "renaming domain 'lab' is for a manager of it, its owner or an instance admin";

impl RestCtx {
    /// `lab` private under `keeper`, with `vmgr` (instance viewer) its
    /// manager and `vmem` (instance viewer) an editor member.
    async fn lab_with_viewer_members() -> RestCtx {
        let ctx = RestCtx::two_domains().await;
        ctx.make_private("lab", "keeper").await;
        ctx.add_account("vmgr", Role::Viewer).await;
        ctx.add_account("vmem", Role::Viewer).await;
        ctx.add_member("lab", "vmgr", MemberLevel::Manager).await;
        ctx.add_member("lab", "vmem", MemberLevel::Editor).await;
        ctx
    }
}

impl SessionClient {
    /// Save `lab`'s whole MANIFEST with the `If-Match` its read answered.
    async fn put_manifest(&self, domain: &str, edit: impl Fn(&str) -> String) -> reqwest::Response {
        let read = self
            .get(&format!("/api/v1/domains/{domain}/manifest"))
            .await;
        assert_eq!(read.status(), 200);
        let etag = read.headers()["etag"].to_str().unwrap().to_string();
        let body: serde_json::Value = read.json().await.unwrap();
        let markdown = edit(body["markdown"].as_str().unwrap());
        self.request(
            reqwest::Method::PUT,
            &format!("/api/v1/domains/{domain}/manifest"),
        )
        .header("if-match", etag)
        .json(&json!({ "markdown": markdown }))
        .send()
        .await
        .unwrap()
    }
}

/// A 403 whose problem detail is `sentence`, exactly.
async fn refused_with(resp: reqwest::Response, sentence: &str) {
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert_eq!(status, 403, "{body}");
    let problem: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["detail"], sentence, "{body}");
}

/// A manager of a private domain manages it whatever their instance role:
/// an instance viewer who manages `lab` sets its policies and saves its
/// whole MANIFEST over REST.
#[tokio::test]
async fn an_instance_viewer_who_manages_a_domain_sets_its_policies_and_saves_its_manifest() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let mgr = ctx.as_user("vmgr").await;
    let set = mgr
        .patch_json("/api/v1/domains/lab/manifest", json!({"sharing": "direct"}))
        .await;
    assert_eq!(set.status(), 200, "{:?}", set.text().await);
    let path = ctx._tmp.path().join("lab/MANIFEST.md");
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("sharing: direct")
    );
    let saved = mgr
        .put_manifest("lab", |text| {
            format!(
                "{text}
## Notes for Agents

- Kept by the manager
"
            )
        })
        .await;
    assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("Kept by the manager")
    );
}

/// In a domain that reviews changes the manager's whole-MANIFEST save is
/// their draft, as their policies PATCH is: the folder keeps its text, the
/// answer says `draft: true`, the editor reads the draft back and its next
/// save is guarded by the draft's tag.
#[tokio::test]
async fn a_managers_manifest_save_in_a_reviewing_domain_is_a_draft() {
    let ctx = RestCtx::a_reviewing_local_domain().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_account("vmgr", Role::Viewer).await;
    ctx.add_member("lab", "vmgr", MemberLevel::Manager).await;
    let mgr = ctx.as_user("vmgr").await;
    let path = ctx._tmp.path().join("lab/MANIFEST.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let saved = mgr
        .put_manifest("lab", |text| format!("{text}\n- Kept by the manager\n"))
        .await;
    assert_eq!(saved.status(), 200);
    let body: serde_json::Value = saved.json().await.unwrap();
    assert_eq!(body["draft"], true, "{body}");
    assert!(
        body["markdown"]
            .as_str()
            .unwrap()
            .contains("Kept by the manager"),
        "{body}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    // The read is the manager's draft, and a save from it lands again.
    let again = mgr
        .put_manifest("lab", |text| {
            assert!(text.contains("Kept by the manager"), "{text}");
            format!("{text}- And once more\n")
        })
        .await;
    assert_eq!(again.status(), 200, "{:?}", again.text().await);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    // The owner still reads the folder.
    let owner = ctx.as_user("keeper").await;
    let read: serde_json::Value = owner.get_json("/api/v1/domains/lab/manifest").await;
    assert_eq!(read["markdown"], before.as_str());
}

/// The same manager renames the domain, everywhere.
#[tokio::test]
async fn an_instance_viewer_who_manages_a_domain_renames_it() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let mgr = ctx.as_user("vmgr").await;
    let renamed = mgr
        .post_json("/api/v1/domains/lab/rename", json!({"name": "bench"}))
        .await;
    assert_eq!(renamed.status(), 200, "{:?}", renamed.text().await);
    let report: serde_json::Value = renamed.json().await.unwrap();
    assert_eq!(report["domain"], "bench", "{report}");
    assert_eq!(report["manifest_written"], true, "{report}");
}

/// A rename writes the new name into the MANIFEST and nothing else: once an
/// editor gave the permalink `manifest` to `secret`, the manager's rename is
/// refused before it starts, and `secret.md` keeps its text.
#[tokio::test]
async fn a_rename_never_writes_the_engram_that_took_the_manifest_permalink() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let mgr = ctx.as_user("vmgr").await;
    give_the_manifest_permalink_away(&ctx, "lab", "secret").await;
    let secret = ctx._tmp.path().join("lab/secret.md");
    let before = std::fs::read_to_string(&secret).unwrap();
    // The rename routes answer a conflict as 409, not 422.
    let refused = mgr
        .post_json("/api/v1/domains/lab/rename", json!({"name": "bench"}))
        .await;
    let status = refused.status();
    let body = refused.text().await.unwrap();
    assert_eq!(status, 409, "{body}");
    let problem: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        problem["detail"],
        "the permalink 'manifest' in 'lab' names another engram than its MANIFEST; give the \
         MANIFEST its permalink back first",
        "{body}"
    );
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), before);
    assert_eq!(
        mgr.get("/api/v1/domains/lab/engrams/secret").await.status(),
        200
    );
}

/// The two answers to a rename question reach the engine's rename rule:
/// the manager passes it and learns there is no question open, an editor
/// member is refused by it.
#[tokio::test]
async fn the_rename_answers_are_a_managers() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let mgr = ctx.as_user("vmgr").await;
    let editor = ctx.as_user("vmem").await;
    for route in ["finish", "keep"] {
        let path = format!("/api/v1/domains/lab/rename/{route}");
        let answer = mgr.post_json(&path, json!({})).await;
        let status = answer.status();
        let body = answer.text().await.unwrap();
        assert_eq!(status, 409, "{route}: {body}");
        assert!(body.contains("no rename from its MANIFEST"), "{body}");
        refused_with(editor.post_json(&path, json!({})).await, LAB_RENAME_RULE).await;
    }
}

/// An instance viewer who is only an editor member of `lab` is refused by
/// the manager rule on every route, in that rule's words.
#[tokio::test]
async fn an_instance_viewer_who_is_an_editor_member_manages_nothing() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let path = ctx._tmp.path().join("lab/MANIFEST.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let editor = ctx.as_user("vmem").await;
    refused_with(
        editor
            .patch_json("/api/v1/domains/lab/manifest", json!({"sharing": "direct"}))
            .await,
        &lab_policy_rule("sharing"),
    )
    .await;
    refused_with(
        editor
            .put_manifest("lab", |text| {
                format!(
                    "{text}
- more
"
                )
            })
            .await,
        LAB_MANIFEST_RULE,
    )
    .await;
    // Without If-Match too: the rule answers before the precondition, so a
    // caller who may not save is told why and never asked for a 428 first.
    refused_with(
        editor
            .request(reqwest::Method::PUT, "/api/v1/domains/lab/manifest")
            .json(&json!({ "markdown": before.clone() }))
            .send()
            .await
            .unwrap(),
        LAB_MANIFEST_RULE,
    )
    .await;
    refused_with(
        editor
            .post_json("/api/v1/domains/lab/rename", json!({"name": "bench"}))
            .await,
        LAB_RENAME_RULE,
    )
    .await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

/// A private domain is unregistered to an account that is no member of it,
/// on every route a manager uses: the MANIFEST save, with or without
/// If-Match, and the rename with its two answers are a 404, never a 403
/// that would say the domain is there.
#[tokio::test]
async fn a_stranger_finds_no_manager_route_of_a_private_domain() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let path = ctx._tmp.path().join("lab/MANIFEST.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let stranger = ctx.as_user("out").await;
    let answers = [
        (
            "PUT manifest with If-Match",
            stranger
                .request(reqwest::Method::PUT, "/api/v1/domains/lab/manifest")
                .header("if-match", "\"sha256:0\"")
                .json(&json!({ "markdown": before.clone() }))
                .send()
                .await
                .unwrap(),
        ),
        (
            "PUT manifest",
            stranger
                .request(reqwest::Method::PUT, "/api/v1/domains/lab/manifest")
                .json(&json!({ "markdown": before.clone() }))
                .send()
                .await
                .unwrap(),
        ),
        (
            "rename",
            stranger
                .post_json("/api/v1/domains/lab/rename", json!({"name": "bench"}))
                .await,
        ),
        (
            "rename finish",
            stranger
                .post_json("/api/v1/domains/lab/rename/finish", json!({}))
                .await,
        ),
        (
            "rename keep",
            stranger
                .post_json("/api/v1/domains/lab/rename/keep", json!({}))
                .await,
        ),
    ];
    for (route, answer) in answers {
        let status = answer.status();
        let body = answer.text().await.unwrap();
        assert_eq!(status, 404, "{route}: {body}");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

impl SessionClient {
    /// Save `lab`'s MANIFEST through the engram route, with the `If-Match`
    /// its engram read answered.
    async fn save_manifest_engram(&self, edit: impl Fn(&str) -> String) -> reqwest::Response {
        let read = self.get("/api/v1/domains/lab/engrams/manifest").await;
        assert_eq!(read.status(), 200);
        let etag = read.headers()["etag"].to_str().unwrap().to_string();
        let body: serde_json::Value = read.json().await.unwrap();
        let content = edit(body["content"].as_str().unwrap());
        self.request(reqwest::Method::PUT, "/api/v1/domains/lab/engrams/manifest")
            .header("if-match", etag)
            .json(&json!({ "content": content }))
            .send()
            .await
            .unwrap()
    }
}

/// The engram routes that write the MANIFEST are its manager's too: an
/// instance viewer who manages `lab` saves its MANIFEST through the engram
/// save, as through the MANIFEST editor. An instance viewer who is an
/// editor member is still refused by the instance role, and an instance
/// editor who is a viewer member by the membership.
#[tokio::test]
async fn an_instance_viewer_who_manages_a_domain_saves_its_manifest_as_an_engram() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;
    let path = ctx._tmp.path().join("lab/MANIFEST.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let add = |text: &str| format!("{text}\n- An outsider's line\n");
    refused_with(
        ctx.as_user("vmem").await.save_manifest_engram(add).await,
        "this account's knowledge level is viewer, and editor access is required",
    )
    .await;
    refused_with(
        ctx.as_user("mem").await.save_manifest_engram(add).await,
        "your membership on this domain is viewer, and editor access is required",
    )
    .await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let saved = ctx
        .as_user("vmgr")
        .await
        .save_manifest_engram(|text| format!("{text}\n- Kept by the manager\n"))
        .await;
    assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("Kept by the manager")
    );
}

/// The manager's right on the engram routes is the MANIFEST in place and
/// nothing else: the same instance viewer who manages `lab` is refused a
/// save of another engram, a create at the MANIFEST's path (the create
/// route never overwrites) and both moves, of the MANIFEST away and of an
/// engram onto it.
#[tokio::test]
async fn an_instance_viewer_who_manages_a_domain_writes_nothing_else_over_rest() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let role = "this account's knowledge level is viewer, and editor access is required";
    let mgr = ctx.as_user("vmgr").await;
    let read = mgr.get("/api/v1/domains/lab/engrams/secret").await;
    assert_eq!(read.status(), 200);
    let etag = read.headers()["etag"].to_str().unwrap().to_string();
    let body: serde_json::Value = read.json().await.unwrap();
    let content = format!("{}\n- more\n", body["content"].as_str().unwrap());
    refused_with(
        mgr.request(reqwest::Method::PUT, "/api/v1/domains/lab/engrams/secret")
            .header("if-match", etag)
            .json(&json!({ "content": content }))
            .send()
            .await
            .unwrap(),
        role,
    )
    .await;
    refused_with(
        mgr.post_json(
            "/api/v1/domains/lab/engrams",
            json!({ "title": "MANIFEST", "content": "- a capture" }),
        )
        .await,
        role,
    )
    .await;
    for (case, body) in [
        (
            "the MANIFEST away",
            json!({ "permalink": "manifest", "destination": "old-manifest" }),
        ),
        (
            "an engram onto the MANIFEST",
            json!({ "permalink": "secret", "destination": "MANIFEST", "new_permalink": "keep" }),
        ),
    ] {
        let answer = mgr.post_json("/api/v1/domains/lab/move", body).await;
        let status = answer.status();
        let text = answer.text().await.unwrap();
        assert_eq!(status, 403, "{case}: {text}");
        let problem: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(problem["detail"], role, "{case}");
    }
}

/// A move into or out of another domain is never the manager fallback's:
/// an instance viewer who manages both `lab` and `open` is refused moving
/// `lab`'s MANIFEST into `open` and `open`'s note into `lab`, over REST.
#[tokio::test]
async fn an_instance_viewer_who_manages_two_domains_moves_nothing_across_over_rest() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    ctx.make_private("open", "keeper").await;
    ctx.add_member("open", "vmgr", MemberLevel::Manager).await;
    let role = "this account's knowledge level is viewer, and editor access is required";
    let mgr = ctx.as_user("vmgr").await;
    for (from, body) in [
        (
            "lab",
            json!({ "permalink": "manifest", "destination": "moved", "destination_domain": "open" }),
        ),
        (
            "open",
            json!({ "permalink": "alpha", "destination": "moved", "destination_domain": "lab" }),
        ),
    ] {
        refused_with(
            mgr.post_json(&format!("/api/v1/domains/{from}/move"), body)
                .await,
            role,
        )
        .await;
    }
    assert_eq!(
        mgr.get("/api/v1/domains/lab/engrams/manifest")
            .await
            .status(),
        200
    );
    assert_eq!(
        mgr.get("/api/v1/domains/open/engrams/alpha").await.status(),
        200
    );
}

/// A virtual domain's MANIFEST is removed over REST by its manager whatever
/// their instance role; an editor member who is an instance viewer and a
/// viewer member are refused, and the MANIFEST stays until the manager
/// removes it.
#[tokio::test]
async fn an_instance_viewer_who_manages_a_virtual_domain_removes_its_manifest_over_rest() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    ctx.engine.domain_add_virtual("bench").await.unwrap();
    ctx.make_private("bench", "keeper").await;
    ctx.add_member("bench", "vmgr", MemberLevel::Manager).await;
    ctx.add_member("bench", "vmem", MemberLevel::Editor).await;
    ctx.add_member("bench", "mem", MemberLevel::Viewer).await;
    let remove = |client: SessionClient| async move {
        let read = client.get("/api/v1/domains/bench/engrams/manifest").await;
        assert_eq!(read.status(), 200);
        let etag = read.headers()["etag"].to_str().unwrap().to_string();
        client
            .request(
                reqwest::Method::DELETE,
                "/api/v1/domains/bench/engrams/manifest",
            )
            .header("if-match", etag)
            .send()
            .await
            .unwrap()
    };
    refused_with(
        remove(ctx.as_user("vmem").await).await,
        "this account's knowledge level is viewer, and editor access is required",
    )
    .await;
    refused_with(
        remove(ctx.as_user("mem").await).await,
        "your membership on this domain is viewer, and editor access is required",
    )
    .await;
    assert!(ctx.engine.manifest_markdown("bench").await.is_ok());
    let removed = remove(ctx.as_user("vmgr").await).await;
    assert_eq!(removed.status(), 204, "{:?}", removed.text().await);
    assert!(ctx.engine.manifest_markdown("bench").await.is_err());
}

/// The REST save and remove run the verb under the manager fallback's
/// flag, and the verb holds the write to the MANIFEST it resolves itself.
/// The save: an instance viewer who manages `lab` saves `manifest`; between
/// the route's gate and the verb an editor gives the permalink to `secret`,
/// so the verb resolves `secret.md` and refuses. The remove: a virtual
/// MANIFEST that is a skill engram (from before writes refused it) is not
/// removed, since its files would go with it. Both refusals come only from
/// the flag, so a route that dropped it would go red here.
#[tokio::test]
async fn the_rest_save_and_remove_hold_a_manager_to_the_manifest_the_verb_resolves() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let mgr = ctx.as_user("vmgr").await;
    let secret = ctx._tmp.path().join("lab/secret.md");
    let read = mgr.get("/api/v1/domains/lab/engrams/manifest").await;
    assert_eq!(read.status(), 200);
    let etag = read.headers()["etag"].to_str().unwrap().to_string();
    let body: serde_json::Value = read.json().await.unwrap();
    let content = format!("{}\n- more\n", body["content"].as_str().unwrap());
    let (entered, release) = ctx.engine.hold_next_manager_admission_until();
    let save = mgr
        .request(reqwest::Method::PUT, "/api/v1/domains/lab/engrams/manifest")
        .header("if-match", etag)
        .json(&json!({ "content": content }))
        .send();
    let swap = async {
        entered.notified().await;
        give_the_manifest_permalink_away(&ctx, "lab", "secret").await;
        release.notify_one();
    };
    let (saved, ()) = tokio::join!(save, swap);
    let before = std::fs::read_to_string(&secret).unwrap();
    assert!(before.contains("permalink: manifest"), "{before}");
    refused_with(
        saved.unwrap(),
        "as a manager of 'lab' without editor access you may change only its MANIFEST, and \
         'secret.md' is not it",
    )
    .await;
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), before);

    ctx.engine.domain_add_virtual("bench").await.unwrap();
    ctx.make_private("bench", "keeper").await;
    ctx.add_member("bench", "vmgr", MemberLevel::Manager).await;
    let owner = crystalline_service::Scope::Unrestricted;
    let current = ctx.engine.manifest_markdown("bench").await.unwrap();
    let skilled = current.replace(
        "type: manifest",
        "type: skill\nname: bench-checks\ndescription: Runs the bench checks.",
    );
    assert_ne!(skilled, current);
    {
        let store = ctx.engine.store();
        let store = store.lock().await;
        let domain = store.domain_id("bench").await.unwrap().unwrap();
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
            "bench",
            "assets/skills/bench-checks/run.sh",
            b"echo bench\n".to_vec(),
            &owner,
        )
        .await
        .expect("the machine owner gives the skill a file");
    let read = mgr.get("/api/v1/domains/bench/engrams/manifest").await;
    assert_eq!(read.status(), 200);
    let etag = read.headers()["etag"].to_str().unwrap().to_string();
    let body: serde_json::Value = read.json().await.unwrap();
    assert!(
        body["content"].as_str().unwrap().contains("type: skill"),
        "{body}"
    );
    refused_with(
        mgr.request(
            reqwest::Method::DELETE,
            "/api/v1/domains/bench/engrams/manifest",
        )
        .header("if-match", etag)
        .send()
        .await
        .unwrap(),
        "as a manager of 'bench' without editor access you may not delete its MANIFEST \
         while it is a skill",
    )
    .await;
    assert!(ctx.engine.manifest_markdown("bench").await.is_ok());
    let (bytes, _) = ctx
        .engine
        .attachment_read("bench", "assets/skills/bench-checks/run.sh")
        .await
        .expect("the skill's file stays");
    assert_eq!(bytes, b"echo bench\n");
}

/// The sentence every write answers that would make a MANIFEST a skill.
const MANIFEST_NO_SKILL: &str = "a MANIFEST cannot be a skill engram: keep `type: manifest` and \
                                 write the skill as an engram of its own";

/// A MANIFEST is never a skill engram, whoever saves it: an instance admin's
/// whole-MANIFEST PUT with `type: skill` is refused and the file stays.
#[tokio::test]
async fn an_admin_whole_manifest_save_never_makes_it_a_skill() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let path = ctx._tmp.path().join("lab/MANIFEST.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let admin = ctx.as_user("boss").await;
    unprocessable_with(
        admin
            .put_manifest("lab", |text| {
                text.replace(
                    "type: manifest",
                    "type: skill\nname: lab-checks\ndescription: Runs the lab checks.",
                )
            })
            .await,
        MANIFEST_NO_SKILL,
    )
    .await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

/// Hand the permalink `manifest` of `domain` from the MANIFEST to the engram
/// `to`, as an editor may: the MANIFEST answers to `elsewhere` after it.
async fn give_the_manifest_permalink_away(ctx: &RestCtx, domain: &str, to: &str) {
    for (identifier, from, into) in [
        (
            "manifest",
            "permalink: manifest".to_string(),
            "permalink: elsewhere",
        ),
        (to, format!("permalink: {to}"), "permalink: manifest"),
    ] {
        ctx.engine
            .edit_engram_as(
                &crystalline_service::params::EditParams {
                    identifier: identifier.into(),
                    domain: domain.into(),
                    operation: "find_replace".into(),
                    find_text: Some(from),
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

/// A 422 whose problem detail is `sentence`, exactly.
async fn unprocessable_with(resp: reqwest::Response, sentence: &str) {
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert_eq!(status, 422, "{body}");
    let problem: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["detail"], sentence, "{body}");
}

/// The manager's own MANIFEST routes write the MANIFEST and nothing else:
/// once an editor gave the permalink `manifest` to another engram, the
/// policies PATCH of a file domain and the whole-MANIFEST PUT of a virtual
/// one are refused instead of writing into that engram.
#[tokio::test]
async fn a_manager_route_never_writes_the_engram_that_took_the_manifest_permalink() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    let mgr = ctx.as_user("vmgr").await;
    give_the_manifest_permalink_away(&ctx, "lab", "secret").await;
    let secret = ctx._tmp.path().join("lab/secret.md");
    let before = std::fs::read_to_string(&secret).unwrap();
    assert!(before.contains("permalink: manifest"), "{before}");
    unprocessable_with(
        mgr.patch_json("/api/v1/domains/lab/manifest", json!({"sharing": "direct"}))
            .await,
        "the permalink 'manifest' in 'lab' names another engram than its MANIFEST; give the \
         MANIFEST its permalink back first",
    )
    .await;
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), before);

    ctx.engine.domain_add_virtual("bench").await.unwrap();
    ctx.make_private("bench", "keeper").await;
    ctx.add_member("bench", "vmgr", MemberLevel::Manager).await;
    ctx.engine
        .write_engram_as(
            &crystalline_service::params::WriteParams {
                path: None,
                base64: None,
                domain: "bench".into(),
                title: "Bench Note".into(),
                content: Some("- kept as it is".into()),
                folder: None,
                engram_type: None,
                tags: vec![],
                status: None,
                metadata: None,
                overwrite: false,
                model: None,
                share_link: None,
                expected_checksum: None,
            },
            None,
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .expect("the machine owner writes a note");
    give_the_manifest_permalink_away(&ctx, "bench", "bench-note").await;
    let held = ctx
        .engine
        .manifest_markdown("bench")
        .await
        .expect("the note answers to manifest");
    assert!(held.contains("kept as it is"), "{held}");
    unprocessable_with(
        mgr.put_manifest("bench", |text| format!("{text}\n- more\n"))
            .await,
        "the permalink 'manifest' in 'bench' names another engram than its MANIFEST; give the \
         MANIFEST its permalink back first",
    )
    .await;
    assert_eq!(ctx.engine.manifest_markdown("bench").await.unwrap(), held);
}

/// An instance editor who is a viewer member of `lab` is refused the same
/// way: the instance role does not lift a member's level.
#[tokio::test]
async fn an_instance_editor_who_is_a_viewer_member_manages_nothing() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;
    let path = ctx._tmp.path().join("lab/MANIFEST.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let viewer = ctx.as_user("mem").await;
    refused_with(
        viewer
            .patch_json("/api/v1/domains/lab/manifest", json!({"sharing": "direct"}))
            .await,
        &lab_policy_rule("sharing"),
    )
    .await;
    refused_with(
        viewer
            .put_manifest("lab", |text| {
                format!(
                    "{text}
- more
"
                )
            })
            .await,
        LAB_MANIFEST_RULE,
    )
    .await;
    refused_with(
        viewer
            .post_json("/api/v1/domains/lab/rename", json!({"name": "bench"}))
            .await,
        LAB_RENAME_RULE,
    )
    .await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

/// A manager whose write list leaves `lab` out is told so on every route,
/// and nothing is written.
#[tokio::test]
async fn a_manager_off_the_write_list_is_told_so_on_every_route() {
    let ctx = RestCtx::lab_with_viewer_members().await;
    ctx.auth
        .set_write_list("vmgr", &["open".to_string()])
        .await
        .unwrap();
    let path = ctx._tmp.path().join("lab/MANIFEST.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let mgr = ctx.as_user("vmgr").await;
    let sentence = "'lab' is not on the write list of 'vmgr'; an instance admin changes it with crystalline users writes";
    refused_with(
        mgr.patch_json("/api/v1/domains/lab/manifest", json!({"sharing": "direct"}))
            .await,
        sentence,
    )
    .await;
    refused_with(
        mgr.put_manifest("lab", |text| {
            format!(
                "{text}
- more
"
            )
        })
        .await,
        sentence,
    )
    .await;
    refused_with(
        mgr.post_json("/api/v1/domains/lab/rename", json!({"name": "bench"}))
            .await,
        sentence,
    )
    .await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

/// A read-only instance refuses the manager on every route, before
/// anything else is asked.
#[tokio::test]
async fn a_read_only_instance_refuses_the_manager() {
    let ctx = RestCtx::read_only_instance().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_account("vmgr", Role::Viewer).await;
    ctx.add_member("lab", "vmgr", MemberLevel::Manager).await;
    let mgr = ctx.as_user("vmgr").await;
    // One sentence on every route of this surface.
    let sentence = "this instance is read-only; changes are disabled here - use the \
                    `crystalline` CLI on the server that holds the data";
    refused_with(
        mgr.patch_json("/api/v1/domains/lab/manifest", json!({"sharing": "direct"}))
            .await,
        sentence,
    )
    .await;
    refused_with(
        mgr.put_manifest("lab", |text| {
            format!(
                "{text}
- more
"
            )
        })
        .await,
        sentence,
    )
    .await;
    refused_with(
        mgr.post_json("/api/v1/domains/lab/rename", json!({"name": "bench"}))
            .await,
        sentence,
    )
    .await;
}

/// A name nobody registered is refused before an acl row is minted for it: the
/// visibility records are keyed by domain name and cannot know which domains
/// exist, so a typo would otherwise close a domain that does not exist yet.
#[tokio::test]
async fn privatizing_an_unknown_domain_mints_nothing() {
    let ctx = RestCtx::two_domains().await;
    let boss = ctx.as_user("boss").await;

    let refused = boss
        .put_json("/api/v1/domains/ghost/visibility", json!({"private": true}))
        .await;
    assert_eq!(refused.status(), 404);
    assert!(
        ctx.auth.private_domains().await.unwrap().is_empty(),
        "no acl row was written for a domain nobody registered"
    );
}

/// The instance-wide share summary enumerates every team domain rather than
/// addressing one, so it is the route where a private domain's NAME leaks
/// without any of its content being read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sync_summary_lists_only_visible_team_domains() {
    let ctx = RestCtx::two_team_domains().await;
    ctx.make_private("lab", "keeper").await;

    let boss = ctx.as_user("boss").await;
    let all = boss.get_json("/api/v1/sync").await;
    let names: Vec<&str> = all["domains"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["domain"].as_str())
        .collect();
    assert!(names.contains(&"lab") && names.contains(&"open"), "{all}");

    // An instance editor reaches this route because the instance shares
    // personally; what it may see is what it is a member of.
    let out = ctx.as_user("out").await;
    let scoped = out.get_json("/api/v1/sync").await;
    let names: Vec<&str> = scoped["domains"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["domain"].as_str())
        .collect();
    assert_eq!(names, vec!["open"], "{scoped}");
    assert!(!scoped.to_string().contains("lab"), "{scoped}");

    // And the per-domain sync surface answers for it exactly as it answers
    // for a domain nobody registered.
    let hidden = out.get_text("/api/v1/domains/lab/sync", 404).await;
    let missing = out.get_text("/api/v1/domains/ghost/sync", 404).await;
    assert_eq!(hidden.replace("lab", "ghost"), missing);
    boss.get_text("/api/v1/domains/lab/sync", 200).await;
}

/// A cross-domain move reaches past the two domains it names: it gathers every
/// inbound reference to the engram, across domains, and rewrites the bare ones
/// into the prefixed form - but only inside domains the mover may see. The
/// private domain holds a bare reference to the moving engram, and
/// `links_rewritten` being 0 here is what says the rewrite did NOT run inside
/// it: a stranger's move leaves a hidden domain's files untouched (its members
/// see the dangling link as an unresolved-link finding), and the count names
/// visible rewrites only.
///
/// What must NOT happen either is the disclosure: the receipt carries a count
/// and nothing else about the referrer - no domain name, no title, no path.
#[tokio::test]
async fn a_cross_domain_move_receipt_names_no_hidden_domain() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;

    let out = ctx.as_user("out").await;
    let moved = out
        .post_json(
            "/api/v1/domains/open/move",
            json!({"permalink": "alpha", "destination": "alpha", "destination_domain": "spare"}),
        )
        .await;
    assert_eq!(moved.status(), 200, "{:?}", moved.text().await);
    let receipt = moved.text().await.unwrap();
    let receipt_json: serde_json::Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(
        receipt_json["links_rewritten"], 0,
        "the rewrite must not run inside the private domain: {receipt}"
    );
    assert!(
        !receipt.contains("lab") && !receipt.contains("Secret"),
        "the referrer inside the private domain is not named: {receipt}"
    );
}

/// The domain a route gates is the one in its path - and an identifier in the
/// body must not be able to name another one. The absolute
/// `crystalline://<domain>/<permalink>` form overrides the domain hint
/// wherever it is accepted, so a write that resolved it would act on a domain
/// nobody gated: a move that carries an engram OUT of a private domain, a
/// supersede pair written into a private engram's file, an `evolve_ack`
/// stamped into one, and - success against not-found - an existence oracle
/// for any permalink in it.
///
/// Refused for every caller, the admin included: the rule is that a write
/// resolves inside the domain its request named, not that some callers may
/// cross. An admin who wants the private domain addresses it by path, where
/// the gate serves them.
#[tokio::test]
async fn an_absolute_identifier_cannot_reach_another_domain() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    // A member who may read the private domain and not write it: the case
    // where the caller can see the name and still must not act on it.
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;

    let hidden = "crystalline://lab/secret";
    for name in ["out", "mem", "boss"] {
        let client = ctx.as_user(name).await;

        // A move OUT of the private domain, addressed through a domain the
        // caller may write.
        let moved = client
            .post_json(
                "/api/v1/domains/open/move",
                json!({"permalink": hidden, "destination": "stolen"}),
            )
            .await;
        assert_eq!(moved.status(), 404, "move as {name}");

        // A supersede pair wired into the private engram's file.
        let retired = client
            .post_json(
                "/api/v1/domains/open/retire",
                json!({"permalink": "alpha", "status": "superseded", "successor": hidden}),
            )
            .await;
        assert_eq!(retired.status(), 404, "retire as {name}");

        // Both acknowledgment verbs, which edit the engram they name.
        let acked = client
            .post_json(
                "/api/v1/domains/open/evolve/ack",
                json!({"permalink": hidden, "rule": "V006"}),
            )
            .await;
        assert_eq!(acked.status(), 404, "ack as {name}");
        let unacked = client
            .request(reqwest::Method::DELETE, "/api/v1/domains/open/evolve/ack")
            .json(&json!({"permalink": hidden, "rule": "V006"}))
            .send()
            .await
            .unwrap();
        assert_eq!(unacked.status(), 404, "unack as {name}");
    }

    // Nothing moved, nothing was written into either engram, and the refusals
    // above were not an oracle: a permalink nobody wrote answers the same way
    // one that exists does.
    let boss = ctx.as_user("boss").await;
    let secret = boss.get_json("/api/v1/domains/lab/engrams/secret").await;
    assert!(
        !secret["content"].as_str().unwrap().contains("supersedes"),
        "{secret}"
    );
    assert!(secret["frontmatter"]["evolve_ack"].is_null(), "{secret}");
    let alpha = boss.get_json("/api/v1/domains/open/engrams/alpha").await;
    assert_eq!(alpha["frontmatter"]["status"], "stable", "{alpha}");
    let ghost = boss
        .post_json(
            "/api/v1/domains/open/move",
            json!({"permalink": "crystalline://lab/nobody-wrote-this", "destination": "x"}),
        )
        .await;
    assert_eq!(ghost.status(), 404);

    // The same-domain absolute form still writes: what is refused is crossing
    // domains, not the absolute form itself.
    let same_domain = boss
        .post_json(
            "/api/v1/domains/open/retire",
            json!({"permalink": "crystalline://open/alpha", "status": "deprecated"}),
        )
        .await;
    assert_eq!(same_domain.status(), 200, "{:?}", same_domain.text().await);
}

/// The anonymous viewer tier, end to end: an identity with no account behind
/// it sees what is shared and no private domain, and is refused an addressed
/// read of one in the words a name nobody registered gets.
#[tokio::test]
async fn the_anonymous_viewer_sees_no_private_domain() {
    let ctx = RestCtx::anonymous_instance().await;
    ctx.make_private("lab", "keeper").await;

    let nobody = ctx.as_anonymous();
    let listed = nobody.get_json("/api/v1/domains").await.to_string();
    assert!(listed.contains("open"), "{listed}");
    assert!(!listed.contains("lab"), "{listed}");

    let hidden = nobody
        .get_text("/api/v1/domains/lab/engrams/secret", 404)
        .await;
    let missing = nobody
        .get_text("/api/v1/domains/ghost/engrams/secret", 404)
        .await;
    assert_eq!(hidden.replace("lab", "ghost"), missing);

    // And a write is refused without ever confirming the domain: an anonymous
    // identity never writes, whatever `auth.anonymous` allows it to read.
    let refused = nobody
        .post_json(
            "/api/v1/domains/lab/engrams",
            json!({"title": "Nope", "content": "x"}),
        )
        .await;
    assert_eq!(refused.status(), 404);
}

/// The branch of the sweep shim that must never widen: with every domain
/// private and the caller a member of none of them, an empty domain filter
/// cannot be handed to a verb that reads one as "sweep everything".
#[tokio::test]
async fn a_sweep_with_nothing_visible_refuses_rather_than_widening() {
    let ctx = RestCtx::two_domains().await;
    for domain in ["open", "lab", "spare"] {
        ctx.make_private(domain, "keeper").await;
    }

    let out = ctx.as_user("out").await;
    let refused = out.get("/api/v1/evolve").await;
    let status = refused.status();
    let body = refused.text().await.unwrap();
    assert_eq!(status, 404, "{body}");
    for domain in ["open", "lab", "spare"] {
        assert!(!body.contains(domain), "and it names none of them: {body}");
    }

    // The owner still sweeps its own.
    let owner = ctx.as_user("keeper").await;
    let swept = owner.get_json("/api/v1/evolve").await.to_string();
    assert!(swept.contains("lab"), "{swept}");
}

/// The manager pin, from the plan: a manager invites and re-levels, and the
/// same manager cannot change what the domain's visibility is.
#[tokio::test]
async fn manager_invites_but_cannot_change_visibility() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mgr", MemberLevel::Manager).await;

    let mgr = ctx.as_user("mgr").await;
    let invited = mgr
        .put_json(
            "/api/v1/domains/lab/members/out",
            json!({"level": "editor"}),
        )
        .await;
    assert_eq!(invited.status(), 204, "{:?}", invited.text().await);
    assert_eq!(
        ctx.auth.memberships_of("out").await.unwrap(),
        vec![("lab".to_string(), MemberLevel::Editor)]
    );

    // The same person, one route over.
    let refused = mgr
        .put_json("/api/v1/domains/lab/visibility", json!({"private": false}))
        .await;
    assert_eq!(refused.status(), 403);
    let refused = mgr
        .put_json("/api/v1/domains/lab/owner", json!({"owner": "mgr"}))
        .await;
    assert_eq!(
        refused.status(),
        403,
        "and cannot hand the domain to itself either"
    );

    let owner = ctx.as_user("keeper").await;
    let opened = owner
        .put_json("/api/v1/domains/lab/visibility", json!({"private": false}))
        .await;
    assert_eq!(opened.status(), 204, "{:?}", opened.text().await);
}

/// The two axes over the JSON API: a member set at knowledge `none` needs a
/// Reflection level (the store's one sentence, 422), both levels are listed,
/// a level change without `reflection` keeps the stored one, and such a
/// member sees no engram of the domain. An instance account at `none` passes
/// the instance gate and sees no shared domain.
#[tokio::test]
async fn knowledge_none_members_and_accounts_over_the_json_api() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    let owner = ctx.as_user("keeper").await;

    let refused = owner
        .put_json("/api/v1/domains/lab/members/mem", json!({"level": "none"}))
        .await;
    assert_eq!(refused.status(), 422);
    let detail: serde_json::Value = refused.json().await.unwrap();
    assert_eq!(
        detail["detail"],
        json!(
            "a member with knowledge none needs a Reflection level (reader or contributor); \
             remove 'mem' from domain 'lab' instead"
        ),
        "{detail}"
    );
    let set = owner
        .put_json(
            "/api/v1/domains/lab/members/mem",
            json!({"level": "none", "reflection": "contributor"}),
        )
        .await;
    assert_eq!(set.status(), 204, "{:?}", set.text().await);
    let listed = owner.get_json("/api/v1/domains/lab/members").await;
    assert_eq!(listed["members"][0]["level"], json!("none"), "{listed}");
    assert_eq!(
        listed["members"][0]["reflection"],
        json!("contributor"),
        "{listed}"
    );

    // The member sees no engram of the domain: answered as unknown.
    let mem = ctx.as_user("mem").await;
    mem.get_text("/api/v1/domains/lab/engrams/secret", 404)
        .await;
    let domains = mem.get_json("/api/v1/domains").await.to_string();
    assert!(!domains.contains("\"lab\""), "{domains}");

    // One axis at a time: no `reflection` keeps the stored one.
    let relevelled = owner
        .put_json(
            "/api/v1/domains/lab/members/mem",
            json!({"level": "viewer"}),
        )
        .await;
    assert_eq!(relevelled.status(), 204);
    let listed = owner.get_json("/api/v1/domains/lab/members").await;
    assert_eq!(
        (
            &listed["members"][0]["level"],
            &listed["members"][0]["reflection"]
        ),
        (&json!("viewer"), &json!("contributor")),
        "{listed}"
    );

    // An instance account at `none` signs in, passes the instance gate and
    // sees no shared domain.
    ctx.auth.set_role("out", Role::None).await.unwrap();
    let out = ctx.as_user("out").await;
    let me = out.get_json("/api/v1/auth/me").await;
    assert_eq!(me["user"]["role"], json!("none"), "{me}");
    assert_eq!(me["user"]["reflection"], json!("default"), "{me}");
    let domains = out.get_json("/api/v1/domains").await.to_string();
    for name in ["open", "spare", "lab"] {
        assert!(
            !domains.contains(&format!("\"{name}\"")),
            "{name}: {domains}"
        );
    }
    out.get_text("/api/v1/domains/open/engrams/alpha", 404)
        .await;
}

/// Who may read the member list: everybody who can see the domain, and nobody
/// else. A stranger is answered exactly as for a domain nobody registered.
#[tokio::test]
async fn the_member_list_is_served_to_members_and_hidden_from_strangers() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;

    // A viewer-level member sees who else is here: this is what the domain
    // card draws, and being invited is what earns it.
    let mem = ctx.as_user("mem").await;
    let listed = mem.get_json("/api/v1/domains/lab/members").await;
    assert_eq!(listed["owner"], json!("keeper"));
    assert_eq!(listed["visibility"], json!("private"));
    assert_eq!(listed["members"][0]["principal"], json!("mem"));
    assert_eq!(listed["members"][0]["level"], json!("viewer"));
    assert_eq!(listed["members"].as_array().unwrap().len(), 1);

    // A stranger gets the answer an unregistered name gets, word for word.
    let out = ctx.as_user("out").await;
    let hidden = out.get_text("/api/v1/domains/lab/members", 404).await;
    let missing = out.get_text("/api/v1/domains/ghost/members", 404).await;
    assert_eq!(hidden.replace("lab", "ghost"), missing);

    // A shared domain answers honestly rather than refusing: no owner, no
    // members, because membership decides nothing while a domain is shared.
    let shared = out.get_json("/api/v1/domains/open/members").await;
    assert_eq!(shared["owner"], json!(null));
    assert_eq!(shared["visibility"], json!("shared"));
    assert!(shared["members"].as_array().unwrap().is_empty());
}

/// The anonymous tier reads the member listing of what it can already read,
/// and finds no private domain there.
///
/// The listing is the one route on this surface that does not demand an
/// account, and this is why: an instance serving `auth.anonymous` serves that
/// caller the domain list, search and every engram in a shared domain, so a
/// member listing that alone answered 401 would break a card whose every other
/// call succeeds. Nothing is given away by serving it - a shared domain has no
/// owner and no members, and a private one is absent.
#[tokio::test]
async fn the_anonymous_viewer_reads_a_shared_member_listing_and_no_private_one() {
    let ctx = RestCtx::anonymous_instance().await;
    ctx.make_private("lab", "keeper").await;

    let nobody = ctx.as_anonymous();
    let shared = nobody.get_json("/api/v1/domains/open/members").await;
    assert_eq!(shared["visibility"], json!("shared"));
    assert_eq!(shared["owner"], json!(null));
    assert!(shared["members"].as_array().unwrap().is_empty());

    let hidden = nobody.get_text("/api/v1/domains/lab/members", 404).await;
    let missing = nobody.get_text("/api/v1/domains/ghost/members", 404).await;
    assert_eq!(hidden.replace("lab", "ghost"), missing);

    // And it administers nothing: every mutation tells it to log in, which is
    // exactly what would change the answer.
    let refused = nobody
        .put_json(
            "/api/v1/domains/lab/members/mem",
            json!({"level": "editor"}),
        )
        .await;
    assert_eq!(refused.status(), 401);
    assert_eq!(
        nobody
            .delete("/api/v1/domains/lab/members/mem")
            .await
            .status(),
        401
    );
    let refused = nobody
        .put_json("/api/v1/domains/lab/owner", json!({"owner": "mem"}))
        .await;
    assert_eq!(refused.status(), 401);
}

/// A member may always remove itself. Leaving is not an administrative act,
/// and the domain closes behind them.
#[tokio::test]
async fn a_member_leaves_a_domain_without_asking_a_manager() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;
    ctx.add_member("lab", "out", MemberLevel::Viewer).await;

    let mem = ctx.as_user("mem").await;
    // Not a manager, so evicting somebody else is refused...
    let refused = mem.delete("/api/v1/domains/lab/members/out").await;
    assert_eq!(refused.status(), 403);
    // ...and so is inviting, which is the route that GRANTS access and so the
    // one whose refusal matters most. `mem` is an instance editor here, so
    // this can only be the membership level talking.
    let refused = mem
        .put_json(
            "/api/v1/domains/lab/members/out",
            json!({"level": "manager"}),
        )
        .await;
    assert_eq!(
        refused.status(),
        403,
        "an editor-level member does not hand out levels"
    );
    // ...and leaving is not.
    let left = mem.delete("/api/v1/domains/lab/members/MEM").await;
    assert_eq!(
        left.status(),
        204,
        "the login name is folded, so the path segment's case cannot turn a \
         departure into an eviction: {:?}",
        left.text().await
    );
    assert!(ctx.auth.memberships_of("mem").await.unwrap().is_empty());
    // And the domain is gone from behind them.
    let gone = mem.get("/api/v1/domains/lab/members").await;
    assert_eq!(gone.status(), 404);

    // The owner is not a membership row and is refused with the route that
    // does change who it is.
    let owner = ctx.as_user("keeper").await;
    let refused = owner.delete("/api/v1/domains/lab/members/keeper").await;
    assert_eq!(refused.status(), 409);
    assert!(
        refused.text().await.unwrap().contains("owner"),
        "the refusal names the route that hands the domain on"
    );

    // A name that is not a member of this domain is a plain 404.
    let missing = owner.delete("/api/v1/domains/lab/members/mem").await;
    assert_eq!(missing.status(), 404);
}

/// Handing a domain on: the admin does it, and the old owner keeps nothing.
#[tokio::test]
async fn an_admin_transfers_a_domain_and_the_old_owner_becomes_a_stranger() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Editor).await;

    let boss = ctx.as_user("boss").await;
    let handed = boss
        .put_json("/api/v1/domains/lab/owner", json!({"owner": "mem"}))
        .await;
    assert_eq!(handed.status(), 204, "{:?}", handed.text().await);
    assert_eq!(
        ctx.auth
            .domain_visibility("lab")
            .await
            .unwrap()
            .unwrap()
            .owner,
        "mem"
    );
    assert!(
        ctx.auth.memberships_of("mem").await.unwrap().is_empty(),
        "the new owner's editor row is gone: it could only say less"
    );

    // The old owner is a stranger now, and the domain is answered as one
    // nobody registered.
    let owner = ctx.as_user("keeper").await;
    assert_eq!(owner.get("/api/v1/domains/lab/members").await.status(), 404);
    let listed = owner.get_json("/api/v1/domains").await.to_string();
    assert!(!listed.contains("lab"), "{listed}");

    // Unless the new owner invites them back.
    let mem = ctx.as_user("mem").await;
    let invited = mem
        .put_json(
            "/api/v1/domains/lab/members/keeper",
            json!({"level": "viewer"}),
        )
        .await;
    assert_eq!(invited.status(), 204, "{:?}", invited.text().await);
    let back = owner.get_json("/api/v1/domains/lab/members").await;
    assert_eq!(back["owner"], json!("mem"));
    assert_eq!(back["members"][0]["principal"], json!("keeper"));
}

/// A domain whose owner's account was removed has no owner at all, and the
/// listing says so rather than showing an empty name. Only an admin can reach
/// it, which is the fail-closed answer the resolver already gives.
#[tokio::test]
async fn a_domain_whose_owner_was_removed_reports_no_owner() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Editor).await;
    ctx.auth.remove_user("keeper").await.unwrap();

    let boss = ctx.as_user("boss").await;
    let listed = boss.get_json("/api/v1/domains/lab/members").await;
    assert_eq!(
        listed["owner"],
        json!(null),
        "no owner, rather than an account whose name is empty: {listed}"
    );
    assert_eq!(listed["visibility"], json!("private"));
    assert_eq!(listed["members"][0]["principal"], json!("mem"));

    // And an admin can hand it to somebody, which is how it gets an owner
    // again.
    let handed = boss
        .put_json("/api/v1/domains/lab/owner", json!({"owner": "mem"}))
        .await;
    assert_eq!(handed.status(), 204, "{:?}", handed.text().await);
}

/// Membership means nothing on a shared domain, so every mutation is refused
/// there - and named as a conflict with the domain's current state rather than
/// as a permission problem, since making it private is what comes first.
#[tokio::test]
async fn membership_is_refused_on_a_shared_domain() {
    let ctx = RestCtx::two_domains().await;
    let boss = ctx.as_user("boss").await;

    let refused = boss
        .put_json(
            "/api/v1/domains/open/members/mem",
            json!({"level": "editor"}),
        )
        .await;
    assert_eq!(refused.status(), 409, "{:?}", refused.text().await);
    let refused = boss.delete("/api/v1/domains/open/members/mem").await;
    assert_eq!(refused.status(), 409);
    let refused = boss
        .put_json("/api/v1/domains/open/owner", json!({"owner": "mem"}))
        .await;
    assert_eq!(refused.status(), 409);

    // And a principal nobody has an account for is an unprocessable body, not
    // a row left waiting for somebody to claim the name.
    ctx.make_private("lab", "keeper").await;
    let refused = boss
        .put_json(
            "/api/v1/domains/lab/members/ghost",
            json!({"level": "editor"}),
        )
        .await;
    assert_eq!(refused.status(), 422, "{:?}", refused.text().await);
    assert!(ctx.auth.domain_members("lab").await.unwrap().is_empty());

    // The owner route takes its principal in the BODY, where no path
    // segment folded it first, so a name that cannot be a login name at all
    // has to be answered the same way rather than as a server fault.
    for owner in ["", "  ", "ada lovelace"] {
        let refused = boss
            .put_json("/api/v1/domains/lab/owner", json!({"owner": owner}))
            .await;
        assert_eq!(
            refused.status(),
            422,
            "an owner of '{owner}' is an unprocessable body: {:?}",
            refused.text().await
        );
    }
    assert_eq!(
        ctx.auth
            .domain_visibility("lab")
            .await
            .unwrap()
            .expect("lab is private")
            .owner,
        "keeper",
        "and nothing was handed on"
    );
}

/// A domain can be registered private in one step, owned by whoever created
/// it. That is the personal-private-domain case: an account makes itself a
/// domain nobody else can see, without a second call that would leave it
/// shared in between.
#[tokio::test]
async fn a_domain_can_be_created_private_and_belongs_to_its_creator() {
    let ctx = RestCtx::two_domains().await;
    let boss = ctx.as_user("boss").await;

    let created = boss
        .post_json(
            "/api/v1/domains",
            json!({"mode": "virtual", "name": "vault", "private": true}),
        )
        .await;
    assert_eq!(created.status(), 201, "{:?}", created.text().await);
    assert_eq!(
        ctx.auth
            .domain_visibility("vault")
            .await
            .unwrap()
            .unwrap()
            .owner,
        "boss",
        "the creator owns it"
    );

    let out = ctx.as_user("out").await;
    let listed = out.get_json("/api/v1/domains").await.to_string();
    assert!(!listed.contains("vault"), "{listed}");
    assert_eq!(out.get("/api/v1/domains/vault/members").await.status(), 404);

    // The default is unchanged: a domain created without the flag is shared.
    let created = boss
        .post_json(
            "/api/v1/domains",
            json!({"mode": "virtual", "name": "attic"}),
        )
        .await;
    assert_eq!(created.status(), 201, "{:?}", created.text().await);
    assert!(ctx.auth.domain_visibility("attic").await.unwrap().is_none());
    let listed = out.get_json("/api/v1/domains").await.to_string();
    assert!(listed.contains("attic"), "{listed}");
}

/// The most valuable cell of this task's policy, asserted rather than inferred
/// from a shared helper: a logged-in STRANGER's mutations on a private domain
/// answer 404, not 403.
///
/// A 403 would confirm the domain exists, which is the whole of what a private
/// domain keeps. Each of the three is byte-compared against the answer a name
/// nobody registered gets, so the two cannot drift into differing wording
/// either.
#[tokio::test]
async fn a_stranger_mutating_a_hidden_domain_gets_the_unregistered_answer() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;

    let out = ctx.as_user("out").await;

    let hidden = out
        .put_json(
            "/api/v1/domains/lab/members/mem",
            json!({"level": "editor"}),
        )
        .await;
    let status = hidden.status();
    let hidden = hidden.text().await.unwrap();
    assert_eq!(status, 404, "{hidden}");
    let missing = out
        .put_json(
            "/api/v1/domains/ghost/members/mem",
            json!({"level": "editor"}),
        )
        .await;
    assert_eq!(missing.status(), 404);
    assert_eq!(
        hidden.replace("lab", "ghost"),
        missing.text().await.unwrap()
    );

    let hidden = out.delete("/api/v1/domains/lab/members/mem").await;
    let status = hidden.status();
    let hidden = hidden.text().await.unwrap();
    assert_eq!(status, 404, "{hidden}");
    let missing = out.delete("/api/v1/domains/ghost/members/mem").await;
    assert_eq!(missing.status(), 404);
    assert_eq!(
        hidden.replace("lab", "ghost"),
        missing.text().await.unwrap()
    );

    let hidden = out
        .put_json("/api/v1/domains/lab/owner", json!({"owner": "out"}))
        .await;
    let status = hidden.status();
    let hidden = hidden.text().await.unwrap();
    assert_eq!(status, 404, "{hidden}");
    let missing = out
        .put_json("/api/v1/domains/ghost/owner", json!({"owner": "out"}))
        .await;
    assert_eq!(missing.status(), 404);
    assert_eq!(
        hidden.replace("lab", "ghost"),
        missing.text().await.unwrap()
    );

    // Nothing was written by any of them.
    assert_eq!(
        ctx.auth.domain_members("lab").await.unwrap().len(),
        1,
        "the viewer invited by the fixture is still the only member"
    );
    assert_eq!(
        ctx.auth
            .domain_visibility("lab")
            .await
            .unwrap()
            .unwrap()
            .owner,
        "keeper"
    );
}

/// The owner cannot be named as a principal on the INVITE route either: a
/// membership row for the owner could only ever say less than the truth.
///
/// The DELETE side of this is refused by the handler and is tested beside the
/// leave; this side is the store's own refusal, which is what the brief asked
/// the route to carry, and it reaches the caller as a 409 rather than as the
/// 500 an unclassified store failure would be.
#[tokio::test]
async fn the_owner_cannot_be_invited_into_the_domain_it_owns() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mgr", MemberLevel::Manager).await;

    for who in ["mgr", "boss"] {
        let caller = ctx.as_user(who).await;
        let refused = caller
            .put_json(
                "/api/v1/domains/lab/members/keeper",
                json!({"level": "viewer"}),
            )
            .await;
        let status = refused.status();
        let body = refused.text().await.unwrap();
        assert_eq!(status, 409, "as {who}: {body}");
        assert!(
            body.contains("owner"),
            "the refusal names the route that changes who that is: {body}"
        );
    }
    assert_eq!(
        ctx.auth
            .domain_members("lab")
            .await
            .unwrap()
            .iter()
            .map(|m| m.principal.as_str())
            .collect::<Vec<_>>(),
        vec!["mgr"],
        "nothing was written"
    );
}

/// An invite naming an account this instance does not have, and one naming a
/// disabled account, are answered with the SAME words.
///
/// A domain manager is not an instance admin and cannot read `GET /users`, so
/// a refusal that said which of the two it was would be an account-existence
/// oracle assembled out of error messages: invite a name, read the answer,
/// learn whether somebody by that name has an account here and whether it is
/// switched off.
#[tokio::test]
async fn an_invite_never_says_whether_an_account_exists() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mgr", MemberLevel::Manager).await;
    // `mem` exists and is switched off; `ghost` was never an account.
    ctx.auth.set_disabled("mem", true).await.unwrap();

    let mgr = ctx.as_user("mgr").await;
    let mut answers = Vec::new();
    for principal in ["ghost", "mem"] {
        let refused = mgr
            .put_json(
                &format!("/api/v1/domains/lab/members/{principal}"),
                json!({"level": "editor"}),
            )
            .await;
        let status = refused.status();
        let body = refused.text().await.unwrap();
        assert_eq!(status, 422, "for {principal}: {body}");
        assert!(
            !body.contains(principal),
            "the answer does not even echo the name asked about: {body}"
        );
        assert!(
            !body.contains("disabled") && !body.contains("no such user"),
            "and never the store's own words: {body}"
        );
        answers.push(body);
    }
    assert_eq!(
        answers[0], answers[1],
        "an account that does not exist and one that is disabled are one answer"
    );
    assert!(ctx.auth.domain_members("lab").await.unwrap().len() == 1);

    // The same collapse on the transfer route, which resolves an account too.
    let boss = ctx.as_user("boss").await;
    let mut answers = Vec::new();
    for owner in ["ghost", "mem"] {
        let refused = boss
            .put_json("/api/v1/domains/lab/owner", json!({"owner": owner}))
            .await;
        assert_eq!(refused.status(), 422);
        answers.push(refused.text().await.unwrap());
    }
    assert_eq!(answers[0], answers[1]);
}

/// **A private domain's owner unregisters it over REST; a manager and a
/// stranger do not.**
///
/// `DELETE /domains/{domain}` was admin-only, which left the owner of a private
/// domain unable to end the domain they own. The rule now lives in the engine
/// and both surfaces read it: owner-of-private or instance admin, everybody
/// else refused with text naming who can - and a caller who may not see the
/// domain gets the 404 an unregistered name gets, never a 403 that would tell
/// them it is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_private_domains_owner_unregisters_it_over_rest() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mgr", MemberLevel::Manager).await;

    let stranger = ctx.as_user("out").await;
    let unseen = stranger.delete("/api/v1/domains/lab").await;
    assert_eq!(
        unseen.status(),
        404,
        "a caller who may not see it is told only that it is not there"
    );

    let manager = ctx.as_user("mgr").await;
    let refused = manager.delete("/api/v1/domains/lab").await;
    assert_eq!(refused.status(), 403, "a manager may not end the domain");
    let detail = refused.text().await.unwrap();
    assert!(
        detail.contains("admin") && detail.contains("owner"),
        "the refusal names who can: {detail}"
    );

    let owner = ctx.as_user("keeper").await;
    let removed = owner.delete("/api/v1/domains/lab").await;
    let status = removed.status();
    let body = removed.text().await.unwrap();
    assert_eq!(status, 200, "the owner's removal lands: {body}");
    assert!(body.contains("\"unregistered\":true"), "{body}");

    // The visibility record goes with the registration, so the name is free
    // and a domain re-added under it comes back shared rather than inheriting
    // a stranger's private domain.
    assert!(
        ctx.auth.domain_visibility("lab").await.unwrap().is_none(),
        "the acl row was swept"
    );
    assert!(
        ctx.auth.domain_members("lab").await.unwrap().is_empty(),
        "and the membership rows with it"
    );
}

/// A shared domain stays an admin's to unregister: the account that owns a
/// private domain elsewhere is an ordinary editor here, and is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_domain_stays_admin_only_over_rest() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;

    let editor = ctx.as_user("keeper").await;
    let refused = editor.delete("/api/v1/domains/open").await;
    assert_eq!(refused.status(), 403, "no owner concept on a shared domain");

    let boss = ctx.as_user("boss").await;
    let removed = boss.delete("/api/v1/domains/open").await;
    assert_eq!(removed.status(), 200, "an admin removes it");
}

/// **A virtual domain's engrams are not deleted over the JSON API without an
/// explicit `purge`.**
///
/// This route used to be admin-only, and the whole confirmation story sat in
/// the client. It is reachable by a private domain's owner now - a non-admin
/// principal - so the rule moved into the engine, where every surface reads it:
/// a virtual domain holding engrams is refused until the request says `purge`,
/// because its rows ARE the knowledge and there is no folder left to re-adopt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_virtual_domain_needs_purge_over_rest() {
    let ctx = RestCtx::two_domains().await;
    let boss = ctx.as_user("boss").await;
    let created = boss
        .post_json(
            "/api/v1/domains",
            json!({ "mode": "virtual", "name": "mind" }),
        )
        .await;
    assert_eq!(created.status(), 201, "the virtual domain is registered");
    // Owned by a plain instance editor, which is the principal this route only
    // started serving in this change.
    ctx.make_private("mind", "keeper").await;
    let owner = ctx.as_user("keeper").await;
    let written = owner
        .post_json(
            "/api/v1/domains/mind/engrams",
            json!({ "title": "Only Copy", "content": "# Only Copy\n\nNowhere else.\n" }),
        )
        .await;
    assert_eq!(written.status(), 201, "and it holds an engram");

    let refused = owner.delete("/api/v1/domains/mind").await;
    let status = refused.status();
    let detail = refused.text().await.unwrap();
    assert_eq!(
        status, 409,
        "a virtual domain is a conflict, not a 403: {detail}"
    );
    assert!(
        detail.contains("purge"),
        "the refusal names the flag: {detail}"
    );
    let still: serde_json::Value = owner.get_json("/api/v1/domains").await;
    assert!(
        still.to_string().contains("mind"),
        "and nothing was removed: {still}"
    );

    let removed = owner.delete("/api/v1/domains/mind?purge=true").await;
    let status = removed.status();
    let body = removed.text().await.unwrap();
    assert_eq!(status, 200, "with purge it lands: {body}");
    assert!(body.contains("\"files_kept\":false"), "{body}");
}

/// A file domain is never affected by `purge`: its files are not deleted by a
/// removal at all, so there is nothing to confirm and the flag is inert.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_domain_needs_no_purge_over_rest() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    let owner = ctx.as_user("keeper").await;
    let removed = owner.delete("/api/v1/domains/lab").await;
    let status = removed.status();
    let body = removed.text().await.unwrap();
    assert_eq!(status, 200, "no purge is asked for: {body}");
    assert!(body.contains("\"files_kept\":true"), "{body}");
}

/// Who is drafting in a domain is the coordination view of whoever holds it.
///
/// A member writing into a reviewing domain writes into their own draft, and
/// nobody else can read it. What the domain's owner can know is that somebody
/// is holding something and how much - which is what makes it possible to ask
/// them about it - and that is the whole of what this route answers. An
/// instance admin gets it too, for the same reason they may end the domain.
#[tokio::test]
async fn the_owner_sees_per_actor_counts_and_a_member_gets_403() {
    let ctx = RestCtx::a_reviewing_team_domain().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Editor).await;

    let mem = ctx.as_user("mem").await;
    for title in ["Fresh", "Second"] {
        let written = mem
            .post_json(
                "/api/v1/domains/lab/engrams",
                json!({"title": title, "content": format!("# {title}\n")}),
            )
            .await;
        assert_eq!(written.status(), 201, "{:?}", written.text().await);
    }

    let owner = ctx.as_user("keeper").await;
    assert_eq!(
        owner.get_json("/api/v1/domains/lab/drafts").await,
        json!({ "actors": [{ "actor": "mem", "entries": 2 }] }),
        "the owner is told who is drafting here and how much"
    );
    let boss = ctx.as_user("boss").await;
    assert_eq!(
        boss.get_json("/api/v1/domains/lab/drafts").await["actors"][0]["actor"],
        json!("mem"),
        "and so is an instance admin"
    );

    // A member is not refused their own drafts - those are in the domain's
    // status - but the question "who else" is not theirs to ask.
    assert_eq!(mem.get("/api/v1/domains/lab/drafts").await.status(), 403);
    // And a stranger is told what a stranger is always told about a domain
    // they may not see.
    let out = ctx.as_user("out").await;
    assert_eq!(out.get("/api/v1/domains/lab/drafts").await.status(), 404);
}

/// Counts, and nothing that would let the counts be read as the work.
///
/// A draft is unshared by definition: its author has not decided it is ready,
/// and a coordination view that leaked a path or a line of it would make
/// "private draft" a promise the product does not keep.
#[tokio::test]
async fn the_drafts_route_never_returns_a_path_or_content() {
    let ctx = RestCtx::a_reviewing_team_domain().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mem", MemberLevel::Editor).await;

    let mem = ctx.as_user("mem").await;
    let written = mem
        .post_json(
            "/api/v1/domains/lab/engrams",
            json!({
                "title": "Quarterly numbers",
                "content": "# Quarterly numbers\n\n- [fact] revenue fell by a third #t\n",
            }),
        )
        .await;
    assert_eq!(written.status(), 201, "{:?}", written.text().await);

    let body = ctx
        .as_user("keeper")
        .await
        .get_text("/api/v1/domains/lab/drafts", 200)
        .await;
    for secret in [
        "quarterly-numbers",
        "Quarterly numbers",
        ".md",
        "revenue fell",
        "permalink",
        "path",
    ] {
        assert!(
            !body.contains(secret),
            "a count is not a disclosure, and {secret} is in the answer: {body}"
        );
    }
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        json!({ "actors": [{ "actor": "mem", "entries": 1 }] }),
        "what it does carry is a name and a number: {body}"
    );
}

/// `open`, shared, beside `hush-lab`, private under `keeper`, whose MANIFEST
/// declares `domain_name: team-secret` and whose registration carries the
/// machine-local alias `old-secret`. The local name is one no other text in
/// the fixture contains, so a body naming it is a body that leaked it.
async fn a_private_domain_with_other_names() -> RestCtx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig {
        auth: Some(AuthConfig {
            anonymous: Some(false),
            ..AuthConfig::default()
        }),
        service: Some(ServiceConfig {
            response_format: Some(ResponseFormat::Json),
            ..ServiceConfig::default()
        }),
        ..GlobalConfig::default()
    };
    for (name, manifest_text) in [
        ("open", manifest("open")),
        (
            "hush-lab",
            crystalline_core::manifest_template("team-secret", "2026-01-01"),
        ),
    ] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("MANIFEST.md"), manifest_text).unwrap();
        std::fs::write(
            dir.join("notes.md"),
            engram("Notes", "notes", "Plain notes."),
        )
        .unwrap();
        let mut entry = DomainEntry::file(dir);
        if name == "hush-lab" {
            entry.aliases = vec!["old-secret".to_string()];
        }
        cfg.domains.insert(name.to_string(), entry);
    }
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
        .with_origins_dir(root.join("origins"))
        .with_token_store_dir(root.join("tokens"))
        .with_state_dir(root.join("state")),
    );
    engine.sync(None).await.unwrap();
    let auth = Arc::new(AuthStore::open(&root.join("web-auth.db")).await.unwrap());
    for name in ["keeper", "out"] {
        auth.add_user(name, name, None, Role::Editor, "s3cret")
            .await
            .unwrap();
    }
    auth.set_domain_visibility("hush-lab", true, "keeper")
        .await
        .unwrap();
    let addr = serve(engine.clone(), auth.clone());
    RestCtx {
        addr,
        auth,
        engine,
        _tmp: tmp,
    }
}

/// A caller who may not see a private domain gets, for its canonical name and
/// for its alias, what a name nobody registered gets: the same status and the
/// same body but for the name they typed, which is echoed back, and never the
/// local name or a spelling they did not type. The owner reaches it by all
/// three names.
#[tokio::test]
async fn an_alias_of_a_hidden_domain_answers_like_an_unknown_name() {
    let ctx = a_private_domain_with_other_names().await;
    let out = ctx.as_user("out").await;
    let spellings = ["hush-lab", "team-secret", "old-secret", "never-registered"];

    for route in ["tree", "manifest", "engrams/notes", "attachments"] {
        let answer = |typed: &'static str| {
            let out = out.clone();
            async move {
                let resp = out.get(&format!("/api/v1/domains/{typed}/{route}")).await;
                (resp.status(), resp.text().await.unwrap())
            }
        };
        let (unknown_status, unknown) = answer("never-registered").await;
        assert_eq!(unknown_status, 404, "{route}: {unknown}");
        for typed in ["team-secret", "old-secret"] {
            let (status, body) = answer(typed).await;
            assert_eq!(status, unknown_status, "{route} {typed}: {body}");
            assert_eq!(
                body.replace(typed, "<typed>"),
                unknown.replace("never-registered", "<typed>"),
                "{route}: {typed} answers like a name nobody registered"
            );
            for other in spellings.iter().filter(|s| **s != typed) {
                assert!(
                    !body.contains(other),
                    "{route} {typed} names {other}: {body}"
                );
            }
        }
    }

    let keeper = ctx.as_user("keeper").await;
    for typed in ["hush-lab", "team-secret", "old-secret"] {
        let tree = keeper
            .get_json(&format!("/api/v1/domains/{typed}/tree"))
            .await;
        assert_eq!(tree["domain"], "hush-lab", "{typed}: {tree}");
        keeper
            .get_text(&format!("/api/v1/domains/{typed}/manifest"), 200)
            .await;
    }
}

/// Over REST the same list refuses the same writes with the same sentence.
#[tokio::test]
async fn an_editor_off_its_write_list_is_refused_over_rest_with_the_sentence() {
    let ctx = RestCtx::two_domains().await;
    ctx.auth
        .set_write_list("out", &["lab".to_string()])
        .await
        .unwrap();
    let out = ctx.as_user("out").await;
    let refused = out
        .post_json(
            "/api/v1/domains/open/engrams",
            json!({"title": "Fresh", "content": "# Fresh\n"}),
        )
        .await;
    assert_eq!(refused.status(), 403);
    let body = refused.text().await.unwrap();
    assert!(
        body.contains(
            "'open' is not on the write list of 'out'; an instance admin changes it with crystalline users writes"
        ),
        "{body}"
    );
    let written = out
        .post_json(
            "/api/v1/domains/lab/engrams",
            json!({"title": "Fresh", "content": "# Fresh\n"}),
        )
        .await;
    assert!(written.status().is_success(), "{:?}", written.text().await);
    let read = out.get_json("/api/v1/domains/open/engrams/alpha").await;
    assert!(read.is_object(), "reads are unchanged");
}

/// An admin off its list renames nothing, sets no policy, saves no MANIFEST,
/// privatizes nothing and imports nothing there: the raw admin-only routes
/// carry the cap too.
#[tokio::test]
async fn an_admin_off_its_write_list_cannot_rename_set_policies_or_manage_the_domain() {
    let ctx = RestCtx::two_domains().await;
    ctx.auth
        .set_write_list("boss", &["lab".to_string()])
        .await
        .unwrap();
    let boss = ctx.as_user("boss").await;
    let sentence = "'open' is not on the write list of 'boss'; an instance admin changes it with crystalline users writes";
    let answers = [
        boss.patch_json(
            "/api/v1/domains/open/manifest",
            json!({"sharing": "direct"}),
        )
        .await,
        boss.post_json("/api/v1/domains/open/rename", json!({"name": "opened"}))
            .await,
        boss.put_json(
            "/api/v1/domains/open/manifest",
            json!({"markdown": "# open\n"}),
        )
        .await,
        boss.put_json("/api/v1/domains/open/visibility", json!({"private": true}))
            .await,
        boss.post_json("/api/v1/domains/open/archive/import", json!({}))
            .await,
    ];
    for answer in answers {
        assert_eq!(answer.status(), 403);
        let body = answer.text().await.unwrap();
        assert!(body.contains(sentence), "{body}");
    }
    // The listed domain is still the admin's.
    let set = boss
        .patch_json("/api/v1/domains/lab/manifest", json!({"sharing": "direct"}))
        .await;
    assert_eq!(set.status(), 200, "{:?}", set.text().await);
}

/// An admin whose write list names only `other` is told a domain does not
/// exist when it names one that does not, not the write-list sentence: the
/// MANIFEST save and the archive import look the domain up first.
#[tokio::test]
async fn an_unknown_domain_is_named_before_the_write_list_on_the_manifest_save_and_the_import() {
    let ctx = RestCtx::two_domains().await;
    ctx.auth
        .set_write_list("boss", &["other".to_string()])
        .await
        .unwrap();
    let boss = ctx.as_user("boss").await;
    let answers = [
        boss.put_json(
            "/api/v1/domains/ghost/manifest",
            json!({"markdown": "# ghost\n"}),
        )
        .await,
        boss.post_json("/api/v1/domains/ghost/archive/import", json!({}))
            .await,
    ];
    for answer in answers {
        assert_eq!(answer.status(), 404);
        let body = answer.text().await.unwrap();
        assert!(!body.contains("write list"), "{body}");
        assert!(body.contains("ghost"), "{body}");
    }
}

const MANAGER_RULE: &str =
    "only a manager of 'lab', its owner or an instance admin may change `read_only`";

/// Switching read_only on is a manager's (decision D10), on every REST
/// surface that can change the MANIFEST. An editor of the domain is refused
/// by the policies PATCH and the engram save with the manager rule, and by
/// the MANIFEST editor's PUT with the rule for the whole save; a viewer is
/// refused too; the owner and an instance admin succeed.
#[tokio::test]
async fn only_the_owner_or_an_admin_switches_read_only_on_over_rest() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mgr", MemberLevel::Editor).await;
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;
    let path = ctx._tmp.path().join("lab/MANIFEST.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let switched = before.replacen("\n---\n", "\nread_only: on\n---\n", 1);
    let on = json!({ "read_only": "on" });
    let off = json!({ "read_only": "off" });

    let editor = ctx.as_user("mgr").await;
    let patch = editor
        .patch_json("/api/v1/domains/lab/manifest", on.clone())
        .await;
    assert_eq!(patch.status(), 403);
    assert!(patch.text().await.unwrap().contains(MANAGER_RULE));
    let detail = editor.get("/api/v1/domains/lab/engrams/manifest").await;
    let etag = detail.headers()["etag"].to_str().unwrap().to_string();
    let save = editor
        .request(reqwest::Method::PUT, "/api/v1/domains/lab/engrams/manifest")
        .header("if-match", &etag)
        .json(&json!({ "content": switched }))
        .send()
        .await
        .unwrap();
    assert_eq!(save.status(), 403);
    assert!(save.text().await.unwrap().contains(MANAGER_RULE));
    let read = editor.get("/api/v1/domains/lab/manifest").await;
    let manifest_etag = read.headers()["etag"].to_str().unwrap().to_string();
    let put = editor
        .request(reqwest::Method::PUT, "/api/v1/domains/lab/manifest")
        .header("if-match", &manifest_etag)
        .json(&json!({ "markdown": switched }))
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 403);
    assert!(
        put.text().await.unwrap().contains(LAB_MANIFEST_RULE),
        "the whole MANIFEST save is a manager's"
    );

    let viewer = ctx.as_user("mem").await;
    let patch = viewer
        .patch_json("/api/v1/domains/lab/manifest", on.clone())
        .await;
    assert_eq!(patch.status(), 403);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        before,
        "nothing was written"
    );

    let owner = ctx.as_user("keeper").await;
    let set = owner
        .patch_json("/api/v1/domains/lab/manifest", on.clone())
        .await;
    assert_eq!(set.status(), 200, "{:?}", set.text().await);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("read_only: on"),
        "the owner's switch-on reached the MANIFEST"
    );
    // On the locked domain an editor restating `on` still gets the owner
    // rule, not the unlock refusal, and nothing is written.
    let locked = std::fs::read_to_string(&path).unwrap();
    let restate = editor
        .patch_json("/api/v1/domains/lab/manifest", on.clone())
        .await;
    assert_eq!(restate.status(), 403);
    assert!(restate.text().await.unwrap().contains(MANAGER_RULE));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        locked,
        "the MANIFEST is byte-identical"
    );
    let unset = owner
        .patch_json("/api/v1/domains/lab/manifest", off.clone())
        .await;
    assert_eq!(unset.status(), 200, "{:?}", unset.text().await);

    let boss = ctx.as_user("boss").await;
    let read = boss.get("/api/v1/domains/lab/manifest").await;
    let manifest_etag = read.headers()["etag"].to_str().unwrap().to_string();
    let now = std::fs::read_to_string(&path).unwrap();
    // The owner's switch-off may have written `read_only: off` or removed the
    // key; either way the admin's text says on.
    let on_text = if now.contains("read_only:") {
        now.replace("read_only: off", "read_only: on")
    } else {
        now.replacen("\n---\n", "\nread_only: on\n---\n", 1)
    };
    let put = boss
        .request(reqwest::Method::PUT, "/api/v1/domains/lab/manifest")
        .header("if-match", &manifest_etag)
        .json(&json!({ "markdown": on_text }))
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 200, "{:?}", put.text().await);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("read_only: on")
    );
}

/// Who may search accounts, and what each may find: a domain a caller may not
/// see is 404 before anything else, a member below manager is 403, a manager
/// finds people by name but never by email, an admin also by a whole address,
/// names fold case and accents, disabled accounts are left out, and each hit
/// says whether it is already in the domain.
#[tokio::test]
async fn the_account_search_obeys_the_member_management_gate() {
    let ctx = RestCtx::two_domains().await;
    ctx.make_private("lab", "keeper").await;
    ctx.add_member("lab", "mgr", MemberLevel::Manager).await;
    ctx.add_member("lab", "mem", MemberLevel::Viewer).await;
    ctx.auth
        .add_user(
            "zoe",
            "Zoë Müller",
            Some("zoe@example.com"),
            Role::Editor,
            "s3cret",
        )
        .await
        .unwrap();
    ctx.auth
        .add_user("zed", "Zed Gone", None, Role::Editor, "s3cret")
        .await
        .unwrap();
    ctx.auth.set_disabled("zed", true).await.unwrap();
    ctx.add_member("lab", "zoe", MemberLevel::Viewer).await;

    let names = |body: &serde_json::Value| -> Vec<String> {
        body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap().to_string())
            .collect()
    };

    // 404 for a stranger, the same words as a domain nobody registered.
    let out = ctx.as_user("out").await;
    let hidden = out
        .get_text("/api/v1/accounts/search?q=zo&domain=lab", 404)
        .await;
    let ghost = out
        .get_text("/api/v1/accounts/search?q=zo&domain=ghost", 404)
        .await;
    assert_eq!(hidden.replace("lab", "X"), ghost.replace("ghost", "X"));
    // 403 for a member who sees the domain and may not manage it.
    let mem = ctx.as_user("mem").await;
    mem.get_text("/api/v1/accounts/search?q=zo&domain=lab", 403)
        .await;
    // Without a domain, admins only; the anonymous tier has no account.
    mem.get_text("/api/v1/accounts/search?q=zo", 403).await;
    ctx.as_anonymous()
        .get_text("/api/v1/accounts/search?q=zo&domain=lab", 401)
        .await;

    // A manager finds by folded name, and sees who is a member already.
    let mgr = ctx.as_user("mgr").await;
    let body = mgr
        .get_json("/api/v1/accounts/search?q=MULLER&domain=lab")
        .await;
    assert_eq!(names(&body), ["zoe"]);
    assert_eq!(body["results"][0]["display"], "Zoë Müller");
    assert_eq!(body["results"][0]["member"], true);
    let body = mgr
        .get_json("/api/v1/accounts/search?q=ller&domain=lab")
        .await;
    assert!(names(&body).is_empty(), "no prefix inside a word: {body}");
    // An email address finds nobody for a manager, and an admin only by the
    // whole address.
    let body = mgr
        .get_json("/api/v1/accounts/search?q=zoe%40example.com&domain=lab")
        .await;
    assert!(names(&body).is_empty(), "{body}");
    let boss = ctx.as_user("boss").await;
    let body = boss
        .get_json("/api/v1/accounts/search?q=zoe%40example.com&domain=lab")
        .await;
    assert_eq!(names(&body), ["zoe"]);
    let body = boss
        .get_json("/api/v1/accounts/search?q=zoe%40example")
        .await;
    assert!(names(&body).is_empty(), "{body}");
    // The owner counts as a member; a non-member does not.
    let body = boss
        .get_json("/api/v1/accounts/search?q=ke&domain=lab")
        .await;
    assert_eq!(body["results"][0]["member"], true, "{body}");
    let body = boss
        .get_json("/api/v1/accounts/search?q=ou&domain=lab")
        .await;
    assert_eq!(body["results"][0]["name"], "out");
    assert_eq!(body["results"][0]["member"], false);
    // Disabled accounts are left out, and one character answers empty.
    let body = boss.get_json("/api/v1/accounts/search?q=ze").await;
    assert!(names(&body).is_empty(), "{body}");
    let body = boss.get_json("/api/v1/accounts/search?q=z").await;
    assert!(names(&body).is_empty(), "{body}");
}

/// At most ten accounts, by name, and at most sixty searches a minute per
/// caller: the next is 429 with a sentence and a `Retry-After`.
#[tokio::test]
async fn the_account_search_is_capped_and_rate_limited() {
    let ctx = RestCtx::two_domains().await;
    for i in 0..12 {
        ctx.auth
            .add_user(&format!("pal{i:02}"), "Pal", None, Role::Viewer, "s3cret")
            .await
            .unwrap();
    }
    let boss = ctx.as_user("boss").await;
    let body = boss.get_json("/api/v1/accounts/search?q=pal").await;
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 10);
    assert_eq!(results[0]["name"], "pal00");
    assert_eq!(results[9]["name"], "pal09");

    for _ in 1..60 {
        boss.get_json("/api/v1/accounts/search?q=pal").await;
    }
    let refused = boss.get("/api/v1/accounts/search?q=pal").await;
    assert_eq!(refused.status(), 429);
    assert!(refused.headers().contains_key("retry-after"));
    let text = refused.text().await.unwrap();
    assert!(text.contains("too many account searches"), "{text}");
    // Another caller has a budget of its own.
    let keeper = ctx.as_user("keeper").await;
    keeper.get_text("/api/v1/accounts/search?q=pal", 403).await;
}

/// An agent is never a person: the account search finds no agent, whatever
/// the query, because agents live in their own table.
#[tokio::test]
async fn an_agent_never_appears_in_the_account_search() {
    let ctx = RestCtx::two_domains().await;
    ctx.auth
        .add_user("nina", "Nina", None, Role::Editor, "s3cret")
        .await
        .unwrap();
    ctx.auth
        .add_agent(
            "nightly",
            Some("Nightly runner"),
            crystalline_service::rest::AgentLoops::Both,
            "boss",
            "",
            crystalline_service::rest::AGENT_TOKEN_DEFAULT_TTL_SECS,
        )
        .await
        .unwrap();
    let boss = ctx.as_user("boss").await;
    for q in ["ni", "nightly", "Nightly%20runner", "runner"] {
        let body = boss
            .get_json(&format!("/api/v1/accounts/search?q={q}"))
            .await;
        assert!(
            !body.to_string().contains("nightly"),
            "an agent showed up for {q}: {body}"
        );
    }
    let body = boss.get_json("/api/v1/accounts/search?q=ni").await;
    assert_eq!(body["results"][0]["name"], "nina", "{body}");
}
