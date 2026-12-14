//! Owner-private domains and the gate to the connected sources: only a
//! page in a domain nobody but the owner (or an instance admin standing in
//! for the owner) may read, with no GitHub origin, may cite a domain a
//! connected server serves, and only when the owner writes it.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crystalline_core::config::OriginConfig;
use crystalline_remote::SourceSet;
use crystalline_service::ReflectionCaller;
use crystalline_service::engine::caller_is_owner;
use crystalline_service::mcp::McpServer;
use crystalline_service::params::WriteReflectionParams;
use crystalline_service::read_limit::{Limit, within};
use crystalline_service::rest::{AuthStore, MemberLevel, ReflectionLevel, Role};
use crystalline_service::{DomainAccess, Scope};

use serde_json::{Value, json};

use crate::assets_mcp::{call, serve_mcp};
use crate::fixture::{Fx, fixture, fixture_with};
use crate::support::McpTestSession;

/// `eng` with an accounts store installed: `boss` an instance admin, `ann`
/// an instance editor.
async fn with_accounts() -> (Fx, Arc<AuthStore>) {
    let fx = fixture(&[]).await;
    let auth = Arc::new(
        AuthStore::open(&fx.tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("boss", "boss", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    auth.add_user("ann", "ann", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    fx.engine
        .set_domain_access(Arc::new(DomainAccess::new(auth.clone())));
    (fx, auth)
}

/// Install an empty set of connected sources, as the daemon does at start.
fn mount(fx: &Fx) {
    fx.engine.set_sources(Arc::new(SourceSet::load(
        fx.tmp.path().join("remote"),
        fx.engine.local_domains(),
        |_| None,
    )));
}

fn user(name: &str, admin: bool) -> Scope {
    Scope::User {
        account: name.into(),
        admin,
    }
}

#[tokio::test]
async fn a_local_domain_with_no_accounts_store_is_owner_private() {
    let fx = fixture(&[]).await;
    assert!(fx.engine.owner_private("eng").await.unwrap());
    assert!(
        !fx.engine.owner_private("nowhere").await.unwrap(),
        "a domain nobody registered is no owner's"
    );
}

#[tokio::test]
async fn a_stack_that_cannot_tell_its_readers_has_no_owner_private_domain() {
    let fx = fixture(&[]).await;
    fx.engine
        .set_domain_access_unavailable("the accounts store is locked".into());
    assert!(!fx.engine.owner_private("eng").await.unwrap());

    let late = fixture(&[]).await;
    late.engine
        .set_domain_access_absent(late.tmp.path().to_path_buf());
    assert!(
        !late.engine.owner_private("eng").await.unwrap(),
        "an accounts store that appeared after the start"
    );
}

#[tokio::test]
async fn a_domain_another_account_may_read_is_not_owner_private() {
    let (fx, auth) = with_accounts().await;
    auth.set_domain_visibility("eng", true, "boss")
        .await
        .unwrap();
    assert!(
        fx.engine.owner_private("eng").await.unwrap(),
        "private to an admin, nobody else reads it"
    );

    auth.upsert_domain_member("eng", "ann", MemberLevel::Viewer, None, "boss")
        .await
        .unwrap();
    assert!(
        !fx.engine.owner_private("eng").await.unwrap(),
        "ann reads its engrams"
    );

    // Its Reflection alone is a right on it too.
    auth.upsert_domain_member(
        "eng",
        "ann",
        MemberLevel::None,
        Some(ReflectionLevel::Reader),
        "boss",
    )
    .await
    .unwrap();
    assert!(
        !fx.engine.owner_private("eng").await.unwrap(),
        "ann reads its Reflection"
    );
}

#[tokio::test]
async fn a_shared_domain_is_not_owner_private() {
    let (fx, _auth) = with_accounts().await;
    assert!(!fx.engine.owner_private("eng").await.unwrap());
}

#[tokio::test]
async fn a_domain_with_a_github_origin_is_not_owner_private() {
    let fx = fixture_with(&[], |cfg, _| {
        cfg.domains.get_mut("eng").unwrap().origin = Some(OriginConfig {
            repo: "acme/kb".into(),
            path: None,
            branch: Some("main".into()),
            poll_secs: None,
        });
    })
    .await;
    assert!(!fx.engine.owner_private("eng").await.unwrap());
}

#[tokio::test]
async fn a_non_admin_caller_may_not_reach_mounts() {
    let (fx, auth) = with_accounts().await;
    auth.set_domain_visibility("eng", true, "boss")
        .await
        .unwrap();
    mount(&fx);
    assert!(fx.engine.owner_private("eng").await.unwrap());
    for scope in [user("ann", false), Scope::Anonymous] {
        assert!(!caller_is_owner(&scope), "{scope:?}");
        assert!(
            !fx.engine.may_reach_mounts("eng", &scope).await.unwrap(),
            "{scope:?}"
        );
    }
}

#[tokio::test]
async fn an_admin_caller_may_reach_mounts_for_an_owner_private_domain() {
    let (fx, auth) = with_accounts().await;
    auth.set_domain_visibility("eng", true, "boss")
        .await
        .unwrap();
    let admin = user("boss", true);
    assert!(
        !fx.engine.may_reach_mounts("eng", &admin).await.unwrap(),
        "nothing is connected yet"
    );

    mount(&fx);
    for scope in [admin.clone(), Scope::Unrestricted] {
        assert!(caller_is_owner(&scope), "{scope:?}");
        assert!(
            fx.engine.may_reach_mounts("eng", &scope).await.unwrap(),
            "{scope:?}"
        );
    }

    // An unattended request does not reach them (yet).
    let limited = within(
        Some(Limit::default()),
        fx.engine.may_reach_mounts("eng", &admin),
    )
    .await
    .unwrap();
    assert!(!limited, "a read limit closes the connected sources");

    // Once ann may read the domain, its pages no longer reach them.
    auth.upsert_domain_member("eng", "ann", MemberLevel::Viewer, None, "boss")
        .await
        .unwrap();
    assert!(!fx.engine.may_reach_mounts("eng", &admin).await.unwrap());
}

#[tokio::test]
async fn a_name_a_connected_server_holds_is_never_owner_private() {
    let fx = fixture(&[]).await;
    assert!(fx.engine.owner_private("eng").await.unwrap());
    // A server `acme` that hands out the name `eng` and has never answered:
    // its `sources.json` record holds the name, with no cache and no network.
    let remote = fx.tmp.path().join("remote");
    crystalline_remote::update_sources(&remote, |file| {
        file.upsert(crystalline_remote::SourceRecord {
            url: "http://127.0.0.1:9".to_string(),
            name: "acme".to_string(),
            account: "ada".to_string(),
            kind: crystalline_remote::CredentialKind::Token,
            token_endpoint: None,
            revocation_endpoint: None,
            connected_at: crystalline_core::time::now(),
            mounts: vec![crystalline_remote::MountRecord {
                remote: "eng".to_string(),
                local: "eng".to_string(),
            }],
            domains: None,
            from_env: false,
        });
        Ok(())
    })
    .unwrap();
    mount(&fx);
    assert!(!fx.engine.owner_private("eng").await.unwrap());
    assert!(
        !fx.engine
            .may_reach_mounts("eng", &Scope::Unrestricted)
            .await
            .unwrap()
    );
}

// ---------------------------------------------------------------------------
// A page of an owner-private domain cites engrams a connected server serves.
// ---------------------------------------------------------------------------

/// The remote domain the fake server `team` serves, mounted here as `corp`.
const REMOTE: &str = "handbook";
/// The engram the fake server holds, and its checksum there.
const HELD: &str = "guides/onboarding";
const HELD_SUM: &str = "5e1f0c";
/// What `remote.deadline_ms` is set to in these tests.
const DEADLINE: Duration = Duration::from_millis(400);

/// `eng` with Reflection on and a short `remote.deadline_ms`; owner-private
/// while no accounts store is installed.
async fn personal() -> Fx {
    fixture_with(
        &[("MANIFEST.md", &crate::fixture::manifest("reflection: on\n"))],
        |cfg, _| {
            cfg.remote = Some(crystalline_core::config::RemoteConfig {
                deadline_ms: Some(DEADLINE.as_millis() as u64),
            });
        },
    )
    .await
}

/// A fake server's ctl endpoint that answers `engram_facts` for
/// [`HELD`] alone (or, `cut`, with nothing and `truncated`), counting the
/// calls it takes.
fn facts_app(calls: Arc<AtomicUsize>, cut: bool) -> axum::Router {
    axum::Router::new().route(
        "/api/v1/ctl",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let calls = calls.clone();
            async move {
                if body["tool"] == "engram_facts" {
                    calls.fetch_add(1, Ordering::SeqCst);
                }
                let facts: Vec<Value> = body["args"]["permalinks"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|p| !cut && p == HELD)
                    .map(|_| {
                        json!({
                            "permalink": HELD,
                            "title": "Onboarding",
                            "status": "current",
                            "checksum": HELD_SUM,
                            "mtime": 1_700_000_000,
                        })
                    })
                    .collect();
                axum::Json(json!({
                    "v": 1,
                    "ok": true,
                    "data": {
                        "domain": REMOTE,
                        "facts": facts,
                        "truncated": cut,
                        "web_url_template": "https://team.example/d/{domain}/e/{permalink}",
                    }
                }))
            }
        }),
    )
}

/// A fake server's ctl endpoint that takes the call and answers nothing
/// for ten seconds.
fn silent_app() -> axum::Router {
    axum::Router::new().route(
        "/api/v1/ctl",
        axum::routing::post(|| async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            axum::Json(json!({ "v": 1, "ok": true, "data": {} }))
        }),
    )
}

/// Connect the server at `url` to `fx` as `team`, its [`REMOTE`] mounted
/// as `corp`, with a pasted token on file, and load the source set.
fn connect_team_at(fx: &Fx, url: &str) {
    register_team(fx, url);
    mount(fx);
}

/// [`connect_team_at`]'s files, without loading the source set.
fn register_team(fx: &Fx, url: &str) {
    use crystalline_remote::{
        Cached, CredentialKind, MountRecord, ROUTING_FILE, ServerCredential, ServerCredentialStore,
        SourceRecord, update_sources, write_cached,
    };
    let remote = fx.tmp.path().join("remote");
    let record = SourceRecord {
        url: url.to_string(),
        name: "team".to_string(),
        account: "keeper".to_string(),
        kind: CredentialKind::Token,
        token_endpoint: None,
        revocation_endpoint: None,
        connected_at: crystalline_core::time::now(),
        mounts: vec![MountRecord {
            remote: REMOTE.into(),
            local: "corp".into(),
        }],
        domains: None,
        from_env: false,
    };
    ServerCredentialStore::save_resolving(
        &record.key(),
        &record.host_dir(&remote),
        &ServerCredential::token(
            "cmt_team".into(),
            url.to_string(),
            "keeper".into(),
            crystalline_core::time::now(),
        ),
    )
    .unwrap();
    write_cached(
        &record.host_dir(&remote),
        ROUTING_FILE,
        &Cached {
            account: "keeper".into(),
            etag: "e".into(),
            fetched_at: crystalline_core::time::now(),
            data: json!({ "read_only": false, "domains": [{ "name": REMOTE, "bullets": [], "origin": null }] }),
            last_failure: None,
        },
    )
    .unwrap();
    update_sources(&remote, |file| {
        file.upsert(record.clone());
        Ok(())
    })
    .unwrap();
}

/// Serve `app` on a loopback port; its address.
async fn serve(app: axum::Router) -> String {
    crystalline_remote::warm_http_client().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

/// Serve `app` on a loopback port and connect it as `team`.
async fn connect_team(fx: &Fx, app: axum::Router) {
    let url = serve(app).await;
    connect_team_at(fx, &url);
}

/// A write of `overview.md` whose one section cites `sources`.
fn citing(sources: &[&str]) -> WriteReflectionParams {
    WriteReflectionParams {
        domain: "eng".into(),
        path: "overview.md".into(),
        markdown: Some("# Overview\n\nFor me.\n\n## Onboarding\n\nHow I joined.\n".into()),
        sources: BTreeMap::from([(
            "Onboarding".to_string(),
            sources.iter().map(|s| s.to_string()).collect(),
        )]),
        ..Default::default()
    }
}

fn page_written(fx: &Fx) -> bool {
    fx.root.join("reflections/overview.md").exists()
}

/// The sources the stored page records, over all its sections.
fn stored_sources(fx: &Fx) -> Vec<crystalline_core::reflection::SourceRef> {
    let text = std::fs::read_to_string(fx.root.join("reflections/overview.md")).unwrap();
    crystalline_core::reflection::read_provenance(&text)
        .sections
        .into_values()
        .flat_map(|record| record.sources)
        .collect()
}

#[tokio::test]
async fn an_owner_private_page_cites_a_connected_engram() {
    let fx = personal().await;
    let calls = Arc::new(AtomicUsize::new(0));
    connect_team(&fx, facts_app(calls.clone(), false)).await;

    let written = fx
        .engine
        .write_reflection(
            &citing(&["crystalline://corp/guides/onboarding"]),
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap();
    assert_eq!(written["curated"], true, "{written}");
    let stored = stored_sources(&fx);
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(
        stored[0].domain.as_deref(),
        Some(REMOTE),
        "the server's name"
    );
    assert_eq!(
        stored[0].server.as_deref(),
        Some(
            crystalline_remote::server_key(&fx.engine.sources().unwrap().records()[0].url).as_str()
        )
    );
    assert_eq!(stored[0].engram, HELD);
    assert_eq!(stored[0].checksum, HELD_SUM, "the server's checksum");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one call for the write");
}

/// A stdio session reaches the connected sources too, and asks the server
/// once per write, whatever the session works out before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stdio_session_cites_a_connected_engram_with_one_call() {
    let fx = personal().await;
    let calls = Arc::new(AtomicUsize::new(0));
    connect_team(&fx, facts_app(calls.clone(), false)).await;
    let (client, _server) = serve_mcp(McpServer::new(fx.engine.clone())).await;
    let mut args = serde_json::to_value(citing(&["crystalline://corp/guides/onboarding"])).unwrap();
    args["sources"] = json!({ "Onboarding": ["crystalline://corp/guides/onboarding"] });
    let answer = call(client.peer(), "write_reflection", args).await;
    assert_ne!(answer["isError"], true, "{answer}");
    assert_eq!(stored_sources(&fx)[0].checksum, HELD_SUM);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one call for the write");
}

#[tokio::test]
async fn a_page_that_is_not_owner_private_still_refuses_a_connected_source() {
    let (fx, _auth) = with_accounts().await;
    let p = citing(&["crystalline://corp/guides/onboarding"]);
    let reflecting = |fx: &Fx| {
        std::fs::write(
            fx.root.join("MANIFEST.md"),
            crate::fixture::manifest("reflection: on\n"),
        )
        .unwrap();
    };
    reflecting(&fx);
    fx.engine.sync(None).await.unwrap();
    let before = fx
        .engine
        .write_reflection(&p, &ReflectionCaller::owner())
        .await
        .unwrap_err()
        .to_string();
    connect_team(&fx, facts_app(Arc::new(AtomicUsize::new(0)), false)).await;
    assert!(!fx.engine.owner_private("eng").await.unwrap(), "shared");
    let after = fx
        .engine
        .write_reflection(&p, &ReflectionCaller::owner())
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(after, before, "the unknown-domain refusal, byte for byte");
    assert!(!page_written(&fx));
}

#[tokio::test]
async fn a_connected_source_to_a_missing_engram_is_refused() {
    let fx = personal().await;
    connect_team(&fx, facts_app(Arc::new(AtomicUsize::new(0)), false)).await;
    let err = fx
        .engine
        .write_reflection(
            &citing(&["crystalline://corp/guides/nobody"]),
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "no engram 'crystalline://corp/guides/nobody' to name as a source"
    );
    assert!(!page_written(&fx));
}

#[tokio::test]
async fn a_connected_server_that_cuts_its_answer_refuses_the_write() {
    let fx = personal().await;
    connect_team(&fx, facts_app(Arc::new(AtomicUsize::new(0)), true)).await;
    let err = fx
        .engine
        .write_reflection(
            &citing(&["crystalline://corp/guides/onboarding"]),
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "team could not report all cited engrams; the page was not written - try again"
    );
    assert!(!page_written(&fx));
}

/// A server that takes the call and stays silent: under the short limit of
/// a facts call that reads as a server that cannot be reached (a dropped VPN
/// looks the same), so the write says so, within the deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_waits_for_no_offline_server_longer_than_the_deadline_and_is_refused() {
    let fx = personal().await;
    connect_team(&fx, silent_app()).await;
    let (client, _server) = serve_mcp(McpServer::new(fx.engine.clone())).await;
    let mut args = serde_json::to_value(citing(&[])).unwrap();
    args["sources"] = json!({ "Onboarding": ["crystalline://corp/guides/onboarding"] });
    let started = Instant::now();
    let answer = call(client.peer(), "write_reflection", args).await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < DEADLINE + Duration::from_secs(1),
        "waited {elapsed:?}"
    );
    assert_eq!(answer["isError"], true, "{answer}");
    assert_eq!(
        answer["content"][0]["text"],
        "team cannot be reached right now; the page was not written - try again",
        "{answer}"
    );
    assert!(!page_written(&fx));
}

/// A server that took the call and is up but slow (the one case a facts
/// call tells apart: its limit is longer than one domain's) did not answer
/// in time, and says so.
#[tokio::test]
async fn a_slow_connected_server_refuses_the_write_in_time() {
    let fx = personal().await;
    register_team(&fx, &serve(silent_app()).await);
    fx.engine.set_sources(Arc::new(
        SourceSet::load(
            fx.tmp.path().join("remote"),
            fx.engine.local_domains(),
            |_| None,
        )
        .with_limits(crystalline_remote::Limits {
            one_domain: Duration::from_millis(100),
            ..Default::default()
        }),
    ));
    let started = Instant::now();
    let err = fx
        .engine
        .write_reflection(
            &citing(&["crystalline://corp/guides/onboarding"]),
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(started.elapsed() < DEADLINE + Duration::from_secs(1));
    assert_eq!(
        err,
        "team did not answer in time; the page was not written - try again"
    );
    assert!(!page_written(&fx));
}

#[tokio::test]
async fn a_connected_server_that_cannot_be_reached_refuses_the_write() {
    let fx = personal().await;
    crystalline_remote::warm_http_client().await;
    // A port that was bound and is closed again: nothing listens there.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    connect_team_at(&fx, &url);
    let started = Instant::now();
    let err = fx
        .engine
        .write_reflection(
            &citing(&["crystalline://corp/guides/onboarding"]),
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(started.elapsed() < DEADLINE + Duration::from_secs(1));
    assert_eq!(
        err,
        "team cannot be reached right now; the page was not written - try again"
    );
    assert!(!page_written(&fx));
}

/// The JSON-RPC message in a raw HTTP answer.
fn rpc_message(raw: &str) -> Value {
    raw.lines()
        .filter_map(|line| line.strip_prefix("data: ").or(Some(line)))
        .find_map(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .filter(|v| v.get("jsonrpc").is_some())
        })
        .unwrap_or_else(|| panic!("no JSON-RPC message in:\n{raw}"))
}

/// An instance admin over MCP on HTTP is no machine owner: the connected
/// sources stay closed to their writes, with the refusal an unknown domain
/// gets, while the same admin's write through the JSON API reaches them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_over_http_mcp_cannot_cite_a_connected_engram() {
    let fx = fixture_with(
        &[("MANIFEST.md", &crate::fixture::manifest("reflection: on\n"))],
        |cfg, _| {
            cfg.auth = Some(crystalline_core::config::AuthConfig {
                mcp: Some(true),
                oauth: Some(false),
                ..Default::default()
            });
            cfg.remote = Some(crystalline_core::config::RemoteConfig {
                deadline_ms: Some(DEADLINE.as_millis() as u64),
            });
        },
    )
    .await;
    let auth = Arc::new(
        AuthStore::open(&fx.tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("boss", "boss", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    fx.engine
        .set_domain_access(Arc::new(DomainAccess::new(auth.clone())));
    auth.set_domain_visibility("eng", true, "boss")
        .await
        .unwrap();
    let token = auth.issue_mcp_token("boss", "agent").await.unwrap().token;
    let router = crystalline_service::daemon::http_router(
        fx.engine.clone(),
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
    let p = citing(&["crystalline://corp/guides/onboarding"]);
    let args = serde_json::to_value(&p).unwrap();
    let session = McpTestSession::open(&addr, Some(&token)).await;
    let before = rpc_message(&session.call_tool("write_reflection", args.clone()).await);
    assert!(
        before.to_string().contains("corp"),
        "the unknown-domain refusal names the spelling: {before}"
    );

    connect_team(&fx, facts_app(Arc::new(AtomicUsize::new(0)), false)).await;
    let admin = user("boss", true);
    assert!(fx.engine.may_reach_mounts("eng", &admin).await.unwrap());
    let after = rpc_message(&session.call_tool("write_reflection", args).await);
    assert_eq!(
        after.get("error"),
        before.get("error"),
        "the same bytes: {after}"
    );
    assert_eq!(after.get("result"), before.get("result"), "{after}");
    assert!(!page_written(&fx));

    // The same admin through the JSON API is the owner's stand-in.
    fx.engine
        .write_reflection(&p, &ReflectionCaller::person(admin, "boss"))
        .await
        .unwrap();
    assert_eq!(stored_sources(&fx)[0].checksum, HELD_SUM);
}
