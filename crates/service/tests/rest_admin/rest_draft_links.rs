//! The draft share-link surface, end to end over the production HTTP router:
//! minting a link on one's own draft, handing it to somebody, what they can do
//! with it, and what the rest of the instance still refuses to tell them.
//!
//! Served rather than driven through the engine, because who somebody is is
//! resolved at the door here: the session names the account, and the scope,
//! the actor, the drafts in range and the grants that widen them all follow
//! from that one resolution. A test that called the engine directly would be
//! asserting about a caller the door never produced.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use crystalline_core::config::{
    AuthConfig, DomainEntry, GlobalConfig, ResponseFormat, ReviewMode, ServiceConfig,
};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::daemon::http_router;
use crystalline_service::rest::{AuthStore, MemberLevel, Role};
use crystalline_service::{Engine, Scope};

const MANIFEST: &str = "---\ntype: manifest\ntitle: team\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# team\n\n## Scope\n\n- Everything the team knows\n\n## When to Use\n\n- Route here for team questions\n";

/// A whole engram document, so a save driven with it reaches the resolution
/// this test is about rather than stopping at the parse gate in front of it.
const CAROLS_EDIT: &str = "---\ntype: engram\ntitle: Fresh\npermalink: fresh\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Fresh\n\ncarol was here\n";

const PLAN: &str = "---\ntype: engram\ntitle: Plan\npermalink: plan\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Plan\n\nWhat the team agreed.\n";

/// A served instance with one file domain, `team`, in review mode.
struct Fixture {
    addr: std::net::SocketAddr,
    engine: Arc<Engine>,
    /// The accounts database the router reads, so a test can change what an
    /// account may see without going through an admin screen this fixture has
    /// no admin for.
    auth: Arc<AuthStore>,
    /// The instance root, so a test can look at the overlay tree itself: some
    /// of what these routes must NOT do is only visible on disk, as a
    /// deletion marker that was never written.
    root: std::path::PathBuf,
    /// Held for the test's duration: every successful write marks its domain
    /// pending under the state directory, which this redirects into a scratch
    /// home. See `crate::support::ScratchStateDir`.
    _state: crate::support::ScratchStateDir,
    _tmp: tempfile::TempDir,
}

async fn serve() -> Fixture {
    let state = crate::support::ScratchStateDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let dir = root.join("team");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("MANIFEST.md"), MANIFEST).unwrap();
    std::fs::write(dir.join("plan.md"), PLAN).unwrap();
    // Two files the team reviewed, so a test can ask what a join may do to
    // somebody else's attachments as well as to its own.
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("assets/shared.png"), b"the team's picture").unwrap();
    std::fs::write(dir.join("assets/other.png"), b"another of the team's").unwrap();

    let mut entry = DomainEntry::file(dir);
    entry.review = Some(ReviewMode::Overlay);
    let mut cfg = GlobalConfig {
        domains_root: Some(root.join("domains-root")),
        auth: Some(AuthConfig {
            mcp: Some(true),
            oauth: Some(false),
            ..AuthConfig::default()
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

    let auth = Arc::new(AuthStore::open(&root.join("web-auth.db")).await.unwrap());
    for (name, role) in [
        ("alice", Role::Editor),
        ("bob", Role::Editor),
        ("carol", Role::Editor),
        ("dave", Role::Editor),
        ("vera", Role::Viewer),
        ("root", Role::Admin),
    ] {
        auth.add_user(name, name, None, role, "pw12345678")
            .await
            .unwrap();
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
    Fixture {
        addr,
        engine,
        auth,
        root,
        _state: state,
        _tmp: tmp,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// One signed-in browser: its cookie and its CSRF token.
struct Session {
    cookie: String,
    csrf: String,
}

async fn login(addr: std::net::SocketAddr, name: &str) -> Session {
    let resp = client()
        .post(format!("http://{addr}/api/v1/auth/login"))
        .json(&serde_json::json!({"name": name, "password": "pw12345678"}))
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
    Session {
        cookie,
        csrf: body["csrf"].as_str().unwrap().to_string(),
    }
}

impl Session {
    fn request(
        &self,
        addr: std::net::SocketAddr,
        method: reqwest::Method,
        path: &str,
    ) -> reqwest::RequestBuilder {
        client()
            .request(method, format!("http://{addr}{path}"))
            .header("cookie", format!("fluid_session={}", self.cookie))
            .header("x-csrf-token", &self.csrf)
    }
}

impl Fixture {
    /// One account's draft of a fresh page, written through the engine as the
    /// account the door would have resolved. The page exists in nobody else's
    /// view at all, which is the state every test here starts from.
    async fn draft(&self, account: &str, title: &str, body: &str) -> String {
        let params = crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "team".to_string(),
            title: title.to_string(),
            content: Some(body.to_string()),
            folder: None,
            engram_type: None,
            tags: vec!["team".to_string()],
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        };
        let receipt = self
            .engine
            .write_engram_as(
                &params,
                None,
                &Scope::User {
                    account: account.to_string(),
                    admin: false,
                },
            )
            .await
            .expect("the draft lands in that account's overlay");
        assert_eq!(receipt["draft"], serde_json::json!(true), "{receipt}");
        receipt["path"].as_str().unwrap().to_string()
    }

    /// One account's own read of an engram, as the door resolved them.
    async fn reads(&self, session: &Session, permalink: &str) -> serde_json::Value {
        let resp = session
            .request(
                self.addr,
                reqwest::Method::GET,
                &format!("/api/v1/domains/team/engrams/{permalink}"),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "reading '{permalink}'");
        resp.json().await.unwrap()
    }

    /// Mint a link on `owner`'s draft of `path` that stops working at
    /// `expires_at` (RFC 3339), as `owner`.
    async fn mint_until(
        &self,
        session: &Session,
        path: &str,
        expires_at: &str,
    ) -> serde_json::Value {
        let resp = session
            .request(
                self.addr,
                reqwest::Method::POST,
                "/api/v1/domains/team/draft-links",
            )
            .json(&serde_json::json!({"path": path, "expires_at": expires_at}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "minting a link with a window on it");
        resp.json().await.unwrap()
    }

    /// Mint a link on `owner`'s draft of `path`, as `owner`.
    async fn mint(&self, session: &Session, path: &str) -> serde_json::Value {
        let resp = session
            .request(
                self.addr,
                reqwest::Method::POST,
                "/api/v1/domains/team/draft-links",
            )
            .json(&serde_json::json!({"path": path}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "minting a link on one's own draft");
        resp.json().await.unwrap()
    }
}

/// Taking a live credential back is never harder than it was to mint it.
///
/// An author who has been demoted - she left the team, her role was lowered -
/// keeps one right over the links she minted: ending them. The alternative is
/// a grant nobody alive can close, since the row is hers and the draft is
/// hers, and the only other ways out are folding the draft or unregistering
/// the domain. An admin may close one too, which is the third party a
/// departed author's live link needs; everybody else meets the same not-found
/// somebody else's link has always answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_demoted_author_takes_her_own_link_back_and_a_stranger_never_can() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let author = login(f.addr, "alice").await;
    let hers = f.mint(&author, &path).await["id"].as_i64().unwrap();
    let second = f.mint(&author, &path).await["id"].as_i64().unwrap();

    // Alice leaves the team and is demoted. She may write nothing anywhere any
    // more - and the link she handed out is still opening her unfolded work.
    f.auth.set_role("alice", Role::Viewer).await.unwrap();
    let alice = login(f.addr, "alice").await;
    let refused_write = alice
        .request(
            f.addr,
            reqwest::Method::POST,
            "/api/v1/domains/team/draft-links",
        )
        .json(&serde_json::json!({"path": path}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused_write.status(),
        403,
        "a viewer mints nothing: {:?}",
        refused_write.text().await
    );

    let revoked = alice
        .request(
            f.addr,
            reqwest::Method::DELETE,
            &format!("/api/v1/draft-links/{hers}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        revoked.status(),
        204,
        "her own link is hers to end whatever her role is now: {:?}",
        revoked.text().await
    );

    // Somebody else's link is still not a thing a stranger may touch, or ask
    // about: the 404 an invented id answers.
    let bob = login(f.addr, "bob").await;
    let stranger = bob
        .request(
            f.addr,
            reqwest::Method::DELETE,
            &format!("/api/v1/draft-links/{second}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(stranger.status(), 404, "and it is hers, not his");

    // An admin is the third party who can close one when the author is gone.
    let root = login(f.addr, "root").await;
    let swept = root
        .request(
            f.addr,
            reqwest::Method::DELETE,
            &format!("/api/v1/draft-links/{second}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        swept.status(),
        204,
        "an admin closes a live link on this instance: {:?}",
        swept.text().await
    );
}

/// The whole arc in one test: an author mints a link on their own draft, hands
/// it to somebody, and that person - and only that person - opens it.
///
/// The three properties that make a share-link safe to hand out at all are
/// here, in the order somebody meets them: the draft is invisible to the
/// stranger before the link, the first account to present the link binds it,
/// and a second account presenting the same link is told exactly what an
/// invented one is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_author_mints_and_a_stranger_binds() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    f.auth.set_display("alice", Some("Alice A")).await.unwrap();
    f.auth.set_display("bob", Some("Bob B")).await.unwrap();
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let carol = login(f.addr, "carol").await;

    // Before the link, the page is not bob's to read at all.
    let unseen = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(unseen.status(), 404, "an unshared draft is nobody else's");

    let minted = f.mint(&alice, &path).await;
    let token = minted["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("dl_"), "{minted}");

    let accepted: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(accepted["owner"], serde_json::json!("alice"), "{accepted}");
    assert_eq!(accepted["owner_display"], "Alice A", "{accepted}");
    assert_eq!(accepted["path"], serde_json::json!(path), "{accepted}");
    assert_eq!(accepted["editable"], serde_json::json!(true), "{accepted}");
    assert!(
        accepted["content"]
            .as_str()
            .unwrap()
            .contains("A page only alice has"),
        "the draft itself comes with the grant: {accepted}"
    );

    // Carol has the same link - forwarded, guessed, found - and it is dead.
    let forwarded = carol
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        forwarded.status(),
        404,
        "a link is for one account, and it was bob who opened it"
    );

    // And alice can see who holds it, and take it back.
    let listed: serde_json::Value = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            &format!("/api/v1/domains/team/draft-links?path={path}"),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed[0]["grantee"], serde_json::json!("bob"), "{listed}");
    assert_eq!(listed[0]["grantee_display"], "Bob B", "{listed}");
    assert!(
        listed[0].get("token").is_none(),
        "and the link itself is never readable again: {listed}"
    );

    let id = minted["id"].as_i64().unwrap();
    let revoked = alice
        .request(
            f.addr,
            reqwest::Method::DELETE,
            &format!("/api/v1/draft-links/{id}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 204);
    let after = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), 404, "a revoked link opens nothing");
}

/// Sharing is the author's to do, and nobody else's.
///
/// The 404 is deliberately the same answer whether nobody is drafting at that
/// path or somebody else is: whose drafts exist is exactly what a domain in
/// review mode does not say, and a mint route that answered differently would
/// be a way to ask.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_author_mint_is_404() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let bob = login(f.addr, "bob").await;

    let refused = bob
        .request(
            f.addr,
            reqwest::Method::POST,
            "/api/v1/domains/team/draft-links",
        )
        .json(&serde_json::json!({"path": path}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 404, "bob is not drafting there");

    let nothing = bob
        .request(
            f.addr,
            reqwest::Method::POST,
            "/api/v1/domains/team/draft-links",
        )
        .json(&serde_json::json!({"path": "nobody-drafts-this.md"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        nothing.status(),
        404,
        "and a path nobody is drafting answers exactly the same"
    );
}

/// A viewer opens the draft and cannot type in it, and is told why by the
/// server rather than by a greyed-out button.
///
/// Reading somebody's wording is exactly what a viewer account is for, so the
/// link binds whatever the role; editing is the domain's ordinary write gate,
/// which a viewer does not pass. Both halves are here because the interesting
/// case is that they differ.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewer_role_grantee_opens_read_only_with_a_reason() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let vera = login(f.addr, "vera").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();

    let accepted: serde_json::Value = vera
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(accepted["editable"], serde_json::json!(false), "{accepted}");
    let reason = accepted["reason"].as_str().unwrap();
    assert!(
        reason.contains("viewer") && reason.contains("editor access"),
        "the reason names what she holds and what would change it: {reason}"
    );
    assert!(
        accepted["content"]
            .as_str()
            .unwrap()
            .contains("A page only alice has"),
        "and she has the draft to read: {accepted}"
    );

    let refused = vera
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused.status(),
        403,
        "and cannot join what she may not edit"
    );
}

/// The reason a write list gives for a read-only draft names the list and who
/// changes it, in the words the CLI command carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_list_grantee_opens_read_only_with_the_list_named() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    f.auth
        .set_write_list("bob", &["other".to_string()])
        .await
        .unwrap();
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(accepted["editable"], serde_json::json!(false), "{accepted}");
    let reason = accepted["reason"].as_str().unwrap();
    assert!(
        reason.contains(
            "you are reading this draft: 'team' is not on the write list of 'bob'; an instance \
             admin changes it with crystalline users writes"
        ),
        "the reason names the list and who changes it: {reason}"
    );
}

/// The grant widens one path and nothing else.
///
/// The property the whole mode rests on, asserted from the one direction that
/// could quietly lose it: a grantee's search, listing and ordinary read are
/// exactly what they were before the link. Links are the only cross-overlay
/// visibility there is, and they are reached through the link surface alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grantees_search_still_excludes_the_owners_draft() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f
        .draft("alice", "Fresh", "A distinctive marmalade sentence.")
        .await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200, "bob holds the grant");

    let found: serde_json::Value = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/search?q=marmalade&mode=text",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        found["hits"].as_array().map(|h| h.len()),
        Some(0),
        "a granted draft is not in the grantee's search: {found}"
    );

    let listed: serde_json::Value = bob
        .request(f.addr, reqwest::Method::GET, "/api/v1/domains/team/engrams")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let text = listed.to_string();
    assert!(
        !text.contains("fresh"),
        "nor in his listing of the domain: {text}"
    );

    // The granted path itself IS readable, and only it: that is the one
    // widening a link makes, and it is asserted in full by
    // `a_granted_read_answers_the_draft_and_names_whose`. What matters here is
    // that it is the exception rather than the rule - the search and the
    // listing above went on saying nothing.
    let read: serde_json::Value = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        read["draft_owner"],
        serde_json::json!("alice"),
        "the granted path answers her draft, named as hers: {read}"
    );

    // Alice's own view is untouched by any of it.
    let hers = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(hers.status(), 200, "while it is still her draft to read");
}

/// Seeing a draft and editing it are two states, and a write proves it.
///
/// Without a join the save is refused in words that name both ways forward;
/// with one it lands in the OWNER's draft and the receipt says so. The second
/// half is the only write in the system that crosses between two overlays, so
/// it is asserted on the rows rather than on the reply alone: alice's draft
/// carries bob's sentence, and bob is holding nothing at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_at_a_granted_path_needs_a_join_and_then_lands_in_the_owners_draft() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let checksum = accepted["checksum"].as_str().unwrap().to_string();
    let edited = accepted["content"]
        .as_str()
        .unwrap()
        .replace("only alice has", "bob typed into");

    let refused = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header("if-match", format!("\"{checksum}\""))
        .json(&serde_json::json!({"content": edited}))
        .send()
        .await
        .unwrap();
    let problem: serde_json::Value = refused.json().await.unwrap();
    let detail = problem["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("Join the draft") && detail.contains("your own overlay"),
        "the refusal names both ways forward: {problem}"
    );

    let joined: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = joined["join_key"].as_str().unwrap().to_string();

    let saved = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header("if-match", format!("\"{checksum}\""))
        .header("x-crystalline-join", &key)
        .json(&serde_json::json!({"content": edited}))
        .send()
        .await
        .unwrap();
    let status = saved.status();
    assert_eq!(status, 200, "a joined save lands: {:?}", saved.text().await);
    let receipt: serde_json::Value = saved.json().await.unwrap();
    assert_eq!(
        receipt["joined"],
        serde_json::json!("landed in alice's draft"),
        "and says whose work it changed: {receipt}"
    );

    // The rows, which are the authority: her draft carries his sentence, and
    // he is holding nothing of his own.
    let hers: serde_json::Value = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        hers["content"].as_str().unwrap().contains("bob typed into"),
        "her draft is where it landed: {hers}"
    );
    let his: serde_json::Value = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        his["draft_owner"],
        serde_json::json!("alice"),
        "and what he reads at that path is still HER draft - he is holding \
         none of his own, which is the whole point of a joined write: {his}"
    );

    // Leaving puts the write back where it was.
    let left = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/leave")
        .json(&serde_json::json!({"key": key}))
        .send()
        .await
        .unwrap();
    assert_eq!(left.status(), 204);
    let after = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header("x-crystalline-join", &key)
        .header("if-match", "\"whatever\"")
        .json(&serde_json::json!({"content": edited}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        after.status(),
        403,
        "a key that has been left is not a join, and a save presenting one is \
         refused rather than quietly made his own"
    );
    let problem: serde_json::Value = after.json().await.unwrap();
    let detail = problem["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("join the draft"),
        "and the cheap way back is named first, because her link still stands: {problem}"
    );
    assert!(
        detail.contains("fresh link"),
        "with the other way named after it, since the refusal may not say which \
         of the two this is: {problem}"
    );
}

/// A join key is a session's, so presenting somebody else's opens nothing.
///
/// The security property the whole arrangement rests on: if a leaked key
/// worked for whoever held it, a grant would be a way into an author's draft
/// for anybody the key reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_accounts_join_key_is_not_a_join() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let carol = login(f.addr, "carol").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let joined: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = joined["join_key"].as_str().unwrap().to_string();

    // Carol has bob's key and alice's draft is still not hers.
    let refused = carol
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header("x-crystalline-join", &key)
        .header("if-match", "\"whatever\"")
        .json(&serde_json::json!({"content": CAROLS_EDIT}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused.status(),
        403,
        "a key that is not hers names no join of hers, which is the one answer \
         every key that names nothing gets: {:?}",
        refused.text().await
    );
    let problem: serde_json::Value = refused.json().await.unwrap();
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("not open to you any more"),
        "the same sentence a key of her own that had ended would get, so nothing \
         here says whether this key is anybody's: {problem}"
    );
    let hers: serde_json::Value = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !hers["content"].as_str().unwrap().contains("carol was here"),
        "and her draft is as she left it: {hers}"
    );
}

/// Files follow the join: an upload made inside somebody's draft lands in
/// THEIR files overlay, to be folded or discarded with the draft that
/// references it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joined_upload_lands_in_the_owners_files() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let joined: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = joined["join_key"].as_str().unwrap().to_string();

    let uploaded = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/files/assets/sketch.png",
        )
        .header("x-crystalline-join", &key)
        .header("content-type", "image/png")
        .body(b"not really a png".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status(), 200, "{:?}", uploaded.text().await);

    // Alice holds it; bob holds nothing.
    let hers: serde_json::Value = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/attachments",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        hers.to_string().contains("assets/sketch.png"),
        "the file is in the owner's overlay: {hers}"
    );
    let his: serde_json::Value = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/attachments",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !his.to_string().contains("assets/sketch.png"),
        "and not in the uploader's: {his}"
    );
}

/// A grant lasts exactly as long as the thing it grants.
///
/// Folding the draft puts its text in the folder where everybody can read it
/// anyway, and discarding it leaves nothing to read; either way the link now
/// names a draft that is not there, and the session that was inside it is
/// inside nothing. Both end at the same moment and in the same call, which is
/// why one test covers them: leaving review mode ends every draft in the
/// domain at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folding_the_draft_ends_the_link_and_the_join() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let joined: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = joined["join_key"].as_str().unwrap().to_string();

    // The machine owner takes the domain out of review mode, folding alice's
    // one draft into the folder the team shares.
    f.engine
        .set_review_mode(
            "team",
            None,
            crystalline_service::ReviewModeConfirm::Confirmed {
                folds: vec![("alice".to_string(), crystalline_service::FoldChoice::Fold)],
            },
            &Scope::Unrestricted,
        )
        .await
        .expect("leaving review mode folds the one draft there is");

    let dead = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(dead.status(), 404, "the link ended with the draft");

    // And the key is not a join any more: the draft it was into was folded into
    // the folder the team shares. A save still presenting it is refused in the
    // words that say so, rather than falling through to an ordinary save of a
    // page he never opened.
    let saved = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header("x-crystalline-join", &key)
        .header("if-match", "\"whatever\"")
        .json(&serde_json::json!({"content": CAROLS_EDIT}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        saved.status(),
        403,
        "a key whose join has ended routes nothing and saves nothing: {:?}",
        saved.text().await
    );
    let problem: serde_json::Value = saved.json().await.unwrap();
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("not open to you any more"),
        "in the one sentence every ending answers: {problem}"
    );
}

/// A grant is visibility, and visibility reaches the account's agent too.
///
/// The user sees the granted draft on the screen the link lands on; the agent
/// - which authenticates as the same account and has no screen at all - sees
/// it by reading the path the link was for. Anything else would mean a person
/// could be handed a colleague's draft and their own agent could not be shown
/// what they were looking at.
///
/// The widening is exactly one path and nothing else: the reads around it
/// answer what they always answered, which is what the search test beside this
/// one asserts from the other side. Two things the read says out loud, because
/// a granted draft must never be mistaken for the page the team holds: it is
/// marked as a draft, and it names whose.
///
/// And it does not carry the rest of the owner's overlay with it. A link in
/// the granted draft that points at another of the owner's drafts resolves to
/// nothing for the grantee, because that draft was not shared: the grant
/// widens one path, not a neighbourhood.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_granted_read_answers_the_draft_and_names_whose() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    // Two drafts of alice's, and only one of them is shared. The shared one
    // points at the other, which is what makes the no-transitivity assertion
    // possible at all.
    f.draft("alice", "Secret", "A second page only alice has.")
        .await;
    let path = f
        .draft(
            "alice",
            "Fresh",
            "A page only alice has.\n\n- relates_to [[Secret]]",
        )
        .await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let carol = login(f.addr, "carol").await;

    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200, "bob holds the grant");

    let read: serde_json::Value = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        read["content"]
            .as_str()
            .unwrap()
            .contains("A page only alice has"),
        "the read at the granted path answers the draft: {read}"
    );
    assert_eq!(read["draft"], serde_json::json!(true), "{read}");
    assert_eq!(
        read["draft_owner"],
        serde_json::json!("alice"),
        "and says whose, so it is never mistaken for the team's page: {read}"
    );
    assert_eq!(
        read["relations"][0]["resolved"],
        serde_json::json!(false),
        "the link onto her OTHER draft resolves to nothing: that one was not \
         shared, and a grant widens one path rather than a neighbourhood: {read}"
    );

    let unshared = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/secret",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        unshared.status(),
        404,
        "and her other draft is still nobody else's"
    );

    let stranger = carol
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        stranger.status(),
        404,
        "while somebody holding no link sees exactly what they saw before"
    );
}

/// A granted draft read carries the same read-only mark every other read does:
/// the viewer who was handed the link cannot write in the domain, the editor
/// who accepts the same link can, so only the viewer's answer says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_granted_draft_read_carries_the_read_only_mark() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let vera = login(f.addr, "vera").await;
    let bob = login(f.addr, "bob").await;
    for who in [&vera, &bob] {
        // A link binds the first account that accepts it, so each grantee
        // holds a link of their own.
        let token = f.mint(&alice, &path).await["token"]
            .as_str()
            .unwrap()
            .to_string();
        let accepted = who
            .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
            .json(&serde_json::json!({"token": token}))
            .send()
            .await
            .unwrap();
        assert_eq!(accepted.status(), 200, "the link is accepted");
    }
    let read_as = |who: &Session| {
        who.request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
    };
    let hers: serde_json::Value = read_as(&vera).await.unwrap().json().await.unwrap();
    assert_eq!(hers["draft"], serde_json::json!(true), "{hers}");
    assert_eq!(
        hers["read_only"],
        serde_json::json!(true),
        "a viewer reading a granted draft is told she cannot write: {hers}"
    );
    let his: serde_json::Value = read_as(&bob).await.unwrap().json().await.unwrap();
    assert_eq!(his["draft"], serde_json::json!(true), "{his}");
    assert!(
        his.get("read_only").is_none(),
        "an editor's granted read has no read_only key: {his}"
    );
}

/// Bob holds alice's link to the draft at `path`.
async fn bob_holds(f: &Fixture, alice: &Session, bob: &Session, path: &str) {
    let token = f.mint(alice, path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200, "bob holds the grant");
}

fn read_as(identifier: &str) -> crystalline_service::params::ReadParams {
    crystalline_service::params::ReadParams {
        identifier: identifier.to_string(),
        domain: Some("team".to_string()),
        share_link: None,
        include_images: None,
    }
}

/// `account`'s draft titled `title` in `folder`, answering its path.
async fn draft_in(f: &Fixture, account: &str, folder: &str, title: &str, body: &str) -> String {
    let receipt = f
        .engine
        .write_engram_as(
            &crystalline_service::params::WriteParams {
                path: None,
                base64: None,
                domain: "team".to_string(),
                title: title.to_string(),
                content: Some(body.to_string()),
                folder: Some(folder.to_string()),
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
            &as_account(account),
        )
        .await
        .expect("the draft lands");
    receipt["path"].as_str().unwrap().to_string()
}

const TEAM_DEPLOY_NOTES: &str = "---\ntype: engram\ntitle: Deploy Notes\npermalink: deploy\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Deploy Notes\n\nWhat the team agreed.\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_granted_draft_is_read_by_its_title_before_a_base_page_with_that_title() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f
        .draft("alice", "Deploy Notes", "What alice drafted.")
        .await;
    // The team's own page under the same title, landed after her draft.
    std::fs::write(f.root.join("team/deploy.md"), TEAM_DEPLOY_NOTES).unwrap();
    f.engine.sync(None).await.unwrap();
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &path).await;

    let read = f
        .engine
        .read_engram(&read_as("Deploy Notes"), &as_account("bob"))
        .await
        .unwrap();
    assert!(
        read["content"]
            .as_str()
            .unwrap()
            .contains("What alice drafted."),
        "{read}"
    );
    assert_eq!(read["draft_owner"], "alice", "{read}");

    // Somebody holding no link reads the title and gets the team's page.
    let theirs = f
        .engine
        .read_engram(&read_as("Deploy Notes"), &as_account("carol"))
        .await
        .unwrap();
    assert!(
        theirs["content"]
            .as_str()
            .unwrap()
            .contains("What the team agreed."),
        "{theirs}"
    );
    assert!(theirs["draft_owner"].is_null(), "{theirs}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_granted_draft_is_not_read_by_its_path() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f
        .draft("alice", "Deploy Notes", "What alice drafted.")
        .await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &path).await;
    // `deploy-notes.md`: the stem is the permalink here, so only the file
    // path itself is asked.
    assert_eq!(path, "deploy-notes.md");
    let missed = f
        .engine
        .read_engram(&read_as(&path), &as_account("bob"))
        .await
        .expect_err("a path is not an identifier");
    assert!(
        matches!(
            missed,
            crystalline_service::engine::EngineError::NotFound(_)
        ),
        "{missed}"
    );
    let said = missed.to_string();
    assert!(!said.contains("What alice drafted."), "{said}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_permalink_match_beats_another_grants_title_match() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    // alice's draft answers to the permalink `fresh`; carol's, whose path
    // sorts first, only to the title "Fresh".
    let alices = f.draft("alice", "Fresh", "alice's page.").await;
    let carols = draft_in(&f, "carol", "a", "Fresh", "carol's page.").await;
    assert!(carols.as_bytes() < alices.as_bytes(), "{carols} {alices}");
    let alice = login(f.addr, "alice").await;
    let carol = login(f.addr, "carol").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &alices).await;
    bob_holds(&f, &carol, &bob, &carols).await;

    let read = f
        .engine
        .read_engram(&read_as("fresh"), &as_account("bob"))
        .await
        .unwrap();
    assert_eq!(read["draft_owner"], "alice", "{read}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reader_s_own_draft_with_that_title_wins_over_the_grant() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f
        .draft("alice", "Deploy Notes", "What alice drafted.")
        .await;
    draft_in(&f, "bob", "mine", "Deploy Notes", "What bob drafted.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &path).await;

    let read = f
        .engine
        .read_engram(&read_as("Deploy Notes"), &as_account("bob"))
        .await
        .unwrap();
    assert!(
        read["content"]
            .as_str()
            .unwrap()
            .contains("What bob drafted."),
        "{read}"
    );
    assert_ne!(read["draft_owner"], "alice", "{read}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_join_refusal_names_the_permalink() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    assert_eq!(path, "fresh.md");
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &path).await;
    // The verb an agent sends over MCP, held but not joined.
    let said = f
        .engine
        .edit_engram_joined(
            &append_edit("written without joining"),
            Some("bob"),
            &as_account("bob"),
            None,
        )
        .await
        .expect_err("an unjoined edit is refused")
        .to_string();
    assert_eq!(
        said,
        "'fresh' is alice's draft, shared with you to read: writing into it is a second step. Join the draft and your changes land in alice's copy, where alice reviews them; or draft your own copy in your own overlay and leave theirs as it stands."
    );

    // The other door: a page bob resolves himself, the team's `plan.md`,
    // which alice has drafted over and shared. His edit resolves to the
    // team's file and the grant screen on that path refuses it, naming the
    // permalink too.
    let over = f
        .engine
        .write_engram_as(
            &crystalline_service::params::WriteParams {
                path: None,
                base64: None,
                domain: "team".to_string(),
                title: "Plan".to_string(),
                content: Some("What alice would change.".to_string()),
                folder: None,
                engram_type: None,
                tags: vec!["team".to_string()],
                status: None,
                metadata: None,
                overwrite: true,
                share_link: None,
                model: None,
                expected_checksum: None,
            },
            None,
            &as_account("alice"),
        )
        .await
        .expect("alice drafts over the team's page");
    assert_eq!(over["path"], "plan.md", "{over}");
    bob_holds(&f, &alice, &bob, "plan.md").await;
    let mut edit = append_edit("written without joining");
    edit.identifier = "plan".to_string();
    let said = f
        .engine
        .edit_engram_joined(&edit, Some("bob"), &as_account("bob"), None)
        .await
        .expect_err("an unjoined edit of a granted path is refused")
        .to_string();
    assert!(
        said.starts_with("'plan' is alice's draft, shared with you to read"),
        "{said}"
    );
}

/// Moves `account`'s draft at `path` to `destination`, giving it `permalink`.
async fn give_permalink(
    f: &Fixture,
    account: &str,
    path: &str,
    destination: &str,
    permalink: &str,
) {
    f.engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                identifier: path.trim_end_matches(".md").to_string(),
                domain: "team".to_string(),
                destination: destination.to_string(),
                destination_domain: None,
                permalink: Some(permalink.to_string()),
                update_links: None,
            },
            &as_account(account),
        )
        .await
        .expect("the draft moves and takes the permalink");
}

/// A grant matched by its title yields to the reader's own draft whose
/// PERMALINK is the name, the resolver's order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reader_s_own_draft_with_that_permalink_wins_over_a_grants_title() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let hers = draft_in(&f, "alice", "notes", "Deploy", "What alice drafted.").await;
    let his = draft_in(&f, "bob", "ops", "Deployment", "What bob drafted.").await;
    give_permalink(&f, "bob", &his, "ops/runbook.md", "deploy").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &hers).await;

    let read = f
        .engine
        .read_engram(&read_as("deploy"), &as_account("bob"))
        .await
        .unwrap();
    assert!(
        read["content"]
            .as_str()
            .unwrap()
            .contains("What bob drafted."),
        "{read}"
    );
    assert_ne!(read["draft_owner"], "alice", "{read}");
}

/// The reader's own draft yields only when it answers the name exactly, the
/// way the resolver would find it: a title that differs in case is not theirs,
/// so the grant answers rather than nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reader_s_own_title_in_another_case_does_not_hide_the_grant() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let hers = f
        .draft("alice", "Deploy Notes", "What alice drafted.")
        .await;
    draft_in(&f, "bob", "mine", "deploy notes", "What bob drafted.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &hers).await;

    let read = f
        .engine
        .read_engram(&read_as("Deploy Notes"), &as_account("bob"))
        .await
        .unwrap();
    assert_eq!(read["draft_owner"], "alice", "{read}");
}

const TEAM_RESTART: &str = "---\ntype: engram\ntitle: Restart Runbook\npermalink: restart\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Restart Runbook\n\nHow the team restarts.\n";

/// A grant matched by its title yields to a team page whose permalink is the
/// name; the title spelled as the draft has it still opens the grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_team_permalink_beats_a_grants_title() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    std::fs::write(f.root.join("team/restart.md"), TEAM_RESTART).unwrap();
    f.engine.sync(None).await.unwrap();
    let hers = draft_in(&f, "alice", "notes", "Restart", "What alice drafted.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &hers).await;

    let team = f
        .engine
        .read_engram(&read_as("restart"), &as_account("bob"))
        .await
        .unwrap();
    assert!(
        team["content"]
            .as_str()
            .unwrap()
            .contains("How the team restarts."),
        "{team}"
    );
    assert!(team["draft_owner"].is_null(), "{team}");

    let draft = f
        .engine
        .read_engram(&read_as("Restart"), &as_account("bob"))
        .await
        .unwrap();
    assert_eq!(draft["draft_owner"], "alice", "{draft}");
}

/// An unjoined edit of a name the read answers with a granted draft is refused
/// with the join sentence, naming the permalink, and never lands in the
/// editor's own draft of the team's page with that title.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unjoined_edit_of_a_granted_title_is_refused_like_the_read_answers() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let hers = f
        .draft("alice", "Deploy Notes", "What alice drafted.")
        .await;
    std::fs::write(f.root.join("team/deploy.md"), TEAM_DEPLOY_NOTES).unwrap();
    f.engine.sync(None).await.unwrap();
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &hers).await;

    let mut edit = append_edit("written without joining");
    edit.identifier = "Deploy Notes".to_string();
    let said = f
        .engine
        .edit_engram_joined(&edit, Some("bob"), &as_account("bob"), None)
        .await
        .expect_err("the read answers alice's draft, so the edit needs a join")
        .to_string();
    assert!(
        said.starts_with("'deploy-notes' is alice's draft, shared with you to read"),
        "{said}"
    );
    assert!(
        f.engine
            .overlay_draft_at("team", "bob", "deploy.md")
            .await
            .unwrap()
            .is_none(),
        "nothing landed in bob's draft of the team's page"
    );
}

/// The joined and room lookup takes a title match the way a read does: a
/// grant found only by its title yields to the team page whose permalink is
/// the name, so a joined write of that name is not routed into the grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_joined_lookup_yields_a_title_to_a_team_permalink() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    std::fs::write(f.root.join("team/restart.md"), TEAM_RESTART).unwrap();
    f.engine.sync(None).await.unwrap();
    let hers = draft_in(&f, "alice", "notes", "Restart", "What alice drafted.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &hers).await;

    // The title as the draft spells it is no team page's permalink, so it
    // still opens the grant, and so does the draft's own permalink.
    let (owner, path, permalink) = f
        .engine
        .granted_draft_named("team", "Restart", Some("alice"), &as_account("bob"))
        .await
        .unwrap()
        .expect("the title opens the grant");
    assert_eq!((owner.as_str(), path.as_str()), ("alice", hers.as_str()));
    assert_ne!(
        permalink, "restart",
        "the premise: the draft's permalink differs"
    );
    let by_permalink = f
        .engine
        .granted_draft_named("team", &permalink, Some("alice"), &as_account("bob"))
        .await
        .unwrap();
    assert_eq!(
        by_permalink.map(|(_, path, _)| path),
        Some(hers.clone()),
        "a permalink match never yields"
    );

    // `restart` matches the grant's title too, and it is the team page's
    // permalink: the read answers the team page, and so does this lookup.
    let team = f
        .engine
        .granted_draft_named("team", "restart", Some("alice"), &as_account("bob"))
        .await
        .unwrap();
    assert_eq!(team, None);
}

/// An unjoined edit asks the accounts store about grants only where a grant
/// can apply: a domain that takes changes directly never asks, so an accounts
/// store that cannot answer never fails an ordinary edit there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unjoined_edit_asks_about_grants_only_in_a_reviewing_domain() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let plain = f.root.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(
        plain.join("MANIFEST.md"),
        MANIFEST.replace("title: team", "title: plain"),
    )
    .unwrap();
    std::fs::write(plain.join("plan.md"), PLAN).unwrap();
    f.engine
        .domain_add_local(Some("plain"), Some(plain.to_str().unwrap()))
        .await
        .unwrap();
    f.engine.sync(None).await.unwrap();

    let before = f.engine.granted_name_checks_run();
    let mut edit = append_edit("bob's line in a plain domain");
    edit.identifier = "plan".to_string();
    edit.domain = "plain".to_string();
    f.engine
        .edit_engram_joined(&edit, Some("bob"), &as_account("bob"), None)
        .await
        .unwrap();
    assert_eq!(
        f.engine.granted_name_checks_run(),
        before,
        "no grant can apply in a domain that takes changes directly"
    );

    // The same edit in the reviewing domain asks, which is where the join
    // refusal lives.
    edit.domain = "team".to_string();
    f.engine
        .edit_engram_joined(&edit, Some("bob"), &as_account("bob"), None)
        .await
        .unwrap();
    assert_eq!(f.engine.granted_name_checks_run(), before + 1);
}

/// An absolute address naming another domain never matches a grant here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_domains_address_matches_no_grant() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, &path).await;

    let named = f
        .engine
        .granted_draft_named(
            "team",
            "crystalline://other/fresh",
            None,
            &as_account("bob"),
        )
        .await
        .unwrap();
    assert_eq!(named, None);
    let held = f
        .engine
        .granted_draft_named("team", "crystalline://team/fresh", None, &as_account("bob"))
        .await
        .unwrap();
    assert_eq!(
        held,
        Some((
            "alice".to_string(),
            "fresh.md".to_string(),
            "fresh".to_string()
        ))
    );
}

/// A grant whose draft has gone does not lock its grantee out of the path.
///
/// The refusal that teaches "join, or draft your own" is only true while there
/// IS a draft to join. Once its author has taken theirs away, a grantee still
/// being told to join it could neither join - the link answers that the draft
/// is gone - nor write, and a dead row would have taken a path away from
/// somebody it was never about.
///
/// Driven over the base page rather than over a draft-only one, because that
/// is the shape where it bites: a draft-only path stops resolving for the
/// grantee at all once its author drops it, so the refusal is never reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_whose_draft_is_gone_stops_refusing_the_grantees_own_write() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;

    // Alice redrafts the page the team holds, and shares that draft.
    let base = f.reads(&alice, "plan").await;
    let redrafted = base["content"]
        .as_str()
        .unwrap()
        .replace("What the team agreed", "What alice would rather");
    let saved = alice
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/plan",
        )
        .header(
            "if-match",
            format!("\"{}\"", base["checksum"].as_str().unwrap()),
        )
        .json(&serde_json::json!({"content": redrafted}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
    let token = f.mint(&alice, "plan.md").await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200);

    // Then she takes her draft away - her deletion of the page stands where
    // her redraft did - while the domain goes on reviewing changes, so nothing
    // has ended the grant row.
    let hers = f.reads(&alice, "plan").await;
    let deleted = alice
        .request(
            f.addr,
            reqwest::Method::DELETE,
            "/api/v1/domains/team/engrams/plan",
        )
        .header(
            "if-match",
            format!("\"{}\"", hers["checksum"].as_str().unwrap()),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204, "{:?}", deleted.text().await);

    // Bob, who was never asked about any of that, redrafts the team's page in
    // his own overlay exactly as anybody else may.
    let his = f.reads(&bob, "plan").await;
    let written = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/plan",
        )
        .header(
            "if-match",
            format!("\"{}\"", his["checksum"].as_str().unwrap()),
        )
        .json(&serde_json::json!({
            "content": his["content"].as_str().unwrap().replace("agreed", "is weighing"),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        written.status(),
        200,
        "a link to a draft that is gone refuses nothing: {:?}",
        written.text().await
    );
}

/// A link is the author's word about one draft and never about a domain, so it
/// must not outlive the grantee's access to the domain that draft is in.
///
/// The case that would otherwise be a hole: a grant redeemed while the domain
/// was open to everybody, and then the domain is made private with the grantee
/// no member of it. Every other read they make answers as though the domain
/// were not there, and this one has to as well - a widening that survived the
/// authorization behind it would be one page of a private domain still open to
/// somebody who was removed from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_does_not_outlive_the_grantees_access_to_the_domain() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200, "bob holds the grant");
    let read = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), 200, "and reads the draft while he may");

    // The domain becomes alice's private one, and bob is nobody in it.
    f.auth
        .set_domain_visibility("team", true, "alice")
        .await
        .unwrap();

    let after = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        after.status(),
        404,
        "the grant widens nothing in a domain he can no longer see"
    );
    let reopened = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        reopened.status(),
        404,
        "and the link itself opens nothing either"
    );
}

/// The draft alice shares in the attachment tests: it references exactly one of
/// the team's two files, which is what makes "referenced" and "not referenced"
/// two different questions about one join.
const ILLUSTRATED: &str = "A page only alice has.\n\n![Shot](assets/shared.png)\n";

impl Fixture {
    /// Alice drafts an illustrated page, shares it, and bob joins: the state
    /// every attachment test below starts from. Answers bob's join key.
    async fn joined_to_an_illustrated_draft(&self, alice: &Session, bob: &Session) -> String {
        let path = self.draft("alice", "Fresh", ILLUSTRATED).await;
        let token = self.mint(alice, &path).await["token"]
            .as_str()
            .unwrap()
            .to_string();
        let joined: serde_json::Value = bob
            .request(self.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
            .json(&serde_json::json!({"token": token}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        joined["join_key"].as_str().unwrap().to_string()
    }

    /// Whether alice's files overlay holds a deletion marker at `path`.
    fn owner_tombstoned(&self, path: &str) -> bool {
        self.root
            .join("state/overlays/team/alice/files")
            .join(format!("{path}.tombstone"))
            .exists()
    }
}

/// A join carries the page and the files that page points at, and stops there.
///
/// Adding an illustration to the draft you were invited into is the whole
/// reason a join reaches the files overlay at all, so a file that stands
/// nowhere yet is a file the join may make.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joined_upload_of_a_new_file_lands_in_the_owners_overlay() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let key = f.joined_to_an_illustrated_draft(&alice, &bob).await;

    let uploaded = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/files/assets/sketch.png",
        )
        .header("x-crystalline-join", &key)
        .header("content-type", "image/png")
        .body(b"bob's addition".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(
        uploaded.status(),
        200,
        "a path nothing stands at is the join's to make: {:?}",
        uploaded.text().await
    );
    let hers: serde_json::Value = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/attachments",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        hers.to_string().contains("assets/sketch.png"),
        "and it lands in the owner's overlay, to be folded with her draft: {hers}"
    );
}

/// Replacing the picture the shared draft actually shows is the other half of
/// what a join is for: the page and its own illustrations are one piece of
/// work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joined_overwrite_of_a_referenced_attachment_lands() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let key = f.joined_to_an_illustrated_draft(&alice, &bob).await;

    let replaced = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/files/assets/shared.png",
        )
        .header("x-crystalline-join", &key)
        .header("content-type", "image/png")
        .body(b"a clearer version".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(
        replaced.status(),
        200,
        "the draft points at this file, so it is part of what was shared: {:?}",
        replaced.text().await
    );
    let bytes = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/files/assets/shared.png",
        )
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(
        bytes.as_ref(),
        b"a clearer version",
        "and alice's own view of it is the replacement, held as her draft"
    );
}

/// A join is not the run of somebody else's overlay.
///
/// The file the shared draft does not point at is another piece of work
/// entirely - it may be staged for a different draft of alice's, or it may be
/// the team's - and a join into one page must not be a way to overwrite it
/// under her name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joined_overwrite_of_an_unreferenced_path_refuses() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let key = f.joined_to_an_illustrated_draft(&alice, &bob).await;

    let refused = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/files/assets/other.png",
        )
        .header("x-crystalline-join", &key)
        .header("content-type", "image/png")
        .body(b"bob rewrites the team's file".to_vec())
        .send()
        .await
        .unwrap();
    // 422, and pinned rather than left to the detail text: a teaching refusal
    // a client reads as an unexpected error is a sentence nobody is shown, and
    // this status is what the OpenAPI document promises for these routes.
    assert_eq!(
        refused.status(),
        422,
        "a teaching refusal, the status the document names"
    );
    let problem: serde_json::Value = refused.json().await.unwrap();
    let detail = problem["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("assets/other.png") && detail.contains("ask its author"),
        "the refusal names the file and the two ways forward: {problem}"
    );
    let bytes = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/files/assets/other.png",
        )
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(
        bytes.as_ref(),
        b"another of the team's",
        "and the file is as the team left it"
    );
}

/// And a join is certainly not a way to delete the team's files under somebody
/// else's name.
///
/// The marker is what would be folded, so the assertion is about the tree
/// rather than about the status: a deletion that was refused and staged anyway
/// would be a deletion nobody refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joined_delete_of_an_unreferenced_file_refuses_and_leaves_no_tombstone() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let key = f.joined_to_an_illustrated_draft(&alice, &bob).await;

    let refused = bob
        .request(
            f.addr,
            reqwest::Method::DELETE,
            "/api/v1/domains/team/files/assets/other.png",
        )
        .header("x-crystalline-join", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused.status(),
        422,
        "a teaching refusal, the status the document names"
    );
    let problem: serde_json::Value = refused.json().await.unwrap();
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("assets/other.png"),
        "refused, in words naming the file: {problem}"
    );
    assert!(
        !f.owner_tombstoned("assets/other.png"),
        "and nothing was staged under her name for the fold to carry out"
    );
    let bytes = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/files/assets/other.png",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(bytes.status(), 200, "the file is still there for her");
}

/// A grant ends when the draft ends, and "ends" has to mean ended rather than
/// dormant.
///
/// The freshness check makes a link to a discarded draft look dead, which is
/// the right answer while nothing stands at that path. But a link that was only
/// dormant springs back onto whatever its author drafts there NEXT - a
/// different text, written after they took the first one back - and neither
/// side would be told. So a discard ends the row, and a redraft at the same
/// path revives nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_discarded_draft_ends_its_grant_and_a_redraft_revives_nothing() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;

    let path = f
        .draft("alice", "Fresh", "The first thing alice wrote.")
        .await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200, "bob holds the link");

    // Alice takes her draft back. It was hers alone, so nothing of it remains.
    let hers = f.reads(&alice, "fresh").await;
    let discarded = alice
        .request(
            f.addr,
            reqwest::Method::DELETE,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header(
            "if-match",
            format!("\"{}\"", hers["checksum"].as_str().unwrap()),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(discarded.status(), 204, "{:?}", discarded.text().await);

    // And then writes a different page at the same path.
    f.draft("alice", "Fresh", "A second thing, written later.")
        .await;

    let dead = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        dead.status(),
        404,
        "the link ended with the draft it was for: {:?}",
        dead.text().await
    );
    let read = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        read.status(),
        404,
        "and her second page is hers alone, exactly as her first was"
    );
}

/// Removing a domain ends every link in it, for the reason the fold does: the
/// drafts it was reviewing are over, whichever way they ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_domain_ends_the_links_in_it() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200);

    // The machine owner unregisters the domain, ending every draft in it.
    f.engine
        .unregister_domain("team", &Scope::Unrestricted, false, &["alice".to_string()])
        .await
        .expect("the domain goes, and alice's one draft with it");

    assert!(
        f.auth
            .overlay_grants_held("bob", "team")
            .await
            .unwrap()
            .is_empty(),
        "and bob holds no live link into a domain that is not there"
    );
}

/// A grant is not a reason to hide somebody's own unfolded work from them.
///
/// Bob is redrafting the team's page and holds a link to alice's redraft of the
/// same one. The precedence is the mode's own: his own draft first, then what a
/// grant widens, then the page the team holds - so every ordinary read answers
/// HIS text, and alice's is where it was put, on the screen the link lands on.
/// A write while joined still lands in her overlay, because that is what the
/// join decided and the read order says nothing about it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grantees_own_draft_at_the_granted_path_wins_for_reads() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;

    // Both redraft the team's page, each in their own overlay.
    let base = f.reads(&alice, "plan").await;
    let checksum = base["checksum"].as_str().unwrap().to_string();
    for (who, phrase) in [
        (&alice, "what alice would rather"),
        (&bob, "bobs own marmalade"),
    ] {
        let redrafted = base["content"]
            .as_str()
            .unwrap()
            .replace("What the team agreed", phrase);
        let saved = who
            .request(
                f.addr,
                reqwest::Method::PUT,
                "/api/v1/domains/team/engrams/plan",
            )
            .header("if-match", format!("\"{checksum}\""))
            .json(&serde_json::json!({"content": redrafted}))
            .send()
            .await
            .unwrap();
        assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
    }

    let token = f.mint(&alice, "plan.md").await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        accepted["content"]
            .as_str()
            .unwrap()
            .contains("what alice would rather"),
        "the link hands over HER draft, which is what it is for: {accepted}"
    );

    // And every ordinary read of his answers his own work.
    let his = f.reads(&bob, "plan").await;
    assert!(
        his["content"]
            .as_str()
            .unwrap()
            .contains("bobs own marmalade"),
        "his own draft is what he reads at that path: {his}"
    );
    assert!(
        his.get("draft_owner").is_none(),
        "and it is not marked as anybody else's: {his}"
    );

    let found: serde_json::Value = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/search?q=marmalade&mode=text",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        found["hits"].as_array().map(|hits| hits.len()),
        Some(1),
        "and his search finds it, as it did before any link existed: {found}"
    );
}

/// Somebody who may not read the domain cannot burn the link on their way to
/// being refused.
///
/// Redeeming binds a link to its first presenter for good. If the domain screen
/// ran after that bind, a stranger who found the link - and who is told nothing,
/// since the refusal is the same 404 an invented token gets - would have spent
/// it, and the person it was meant for could never open it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reader_of_no_such_domain_does_not_burn_the_link() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let carol = login(f.addr, "carol").await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();

    // The domain becomes alice's private one. Carol, who is nobody in it,
    // finds the link and presents it.
    f.auth
        .set_domain_visibility("team", true, "alice")
        .await
        .unwrap();
    let refused = carol
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 404, "she is told what a stranger is told");

    // Bob is made a member, and the link is still his to open.
    f.auth
        .upsert_domain_member("team", "bob", MemberLevel::Editor, None, "alice")
        .await
        .unwrap();
    let accepted: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        accepted["owner"],
        serde_json::json!("alice"),
        "nobody spent it on the way past: {accepted}"
    );
}

/// Renaming a draft ends the links on it, exactly as discarding one does.
///
/// A rename is the author deciding the page belongs somewhere else. The link
/// was minted on a path, so after the move it names somewhere its author is no
/// longer working - and a row left live would spring back onto whatever they
/// drafted at the old path next, which is the same revival a discard used to
/// allow. The author re-shares the page under its new path; nothing follows the
/// rename by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renamed_draft_ends_its_grant_and_a_redraft_at_the_old_path_revives_nothing() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;

    let path = f
        .draft("alice", "Fresh", "The first thing alice wrote.")
        .await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200, "bob holds the link");

    // Alice decides the page belongs somewhere else.
    let moved = alice
        .request(f.addr, reqwest::Method::POST, "/api/v1/domains/team/move")
        .json(&serde_json::json!({"permalink": "fresh", "destination": "notes/fresh"}))
        .send()
        .await
        .unwrap();
    assert_eq!(moved.status(), 200, "{:?}", moved.text().await);

    let dead = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        dead.status(),
        404,
        "the link ended with the draft leaving that path: {:?}",
        dead.text().await
    );
    // The page kept its own address through the move - a document travels
    // verbatim - so this is the same engram, now standing somewhere the link
    // was never minted on, and nothing followed it there.
    let elsewhere = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        elsewhere.status(),
        404,
        "where alice put the page is hers alone until she shares it again"
    );

    // And a later draft at the OLD path revives nothing.
    //
    // The moved draft is taken away first, and only because it still answers
    // to the address the second page will want - one engram answers to one
    // address, wherever it stands. That discard is at the NEW path and ends
    // nothing at the old one, so what the old token meets below is whatever
    // the rename left behind it.
    let moved_read = f.reads(&alice, "fresh").await;
    assert_eq!(
        moved_read["path"],
        serde_json::json!("notes/fresh.md"),
        "and it is the moved one she is reading: {moved_read}"
    );
    let discarded = alice
        .request(
            f.addr,
            reqwest::Method::DELETE,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header(
            "if-match",
            format!("\"{}\"", moved_read["checksum"].as_str().unwrap()),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(discarded.status(), 204, "{:?}", discarded.text().await);
    f.draft("alice", "Fresh", "A second thing, written later.")
        .await;
    let revived = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/accept")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(revived.status(), 404, "{:?}", revived.text().await);
    let read = bob
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/fresh",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), 404, "her second page is hers alone too");
}

/// And it ends the sessions that were inside it.
///
/// A join is to one draft at one path. Once its author has moved that draft
/// away, a session still holding the join would be writing into an overlay
/// entry that is not there - so the join ends with the grant, and the writing
/// goes back to being the writer's own, which is what the refusal always
/// offered as the second way forward.
///
/// Two things are asserted and they are the two halves of "gone": the registry
/// holds nothing, which is what the bar at the top of the screen reads on its
/// next look, and a write still presenting the key reaches nothing of alice's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_ends_a_live_join_at_the_old_path() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;

    let path = f
        .draft("alice", "Fresh", "The thing alice is drafting.")
        .await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let joined: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = joined["join_key"].as_str().unwrap().to_string();
    let checksum = joined["checksum"].as_str().unwrap().to_string();
    assert!(
        f.engine.joins().get(&key, "bob").is_some(),
        "the join is open before the rename"
    );

    // Alice moves the draft bob is working in.
    let moved = alice
        .request(f.addr, reqwest::Method::POST, "/api/v1/domains/team/move")
        .json(&serde_json::json!({"permalink": "fresh", "destination": "notes/fresh"}))
        .send()
        .await
        .unwrap();
    assert_eq!(moved.status(), 200, "{:?}", moved.text().await);

    // The registry is what the bar reads on its next look, and it holds
    // nothing: the join ended with the draft it was a join to.
    assert!(
        f.engine.joins().get(&key, "bob").is_none(),
        "the join ended with the draft"
    );

    // Bob writes at the old path, still presenting the key he was given. It
    // reaches nothing of hers: there is no join for it to route through any
    // more, and no draft of his own at that path either.
    let written = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header("if-match", format!("\"{checksum}\""))
        .header("x-crystalline-join", &key)
        .json(&serde_json::json!({"content": "bob types into a draft he has left"}))
        .send()
        .await
        .unwrap();
    assert_ne!(
        written.status(),
        200,
        "a key that has been ended routes nothing: {:?}",
        written.text().await
    );
    let hers = f.reads(&alice, "fresh").await;
    assert_eq!(
        hers["path"],
        serde_json::json!("notes/fresh.md"),
        "her draft is where she moved it: {hers}"
    );
    assert!(
        hers["content"]
            .as_str()
            .unwrap()
            .contains("The thing alice is drafting"),
        "and it says what she left it saying: {hers}"
    );
}

/// After an overlay rename, the address keeps answering for everybody the
/// rename was not about.
///
/// The round-2 report recorded a 404 here and called it a defect. It is not:
/// the read that answered 404 was the MOVING ACTOR's own, at a path she had
/// just tombstoned by moving her draft away from it, which is exactly what her
/// own view is supposed to say. The concern misattributed it to a non-grantee.
/// This test is what that claim should have been checked against, and it pins
/// the rule from all three sides so the next reader does not have to re-derive
/// it:
///
/// * a reader with no draft of their own resolves the permalink to the BASE
///   row, wherever any actor's overlay has moved their own copy of it;
/// * a grantee whose link has just ended by the rename is exactly that reader;
/// * the actor who moved it reads their own rows - nothing at the path they
///   tombstoned, their draft at the path they moved it to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_overlay_rename_leaves_the_base_permalink_answering_for_everybody_else() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let carol = login(f.addr, "carol").await;

    // Alice redrafts the team's page and hands it to bob, who joins it.
    let base = f.reads(&alice, "plan").await;
    let checksum = base["checksum"].as_str().unwrap().to_string();
    let redrafted = base["content"]
        .as_str()
        .unwrap()
        .replace("What the team agreed", "What alice would rather");
    let saved = alice
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/plan",
        )
        .header("if-match", format!("\"{checksum}\""))
        .json(&serde_json::json!({"content": redrafted}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
    let token = f.mint(&alice, "plan.md").await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let joined = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(joined.status(), 200);

    // Alice moves her draft of it away. The document travels verbatim, so it
    // keeps the address the base row also answers to.
    let moved = alice
        .request(f.addr, reqwest::Method::POST, "/api/v1/domains/team/move")
        .json(&serde_json::json!({"permalink": "plan", "destination": "notes/plan"}))
        .send()
        .await
        .unwrap();
    assert_eq!(moved.status(), 200, "{:?}", moved.text().await);

    for (who, name) in [
        (&bob, "the grantee whose link just ended"),
        (&carol, "a reader who was never in it"),
    ] {
        let read = f.reads(who, "plan").await;
        assert_eq!(
            read["path"],
            serde_json::json!("plan.md"),
            "{name} resolves the address to the base row: {read}"
        );
        assert!(
            read["content"]
                .as_str()
                .unwrap()
                .contains("What the team agreed"),
            "and reads the team's own words there: {read}"
        );
        assert!(
            read.get("draft_owner").is_none(),
            "with nothing said about anybody's draft: {read}"
        );
    }

    // And alice reads her own rows: nothing where she tombstoned it, her draft
    // where she put it.
    let gone = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/plan.md",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        gone.status(),
        404,
        "the path she moved it off holds nothing for her: {:?}",
        gone.text().await
    );
    let hers = f.reads(&alice, "plan").await;
    assert_eq!(
        hers["path"],
        serde_json::json!("notes/plan.md"),
        "and the address finds her draft where she moved it: {hers}"
    );
}

/// And what she can OPEN at that address she can SAVE at it.
///
/// The read resolver and the write resolver are two doors onto one view, and
/// an actor who has moved her own draft of a page the team holds meets both:
/// her tombstone stands where the base row is, and her row - carrying the same
/// address, because a document travels verbatim - stands somewhere else. A
/// resolver that stopped at the tombstone answered the miss for her while the
/// team went on reading the page, which is the defect round 3 fixed on the
/// read side alone.
///
/// Fluid addresses an engram by its permalink on both verbs, so the split was
/// reachable in one screen: the editor opened her draft and could not save it.
/// Driven here over the same URL twice, which is what makes it one test rather
/// than two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_author_saves_at_the_address_her_own_move_left_standing() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;

    // She redrafts the team's page and then decides it belongs elsewhere.
    let base = f.reads(&alice, "plan").await;
    let redrafted = base["content"]
        .as_str()
        .unwrap()
        .replace("What the team agreed", "What alice would rather");
    let saved = alice
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/plan",
        )
        .header(
            "if-match",
            format!("\"{}\"", base["checksum"].as_str().unwrap()),
        )
        .json(&serde_json::json!({"content": redrafted}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
    let moved = alice
        .request(f.addr, reqwest::Method::POST, "/api/v1/domains/team/move")
        .json(&serde_json::json!({"permalink": "plan", "destination": "notes/plan"}))
        .send()
        .await
        .unwrap();
    assert_eq!(moved.status(), 200, "{:?}", moved.text().await);

    // The read answers, which is the premise rather than the point.
    let opened = f.reads(&alice, "plan").await;
    assert_eq!(
        opened["path"],
        serde_json::json!("notes/plan.md"),
        "the address opens her draft where she moved it: {opened}"
    );

    // And the save at the same address lands in the same row.
    let again = opened
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap()
        .replace("What alice would rather", "What alice settled on");
    let resaved = alice
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/plan",
        )
        .header(
            "if-match",
            format!("\"{}\"", opened["checksum"].as_str().unwrap()),
        )
        .json(&serde_json::json!({"content": again}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resaved.status(),
        200,
        "what the address opens, the address saves: {:?}",
        resaved.text().await
    );
    let hers = f.reads(&alice, "plan").await;
    assert_eq!(
        hers["path"],
        serde_json::json!("notes/plan.md"),
        "in the row she moved it to, not a second one at the old path: {hers}"
    );
    assert!(
        hers["content"]
            .as_str()
            .unwrap()
            .contains("What alice settled on"),
        "carrying what she just wrote: {hers}"
    );

    // The path she moved it off still holds nothing of hers, and the team's own
    // page at that path is untouched by any of it.
    let gone = alice
        .request(
            f.addr,
            reqwest::Method::GET,
            "/api/v1/domains/team/engrams/plan.md",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404, "{:?}", gone.text().await);
    let theirs = f.reads(&bob, "plan").await;
    assert_eq!(theirs["path"], serde_json::json!("plan.md"));
    assert!(
        theirs["content"]
            .as_str()
            .unwrap()
            .contains("What the team agreed"),
        "a reader with no draft reads the team's own words: {theirs}"
    );
}

/// One account holding links to two authors' drafts of the same page joins two
/// different drafts, and each joined write lands in its own author's overlay.
///
/// Two authors routinely hold a draft at one path - an overlay row is keyed by
/// actor as well as by path - so "which draft is this join to" has to name the
/// author. A join keyed on the path alone would hand the second link the first
/// author's key, and the writing carol thought she was doing in alice's draft
/// would land in dave's, under his name, for the wrong person to review.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_authors_drafts_of_one_page_are_two_joins() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let dave = login(f.addr, "dave").await;
    let carol = login(f.addr, "carol").await;

    // Both authors redraft the team's page, each in their own overlay.
    let base = f.reads(&alice, "plan").await;
    let checksum = base["checksum"].as_str().unwrap().to_string();
    for (who, phrase) in [(&alice, "alices wording"), (&dave, "daves wording")] {
        let redrafted = base["content"]
            .as_str()
            .unwrap()
            .replace("What the team agreed", phrase);
        let saved = who
            .request(
                f.addr,
                reqwest::Method::PUT,
                "/api/v1/domains/team/engrams/plan",
            )
            .header("if-match", format!("\"{checksum}\""))
            .json(&serde_json::json!({"content": redrafted}))
            .send()
            .await
            .unwrap();
        assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
    }

    // Carol is handed both, and joins both.
    let mut opened: Vec<(String, String, String)> = Vec::new();
    for owner in [&alice, &dave] {
        let token = f.mint(owner, "plan.md").await["token"]
            .as_str()
            .unwrap()
            .to_string();
        let joined: serde_json::Value = carol
            .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
            .json(&serde_json::json!({"token": token}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        opened.push((
            joined["owner"].as_str().unwrap().to_string(),
            joined["join_key"].as_str().unwrap().to_string(),
            joined["checksum"].as_str().unwrap().to_string(),
        ));
    }
    assert_eq!(
        opened
            .iter()
            .map(|(owner, _, _)| owner.as_str())
            .collect::<Vec<_>>(),
        vec!["alice", "dave"],
        "each link opened its own author's draft"
    );
    assert_ne!(
        opened[0].1, opened[1].1,
        "and each is a join of its own: {opened:?}"
    );

    // A write under each key, and each lands where its key says.
    for (owner, key, checksum) in &opened {
        let saved = carol
            .request(
                f.addr,
                reqwest::Method::PUT,
                "/api/v1/domains/team/engrams/plan",
            )
            .header("if-match", format!("\"{checksum}\""))
            .header("x-crystalline-join", key)
            .json(&serde_json::json!({
                "content": format!(
                    "---\ntype: engram\ntitle: Plan\npermalink: plan\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Plan\n\ncarol edited {owner}s copy.\n"
                ),
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
        let receipt: serde_json::Value = saved.json().await.unwrap();
        assert_eq!(
            receipt["joined"],
            serde_json::json!(format!("landed in {owner}'s draft")),
            "the receipt names whose draft it landed in: {receipt}"
        );
    }

    // And each author reads their own copy, carrying carol's words for them
    // and nobody else's.
    for (who, owner) in [(&alice, "alice"), (&dave, "dave")] {
        let theirs = f.reads(who, "plan").await;
        assert!(
            theirs["content"]
                .as_str()
                .unwrap()
                .contains(&format!("carol edited {owner}s copy")),
            "{owner} reads what carol wrote in THEIR draft: {theirs}"
        );
    }
}

/// Taking a link back ends the session that was working inside it.
///
/// Revoking is the author saying "not you, not any more", and until it reaches
/// the joins it only half said it: the row stops opening the draft on the next
/// request, and a session that had already joined went on typing into her work
/// until it happened to leave. So the revoke ends the joins on that draft the
/// same way every other ending does.
///
/// Three things are asserted, and the middle one is the fix: the join was live
/// and landing in her draft before, the registry holds nothing after, and the
/// next write still presenting the key lands nowhere - her draft says exactly
/// what it said when she took the link back.
///
/// **What that write is told is the ordinary miss**, not the "join it, or draft
/// your own" teaching a grantee gets: the teaching is read off the links this
/// account holds, and bob holds none any more. Telling him to join would be
/// telling him her draft is still there, which is the one thing review mode
/// does not say to somebody who was never in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoking_a_link_ends_the_join_that_was_open_on_it() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;

    let path = f
        .draft("alice", "Fresh", "The thing alice is drafting.")
        .await;
    let minted = f.mint(&alice, &path).await;
    let id = minted["id"].as_i64().unwrap();
    let token = minted["token"].as_str().unwrap().to_string();
    let joined: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = joined["join_key"].as_str().unwrap().to_string();
    let checksum = joined["checksum"].as_str().unwrap().to_string();

    // The join is live, and a write through it lands in her draft: this is the
    // state the revoke has to end, asserted rather than assumed.
    let landed = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header("if-match", format!("\"{checksum}\""))
        .header("x-crystalline-join", &key)
        .json(&serde_json::json!({"content": joined["content"]
            .as_str()
            .unwrap()
            .replace("The thing alice is drafting", "Bob was welcome here")}))
        .send()
        .await
        .unwrap();
    assert_eq!(landed.status(), 200, "{:?}", landed.text().await);
    let after_write = f.reads(&alice, "fresh").await;
    let fresh_checksum = after_write["checksum"].as_str().unwrap().to_string();

    // Alice takes the link back.
    let revoked = bob
        .request(
            f.addr,
            reqwest::Method::DELETE,
            &format!("/api/v1/draft-links/{id}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        revoked.status(),
        404,
        "and it is hers to take back and nobody else's"
    );
    let revoked = alice
        .request(
            f.addr,
            reqwest::Method::DELETE,
            &format!("/api/v1/draft-links/{id}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 204, "{:?}", revoked.text().await);

    // The registry is what the bar at the top of bob's screen reads on its
    // next look, and it holds nothing.
    assert!(
        f.engine.joins().get(&key, "bob").is_none(),
        "the join ended with the link it was opened on"
    );

    // And the write still presenting the key reaches nothing of hers.
    let written = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header("if-match", format!("\"{fresh_checksum}\""))
        .header("x-crystalline-join", &key)
        // A whole document, so the save reaches the resolution this is about
        // rather than stopping at the parse gate in front of it.
        .json(&serde_json::json!({"content": after_write["content"]
            .as_str()
            .unwrap()
            .replace("Bob was welcome here", "bob types into a draft he was taken off")}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        written.status(),
        403,
        "a key whose link was revoked routes nothing and saves nothing: {:?}",
        written.text().await
    );
    let problem: serde_json::Value = written.json().await.unwrap();
    let detail = problem["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("not open to you any more") && detail.contains("fresh link"),
        "he is told the draft he was inside is not open to him any more, which is \
         the one sentence every ended key gets: {problem}"
    );
    assert!(
        !detail.contains("alice") && !detail.contains("stale edit"),
        "it names neither her nor a checksum, so it says nothing about whether her \
         draft is still there to join: {problem}"
    );
    let hers = f.reads(&alice, "fresh").await;
    let text = hers["content"].as_str().unwrap();
    assert!(
        text.contains("Bob was welcome here"),
        "her draft keeps what he wrote while he was welcome: {hers}"
    );
    assert!(
        !text.contains("taken off"),
        "and carries nothing he wrote after she took the link back: {hers}"
    );
}

/// **A save on a link that has run out is refused in the link's own words**,
/// rather than quietly becoming a save of the grantee's own.
///
/// The case the browser's grantee screen meets and the room never does: that
/// screen is a textarea over REST saves with no socket, so the close frame an
/// ended join sends a room never reaches it, and the first thing it learns is
/// what its next save answers. Left to fall through, that save is an ORDINARY
/// save: the address resolves the base row the draft was shadowing, the
/// checksum the grantee is holding is the author's draft, and they are told
/// their document changed underneath them - two hashes of a page they never
/// opened. Worse, where the two texts agree byte for byte there is no checksum
/// to disagree and the author's text lands silently in the grantee's own
/// draft, under their name.
///
/// So a key that names no join of this caller's is refused before any save
/// path, and the refusal says the true thing: the link ended, nothing was
/// written, ask for a fresh one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_on_a_link_that_ran_out_is_refused_in_the_links_own_words() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;

    // Her draft OVER a page the team already reviewed, which is what makes the
    // fall-through resolve to something rather than to nothing.
    let base = f.reads(&alice, "plan").await;
    let hers = base["content"]
        .as_str()
        .unwrap()
        .replace("What the team agreed.", "What alice is proposing instead.");
    let drafted = alice
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/plan",
        )
        .header(
            "if-match",
            format!("\"{}\"", base["checksum"].as_str().unwrap()),
        )
        .json(&serde_json::json!({"content": hers}))
        .send()
        .await
        .unwrap();
    assert_eq!(drafted.status(), 200, "{:?}", drafted.text().await);

    let until = (crystalline_core::time::now() + crystalline_core::time::millis(900)).rfc3339();
    let token = f.mint_until(&alice, "plan.md", &until).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let joined: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = joined["join_key"].as_str().unwrap().to_string();
    let checksum = joined["checksum"].as_str().unwrap().to_string();
    let his = joined["content"].as_str().unwrap().replace(
        "What alice is proposing instead.",
        "Bob read this for an hour.",
    );

    // He reads and types for longer than the link lasts.
    tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;

    let refused = bob
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/plan",
        )
        .header("if-match", format!("\"{checksum}\""))
        .header("x-crystalline-join", &key)
        .json(&serde_json::json!({"content": his}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused.status(),
        403,
        "the link ran out, so the save is refused rather than rerouted: {:?}",
        refused.text().await
    );
    let problem: serde_json::Value = refused.json().await.unwrap();
    let detail = problem["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("not open to you any more") && detail.contains("fresh link"),
        "and the refusal teaches what to do next: {problem}"
    );
    assert!(
        !detail.contains("stale edit") && !detail.contains("changed since it was read"),
        "never a sentence about a document he never opened: {problem}"
    );

    // Nothing of his reached either draft: not hers, and not one of his own
    // quietly opened under his name.
    let still_hers = f.reads(&alice, "plan").await;
    assert!(
        still_hers["content"]
            .as_str()
            .unwrap()
            .contains("What alice is proposing instead."),
        "her draft is as she left it: {still_hers}"
    );
    assert!(
        !f.root.join("state/overlays/team/bob").exists(),
        "and he was given no draft of his own"
    );
}

/// Revoking one link ends the sessions on that draft, not that person's alone -
/// and the other grantee is one press from being back.
///
/// The registry ends joins by the draft they are into, which is the only thing
/// a join names. So the second grantee, whose own link alice did not touch, is
/// put outside the draft as well. That is a nudge rather than a loss: their
/// link still opens the draft, joining it again is the same one press it was
/// the first time, and the write lands where it always landed. Pinned here
/// because it is the visible edge of the ending being per-draft, and a reader
/// meeting it in the UI should find it written down rather than surprising.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoking_one_link_leaves_the_other_grantee_one_press_away() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let carol = login(f.addr, "carol").await;

    let path = f
        .draft("alice", "Fresh", "The thing alice is drafting.")
        .await;
    let for_bob = f.mint(&alice, &path).await;
    let for_carol = f.mint(&alice, &path).await;
    let mut keys = Vec::new();
    for (who, name, minted) in [(&bob, "bob", &for_bob), (&carol, "carol", &for_carol)] {
        let joined: serde_json::Value = who
            .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
            .json(&serde_json::json!({"token": minted["token"].as_str().unwrap()}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        keys.push((name, joined["join_key"].as_str().unwrap().to_string()));
    }

    let revoked = alice
        .request(
            f.addr,
            reqwest::Method::DELETE,
            &format!("/api/v1/draft-links/{}", for_bob["id"].as_i64().unwrap()),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 204, "{:?}", revoked.text().await);
    for (name, key) in &keys {
        assert!(
            f.engine.joins().get(key, name).is_none(),
            "the ending is about the draft, so {name} is outside it too"
        );
    }

    // Carol's link was not touched, so one press puts her back in, and the
    // write lands in alice's draft exactly as it did before.
    let rejoined: serde_json::Value = carol
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": for_carol["token"].as_str().unwrap()}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = rejoined["join_key"].as_str().unwrap().to_string();
    let saved = carol
        .request(
            f.addr,
            reqwest::Method::PUT,
            "/api/v1/domains/team/engrams/fresh",
        )
        .header(
            "if-match",
            format!("\"{}\"", rejoined["checksum"].as_str().unwrap()),
        )
        .header("x-crystalline-join", &key)
        .json(&serde_json::json!({"content": rejoined["content"]
            .as_str()
            .unwrap()
            .replace("The thing alice is drafting", "Carol is still welcome")}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
    let hers = f.reads(&alice, "fresh").await;
    assert!(
        hers["content"]
            .as_str()
            .unwrap()
            .contains("Carol is still welcome"),
        "and it landed in her draft: {hers}"
    );
}

// --- the agent's way in: a share-link presented in a verb --------------------

/// The scope the MCP door resolves for an account, which is what an agent's
/// verbs are threaded with.
fn as_account(name: &str) -> Scope {
    Scope::User {
        account: name.to_string(),
        admin: false,
    }
}

/// The key and the join a presented link opened, or a panic naming the other
/// answer. Every call below presents a link that opens a joinable draft, so
/// `ReadOnly` here is a failure rather than a case.
fn joined(opened: crystalline_service::engine::OpenedLink) -> (String, crystalline_service::Join) {
    match opened {
        crystalline_service::engine::OpenedLink::Joined { key, join } => (key, join),
        crystalline_service::engine::OpenedLink::ReadOnly(reason) => {
            panic!("the link was expected to open a join: {reason}")
        }
    }
}

/// The holder a stateless agent is: a modern-era peer on streamable HTTP has
/// no session at all, so its joins are keyed by the identity its token
/// resolved to and ended by idleness.
fn agent_holder(name: &str) -> crystalline_service::join::Holder {
    crystalline_service::join::Holder::Token(name.to_string())
}

/// The holder one signed-in browser session is.
fn browser_holder(session: &Session) -> crystalline_service::join::Holder {
    crystalline_service::join::Holder::Browser(session.csrf.clone())
}

/// An `append` edit of `fresh`, the shape an agent adding a line sends.
fn append_edit(line: &str) -> crystalline_service::params::EditParams {
    crystalline_service::params::EditParams {
        identifier: "fresh".to_string(),
        domain: "team".to_string(),
        operation: "append".to_string(),
        content: Some(line.to_string()),
        ..crystalline_service::params::EditParams::default()
    }
}

/// An agent presenting a link while its account's write list leaves the
/// domain out reads the draft and is told which list says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_off_the_write_list_is_handed_the_link_read_only() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    f.auth
        .set_write_list("bob", &["other".to_string()])
        .await
        .unwrap();
    let alice = login(f.addr, "alice").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    match f
        .engine
        .open_share_link(&token, &as_account("bob"), &agent_holder("bob"))
        .await
        .expect("the link still opens")
    {
        crystalline_service::engine::OpenedLink::ReadOnly(reason) => assert!(
            reason.contains("is not on the write list of 'bob'"),
            "{reason}"
        ),
        crystalline_service::engine::OpenedLink::Joined { .. } => {
            panic!("a write-list exclusion must not open a join")
        }
    }
}

/// An agent presents the link it was handed and composes into the author's
/// draft: the two browser steps in one, and the write lands where the author
/// will review it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_presenting_a_share_link_edits_inside_the_owners_draft() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (_key, join) = joined(
        f.engine
            .open_share_link(&token, &as_account("bob"), &agent_holder("bob"))
            .await
            .expect("the link opens alice's draft for bob"),
    );
    assert_eq!(join.owner, "alice");
    assert_eq!(join.path, path);
    assert_eq!(join.account, "bob");

    let receipt = f
        .engine
        .edit_engram_joined(
            &append_edit("bob's agent added this"),
            Some("bob"),
            &as_account("bob"),
            Some(&join),
        )
        .await
        .expect("a joined edit lands");
    assert_eq!(
        receipt["joined"],
        serde_json::json!("landed in alice's draft"),
        "and says whose work it changed: {receipt}"
    );
    assert_eq!(receipt["draft"], serde_json::json!(true), "{receipt}");

    let hers = f
        .engine
        .overlay_draft_at("team", "alice", &path)
        .await
        .unwrap()
        .expect("her draft is still there");
    assert!(
        hers.content.contains("bob's agent added this"),
        "her draft is where it landed: {hers:?}"
    );
    assert!(
        f.engine
            .overlay_draft_at("team", "bob", &path)
            .await
            .unwrap()
            .is_none(),
        "and he is holding nothing of his own, which is the whole point"
    );
}

/// The same agent, at the same page, with no join: refused, and told the two
/// ways forward rather than quietly forking the page into its own overlay.
///
/// **And the pin under ruling 2 rides here**: bob's BROWSER is inside alice's
/// draft the whole time - it joined through the route a person presses - so
/// the registry says his account holds a join into exactly this draft. His
/// agent, which authenticates as the same account, is holding no key and is
/// therefore inside nothing. A person joining a draft in a window has not
/// joined it for their agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_browser_join_is_not_the_agents_and_an_unjoined_edit_is_taught() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Bob's browser accepts the link AND joins the draft: from here on the
    // registry says the account bob is inside alice's draft.
    let joined: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(joined["join_key"].as_str().is_some(), "{joined}");
    assert!(
        f.engine
            .joins()
            .holds("bob", &browser_holder(&bob), "team", "alice", &path),
        "the window that pressed the button is inside the draft"
    );
    assert!(
        !f.engine
            .joins()
            .holds("bob", &agent_holder("bob"), "team", "alice", &path),
        "and his agent, which authenticates as the same account, is not"
    );

    // His agent, holding no key of its own, is not.
    let refused = f
        .engine
        .edit_engram_joined(
            &append_edit("written without joining"),
            Some("bob"),
            &as_account("bob"),
            None,
        )
        .await
        .expect_err("an unjoined edit at a granted path is refused");
    let said = refused.to_string();
    assert!(
        said.contains("Join the draft") && said.contains("your own overlay"),
        "the refusal names both ways forward: {said}"
    );
    assert!(
        f.engine
            .overlay_draft_at("team", "alice", &path)
            .await
            .unwrap()
            .expect("her draft is untouched")
            .content
            .contains("only alice has"),
        "and nothing of the refused edit reached her draft"
    );
}

/// An agent's session ending never touches the key its person's browser holds.
///
/// **The pin under ruling I1's third half.** Before the holder, `Joins::open`
/// de-duplicated per ACCOUNT, so an agent joining a draft its person's browser
/// was already inside was handed that browser's key - and on the stateless
/// transport its server object is one request, so the `Drop` at the end of
/// that request closed the key the person was working with and the next tick
/// closed their socket. A holder is what makes the two keys two keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_join_ending_leaves_the_browsers_key_alone() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    let path = f.draft("alice", "Fresh", "A page only alice has.").await;
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    let token = f.mint(&alice, &path).await["token"]
        .as_str()
        .unwrap()
        .to_string();

    let opened: serde_json::Value = bob
        .request(f.addr, reqwest::Method::POST, "/api/v1/draft-links/join")
        .json(&serde_json::json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let browser_key = opened["join_key"].as_str().unwrap().to_string();

    // His agent presents the same link. A legacy MCP session is a holder whose
    // ending is observable, which is what makes this test able to end it.
    let agent = crystalline_service::Holder::McpSession("session-1".to_string());
    let (agent_key, _join) = joined(
        f.engine
            .open_share_link(&token, &as_account("bob"), &agent)
            .await
            .expect("the link opens alice's draft for his agent too"),
    );
    assert_ne!(
        agent_key, browser_key,
        "two holders of one account are two joins"
    );

    // The agent's session ends.
    assert_eq!(f.engine.joins().end_holder(&agent), 1);
    assert_eq!(
        f.engine.joins().get(&agent_key, "bob"),
        None,
        "its own join is over"
    );
    assert!(
        f.engine.joins().get(&browser_key, "bob").is_some(),
        "and the person is still working in the draft they joined"
    );
    assert!(
        f.engine
            .joins()
            .holds("bob", &browser_holder(&bob), "team", "alice", &path),
        "which the co-editing upgrade still agrees with"
    );
}

/// The review-mode fixture the `V112` take-back tests share: the pair
/// `meeting`, `meetings` acknowledged on `meeting/intro` and on
/// `meeting/kickoff`, and alice's draft of kickoff shared with bob to read,
/// which bob has not joined.
async fn shared_v112_fixture() -> (Fixture, Session, Session, std::path::PathBuf) {
    let f = serve().await;
    let dir = f.root.join("team");
    let page = |permalink: &str, ack: bool| {
        let ack = if ack {
            "evolve_ack:\n- { rule: V112, scope: \"meeting, meetings\", note: not the same topic }\n"
        } else {
            ""
        };
        format!(
            "---\ntype: engram\ntitle: {permalink}\npermalink: {permalink}\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-07-25\n{ack}---\n\nWhat {permalink} holds.\n\n- [fact] one line\n- [fact] two lines\n"
        )
    };
    for (path, ack) in [
        ("meeting/agenda", false),
        ("meeting/intro", true),
        ("meeting/kickoff", true),
        ("meetings/a", false),
        ("meetings/b", false),
        ("meetings/c", false),
        ("meetings/d", false),
    ] {
        let abs = dir.join(format!("{path}.md"));
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, page(path, ack)).unwrap();
    }
    f.engine.sync(None).await.unwrap();

    // alice drafts over kickoff and shares it with bob to read.
    let mut over = append_edit("alice's line");
    over.identifier = "meeting/kickoff".to_string();
    f.engine
        .edit_engram_as(&over, Some("alice"), &as_account("alice"))
        .await
        .unwrap();
    let alice = login(f.addr, "alice").await;
    let bob = login(f.addr, "bob").await;
    bob_holds(&f, &alice, &bob, "meeting/kickoff.md").await;
    (f, alice, bob, dir)
}

/// `remove V112` takes the pair back on every engram of the two folders, and
/// in a domain in review mode each of those rewrites is a draft of the
/// caller's own. A page another account drafted over and shared with the
/// caller to read, not joined, is left as it is and named on the receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_v112_skips_and_names_a_page_shared_to_read() {
    let _serialized = crate::support::maintenance_guard().await;
    let (f, _alice, bob, dir) = shared_v112_fixture().await;

    let receipt = f
        .engine
        .edit_engram_as(
            &crystalline_service::params::EditParams {
                identifier: "meeting/agenda".to_string(),
                domain: "team".to_string(),
                operation: "set_frontmatter".to_string(),
                key: Some("evolve_ack".to_string()),
                value: Some("remove V112".to_string()),
                ..crystalline_service::params::EditParams::default()
            },
            Some("bob"),
            &as_account("bob"),
        )
        .await
        .unwrap();
    assert_eq!(receipt["evolve_ack_removed"], "V112", "{receipt}");
    assert_eq!(
        receipt["evolve_ack_removed_from"],
        serde_json::json!(["meeting/intro"]),
        "{receipt}"
    );
    let skipped = &receipt["evolve_ack_not_removed_from"];
    assert_eq!(skipped[0]["permalink"], "meeting/kickoff", "{receipt}");
    assert!(
        skipped[0]["reason"]
            .as_str()
            .unwrap()
            .contains("shared with you to read"),
        "{receipt}"
    );
    assert_eq!(skipped.as_array().unwrap().len(), 1, "{receipt}");

    // Review mode: the take-back on intro is bob's draft, the team's file is
    // untouched, and alice's draft of kickoff still holds its entry.
    let on_disk = std::fs::read_to_string(dir.join("meeting/intro.md")).unwrap();
    assert!(on_disk.contains("meeting, meetings"), "{on_disk}");
    let bobs = f
        .engine
        .read_engram(&read_as("meeting/intro"), &as_account("bob"))
        .await
        .unwrap();
    assert!(
        !bobs["content"].as_str().unwrap().contains("evolve_ack"),
        "{bobs}"
    );
    let alices = f
        .engine
        .read_engram(&read_as("meeting/kickoff"), &as_account("alice"))
        .await
        .unwrap();
    let entries = &alices["frontmatter"]["extra"]["evolve_ack"];
    assert_eq!(entries.as_array().map(Vec::len), Some(1), "{alices}");
    assert_eq!(entries[0]["rule"], "V112", "{alices}");
    assert_eq!(entries[0]["scope"], "meeting, meetings", "{alices}");

    // Fluid's withdraw, now that the pair's entry stands only on the page bob
    // may not rewrite: not a 404 "nothing to withdraw" but a 409 naming it.
    let withdrawn = bob
        .request(
            f.addr,
            reqwest::Method::DELETE,
            "/api/v1/domains/team/evolve/ack",
        )
        .json(&serde_json::json!({"permalink": "meeting/agenda", "rule": "V112"}))
        .send()
        .await
        .unwrap();
    assert_eq!(withdrawn.status(), 409);
    let problem: serde_json::Value = withdrawn.json().await.unwrap();
    let detail = problem["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("meeting/kickoff") && detail.contains("shared with you to read"),
        "{problem}"
    );

    // The agent's `remove V112` meets the same state with the same variant
    // the REST answer comes from: a conflict, not an invalid request.
    let refused = f
        .engine
        .edit_engram_as(
            &crystalline_service::params::EditParams {
                identifier: "meeting/agenda".to_string(),
                domain: "team".to_string(),
                operation: "set_frontmatter".to_string(),
                key: Some("evolve_ack".to_string()),
                value: Some("remove V112".to_string()),
                ..crystalline_service::params::EditParams::default()
            },
            Some("bob"),
            &as_account("bob"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, crystalline_service::EngineError::Conflict(m)
            if m.contains("meeting/kickoff") && m.contains("shared with you to read")),
        "{refused:?}"
    );
}

/// Fluid's withdrawal that takes the pair back on some pages and has to leave
/// it on one answers 409, not 204: the row stays silenced, and the detail
/// names the page left with its reason and the pages whose entries went.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_withdrawal_that_leaves_an_entry_behind_answers_409() {
    let _serialized = crate::support::maintenance_guard().await;
    let (f, _alice, bob, _dir) = shared_v112_fixture().await;

    let withdrawn = bob
        .request(
            f.addr,
            reqwest::Method::DELETE,
            "/api/v1/domains/team/evolve/ack",
        )
        .json(&serde_json::json!({"permalink": "meeting/agenda", "rule": "V112"}))
        .send()
        .await
        .unwrap();
    assert_eq!(withdrawn.status(), 409);
    let problem: serde_json::Value = withdrawn.json().await.unwrap();
    let detail = problem["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("taken back on 'meeting/intro'")
            && detail.contains("stays on 'meeting/kickoff'")
            && detail.contains("shared with you to read"),
        "{problem}"
    );
    let bobs = f
        .engine
        .read_engram(&read_as("meeting/intro"), &as_account("bob"))
        .await
        .unwrap();
    assert!(
        !bobs["content"].as_str().unwrap().contains("evolve_ack"),
        "the entry that could go went: {bobs}"
    );
}

/// A draft that moves to another folder takes its own relative links along:
/// they were written from its old folder, so they are rebased onto the new
/// one and still land on the team's file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_moved_draft_rebases_its_own_relative_links() {
    let _serialized = crate::support::maintenance_guard().await;
    let f = serve().await;
    std::fs::write(
        f.root.join("team/guide.md"),
        "---\ntype: engram\ntitle: Guide\npermalink: guide\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Guide\n\nThe team's guide.\n",
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    let path = draft_in(
        &f,
        "alice",
        "notes",
        "Deploy",
        "See [the guide](../guide.md).",
    )
    .await;
    let receipt = f
        .engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                identifier: path.trim_end_matches(".md").to_string(),
                domain: "team".to_string(),
                destination: "ops/deep/deploy.md".to_string(),
                destination_domain: None,
                permalink: None,
                update_links: None,
            },
            &as_account("alice"),
        )
        .await
        .expect("the draft moves");
    assert_eq!(receipt["draft"], true, "{receipt}");
    let permalink = receipt["to"]["permalink"].as_str().unwrap().to_string();

    let read = f
        .engine
        .read_engram(&read_as(&permalink), &as_account("alice"))
        .await
        .unwrap();
    assert!(
        read["content"]
            .as_str()
            .unwrap()
            .contains("See [the guide](../../guide.md)."),
        "{read}"
    );
    let links = read["links"].as_array().unwrap();
    assert_eq!(links.len(), 1, "{read}");
    assert_eq!(links[0]["resolved"], true, "{read}");
    assert_eq!(links[0]["permalink"], "guide", "{read}");
}
