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
pub(crate) const REMOTE: &str = "handbook";
/// The engram the fake server holds, and its checksum there.
pub(crate) const HELD: &str = "guides/onboarding";
const HELD_SUM: &str = "5e1f0c";
/// What `remote.deadline_ms` is set to in these tests.
pub(crate) const DEADLINE: Duration = Duration::from_millis(400);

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
pub(crate) fn connect_team_at(fx: &Fx, url: &str) {
    register_team(fx, url);
    mount(fx);
}

/// [`connect_team_at`]'s files, without loading the source set.
fn register_team(fx: &Fx, url: &str) {
    register_team_mounting(fx, url, &[(REMOTE, "corp")]);
}

/// [`register_team`] with `mounts` (the server's name, this machine's
/// name) in place of [`REMOTE`] as `corp`.
fn register_team_mounting(fx: &Fx, url: &str, mounts: &[(&str, &str)]) {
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
        mounts: mounts
            .iter()
            .map(|(remote, local)| MountRecord {
                remote: remote.to_string(),
                local: local.to_string(),
            })
            .collect(),
        domains: None,
        from_env: false,
    };
    let offered: Vec<Value> = mounts
        .iter()
        .map(|(remote, _)| json!({ "name": remote, "bullets": [], "origin": null }))
        .collect();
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
            data: json!({ "read_only": false, "domains": offered }),
            last_failure: None,
        },
    )
    .unwrap();
    // Connected anew: what was mounted before is replaced.
    update_sources(&remote, |file| {
        file.sources.retain(|s| s.name != record.name);
        file.upsert(record.clone());
        Ok(())
    })
    .unwrap();
}

/// Serve `app` on a loopback port; its address.
pub(crate) async fn serve(app: axum::Router) -> String {
    crystalline_remote::warm_http_client().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

/// Serve `app` on a loopback port and connect it as `team`.
pub(crate) async fn connect_team(fx: &Fx, app: axum::Router) {
    let url = serve(app).await;
    connect_team_at(fx, &url);
}

/// A write of `overview.md` whose one section cites `sources`.
pub(crate) fn citing(sources: &[&str]) -> WriteReflectionParams {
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
    let ann = ReflectionCaller::person(user("ann", false), "ann");
    let refusal = |caller: ReflectionCaller| {
        let fx = &fx;
        let p = &p;
        async move {
            fx.engine
                .write_reflection(p, &caller)
                .await
                .unwrap_err()
                .to_string()
        }
    };
    let before = refusal(ReflectionCaller::owner()).await;
    let ann_before = refusal(ann.clone()).await;
    connect_team(&fx, facts_app(Arc::new(AtomicUsize::new(0)), false)).await;
    assert!(!fx.engine.owner_private("eng").await.unwrap(), "shared");
    assert_eq!(
        refusal(ann.clone()).await,
        ann_before,
        "anyone but the owner: the unknown-domain refusal, byte for byte"
    );
    // The owner sees `corp` in the domain list, and is told why and how.
    let after = refusal(ReflectionCaller::owner()).await;
    assert_ne!(after, before);
    assert_eq!(
        after,
        "'crystalline://corp/guides/onboarding': 'corp' comes from a connected server, and only a page in a domain only you read may cite it. this instance has accounts, and 'eng' is shared with all of them; once it is private, the other accounts lose the domain and the instance admins keep it. Make it private with: crystalline domain visibility eng private --owner boss.",
    );
    let boss = ReflectionCaller::person(user("boss", true), "boss");
    assert!(
        refusal(boss)
            .await
            .ends_with("crystalline domain visibility eng private --owner boss."),
        "an admin is named as the owner"
    );
    assert!(!page_written(&fx));
}

/// Final review, Important 1: `configure` with a domain tells the owner
/// whether it is owner-private, and why not; nobody else hears of it.
#[tokio::test]
async fn domain_settings_show_the_owner_whether_a_domain_is_owner_private() {
    let (fx, auth) = with_accounts().await;
    let shown = fx
        .engine
        .domain_settings("eng", &user("boss", true))
        .await
        .unwrap();
    assert_eq!(shown["owner_private"], false, "{shown}");
    assert_eq!(
        shown["owner_private_why"],
        "this instance has accounts, and 'eng' is shared with all of them; once it is private, the other accounts lose the domain and the instance admins keep it. Make it private with: crystalline domain visibility eng private --owner boss"
    );
    let ann = fx
        .engine
        .domain_settings("eng", &user("ann", false))
        .await
        .unwrap();
    assert!(ann.get("owner_private").is_none(), "{ann}");
    auth.set_domain_visibility("eng", true, "boss")
        .await
        .unwrap();
    let shown = fx
        .engine
        .domain_settings("eng", &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(shown["owner_private"], true, "{shown}");
    assert!(shown.get("owner_private_why").is_none(), "{shown}");
}

/// Final review, Important 1: the condition a domain fails is named.
#[tokio::test]
async fn not_owner_private_names_the_failed_condition() {
    use crystalline_service::engine::NotOwnerPrivate;
    let (fx, auth) = with_accounts().await;
    assert_eq!(
        fx.engine.not_owner_private("eng").await.unwrap(),
        Some(NotOwnerPrivate::Shared)
    );
    auth.set_domain_visibility("eng", true, "boss")
        .await
        .unwrap();
    assert_eq!(fx.engine.not_owner_private("eng").await.unwrap(), None);
    auth.upsert_domain_member("eng", "ann", MemberLevel::Viewer, None, "boss")
        .await
        .unwrap();
    assert_eq!(
        fx.engine.not_owner_private("eng").await.unwrap(),
        Some(NotOwnerPrivate::Member("ann".into()))
    );
    assert_eq!(
        fx.engine.not_owner_private("nowhere").await.unwrap(),
        Some(NotOwnerPrivate::Unknown)
    );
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

// ---------------------------------------------------------------------------
// Reading and tracking connected sources.
// ---------------------------------------------------------------------------

/// Per permalink: checksum, status and change time.
type Held = BTreeMap<String, (String, String, i64)>;

/// What the fake server `team` holds: per permalink its checksum, status
/// and change time; whether it stays silent; how many facts calls it took.
#[derive(Clone, Default)]
pub(crate) struct Team {
    pub(crate) calls: Arc<AtomicUsize>,
    held: Arc<std::sync::Mutex<Held>>,
    pub(crate) down: Arc<std::sync::atomic::AtomicBool>,
    /// Whether it answers `truncated`, as a server past its cap does.
    cut: Arc<std::sync::atomic::AtomicBool>,
    /// Per facts call: the domain asked for and the run limit it carried.
    asked: Arc<std::sync::Mutex<Vec<Asked>>>,
}

/// One facts call the fake server answered: the domain asked for and the
/// run limit it carried.
type Asked = (String, Option<Value>);

impl Team {
    /// [`HELD`] with [`HELD_SUM`], current, changed long ago.
    pub(crate) fn new() -> Team {
        let team = Team::default();
        team.set(HELD, HELD_SUM, "current", 1_700_000_000);
        team
    }

    fn set(&self, permalink: &str, checksum: &str, status: &str, mtime: i64) {
        self.held.lock().unwrap().insert(
            permalink.to_string(),
            (checksum.to_string(), status.to_string(), mtime),
        );
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// The ctl endpoint answering `engram_facts` from what it holds.
    pub(crate) fn app(&self) -> axum::Router {
        let team = self.clone();
        axum::Router::new().route(
            "/api/v1/ctl",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let team = team.clone();
                async move {
                    if body["tool"] == "engram_facts" {
                        team.calls.fetch_add(1, Ordering::SeqCst);
                        team.asked.lock().unwrap().push((
                            body["args"]["domain"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string(),
                            body.get("run_limit").cloned(),
                        ));
                    }
                    if team.down.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                    let held = team.held.lock().unwrap().clone();
                    let list = |key: &str| -> Vec<String> {
                        body["args"][key]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    };
                    let (permalinks, folders) = (list("permalinks"), list("folders"));
                    // A folder glob as `<prefix>/**` or `**`, all these tests use.
                    let in_folder = |p: &str| {
                        folders.iter().any(|glob| {
                            glob == "**"
                                || glob
                                    .strip_suffix("**")
                                    .is_some_and(|prefix| p.starts_with(prefix))
                        })
                    };
                    let facts: Vec<Value> = held
                        .iter()
                        .filter(|(p, _)| permalinks.contains(p) || in_folder(p))
                        .map(|(p, (checksum, status, mtime))| {
                            json!({
                                "permalink": p,
                                "title": "Onboarding",
                                "status": status,
                                "checksum": checksum,
                                "mtime": mtime,
                            })
                        })
                        .collect();
                    // A 0.39.0 server says it kept to a run's limit.
                    axum::Json(json!({
                        "v": 1,
                        "ok": true,
                        "run_limit_applied": body.get("run_limit").is_some(),
                        "data": {
                            "domain": body["args"]["domain"],
                            "facts": facts,
                            "truncated": team.cut.load(Ordering::SeqCst),
                            "web_url_template": "https://team.example/d/{domain}/e/{permalink}",
                        }
                    }))
                }
            }),
        )
    }
}

/// `personal()` with `team` connected and `overview.md` written by the
/// owner, citing [`HELD`] on it; the call count starts at zero.
async fn cited_page() -> (Fx, Team) {
    let fx = personal().await;
    let team = Team::new();
    connect_team(&fx, team.app()).await;
    fx.engine
        .write_reflection(
            &citing(&["crystalline://corp/guides/onboarding"]),
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap();
    team.calls.store(0, Ordering::SeqCst);
    (fx, team)
}

fn eng_queue() -> crystalline_service::params::ReflectParams {
    crystalline_service::params::ReflectParams {
        domains: vec!["eng".into()],
        limit: Some(100),
        ..Default::default()
    }
}

fn queue_items<'a>(queue: &'a Value, what: &str) -> Vec<&'a Value> {
    queue["queue"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["what"] == what)
        .collect()
}

/// The sources the read answers for the `Onboarding` section.
fn read_sources(read: &Value) -> Value {
    read["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["heading"] == "Onboarding")
        .unwrap()["sources"]
        .clone()
}

async fn read_overview(fx: &Fx, caller: &ReflectionCaller) -> Value {
    fx.engine
        .read_reflection("eng", "overview.md", caller)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_changed_connected_engram_gives_an_update_item() {
    let (fx, team) = cited_page().await;
    let queue = fx
        .engine
        .reflect(&eng_queue(), &ReflectionCaller::owner())
        .await
        .unwrap();
    assert!(queue_items(&queue, "source_changed").is_empty(), "{queue}");
    assert!(
        queue_items(&queue, "source_unavailable").is_empty(),
        "{queue}"
    );
    assert_eq!(team.calls(), 1, "one call for the queue");

    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    let queue = fx
        .engine
        .reflect(&eng_queue(), &ReflectionCaller::owner())
        .await
        .unwrap();
    let changed = queue_items(&queue, "source_changed");
    assert_eq!(changed.len(), 1, "{queue}");
    assert_eq!(changed[0]["sources"][0]["state"], "changed", "{queue}");
    assert_eq!(changed[0]["sources"][0]["domain"], "corp", "{queue}");
    assert_eq!(changed[0]["sources"][0]["permalink"], HELD);
    assert_eq!(
        read_sources(&read_overview(&fx, &ReflectionCaller::owner()).await)[0]["state"],
        "changed"
    );
}

#[tokio::test]
async fn a_retired_connected_engram_shows_retired() {
    let (fx, team) = cited_page().await;
    team.set(HELD, HELD_SUM, "superseded", 1_800_000_000);
    let read = read_overview(&fx, &ReflectionCaller::owner()).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["state"], "retired", "{read}");
    assert_eq!(sources[0]["status"], "superseded", "{read}");
    let queue = fx
        .engine
        .reflect(&eng_queue(), &ReflectionCaller::owner())
        .await
        .unwrap();
    assert_eq!(queue_items(&queue, "source_retired").len(), 1, "{queue}");
}

/// Final review, Important 4: while a server does not answer, a section
/// is rewritten with the connected source it already stores, which keeps
/// its stored checksum.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offline_server_lets_a_section_keep_the_connected_sources_it_stores() {
    let (fx, team) = cited_page().await;
    // Changed on the server: the stored checksum stays until it answers.
    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    team.down.store(true, Ordering::SeqCst);
    let mut rewrite = citing(&["crystalline://corp/guides/onboarding"]);
    rewrite.markdown =
        Some("# Overview\n\nFor me.\n\n## Onboarding\n\nHow I joined, offline.\n".into());
    let started = Instant::now();
    fx.engine
        .write_reflection(&rewrite, &ReflectionCaller::owner())
        .await
        .unwrap();
    assert!(started.elapsed() < DEADLINE + Duration::from_secs(1));
    let text = std::fs::read_to_string(fx.root.join("reflections/overview.md")).unwrap();
    assert!(text.contains("offline"), "{text}");
    let stored = stored_sources(&fx);
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].engram, HELD);
    assert_eq!(stored[0].checksum, HELD_SUM, "the stored checksum");
}

/// Final review, Important 4: a connected source new to the section still
/// needs its server to answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offline_server_refuses_a_connected_source_new_to_the_section() {
    let (fx, team) = cited_page().await;
    team.down.store(true, Ordering::SeqCst);
    let err = fx
        .engine
        .write_reflection(
            &citing(&[
                "crystalline://corp/guides/onboarding",
                "crystalline://corp/guides/payroll",
            ]),
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "team cannot be reached right now; the page was not written - try again"
    );
    let stored = stored_sources(&fx);
    assert_eq!(stored.len(), 1, "unchanged: {stored:?}");
}

/// [`cited_page`] with the page settled, so nothing local is due.
async fn settled_cited_page() -> (Fx, Team) {
    let (fx, team) = cited_page().await;
    fx.engine
        .write_reflection(
            &WriteReflectionParams {
                domain: "eng".into(),
                path: "overview.md".into(),
                action: Some("settle".into()),
                ..Default::default()
            },
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap();
    (fx, team)
}

/// The reflect loop's status of `eng` through the control socket, as
/// `crystalline reflect run` and `reflect status` ask it.
async fn socket_status(fx: &Fx) -> Value {
    let answer = crystalline_service::control::answer_for_test(
        fx.engine.clone(),
        &json!({ "v": 1, "cmd": "automation_status", "loop": "reflect", "domains": ["eng"] }),
    )
    .await;
    assert_eq!(answer["ok"], true, "{answer}");
    answer["data"]["domains"][0].clone()
}

/// Final review, Important 2: a scheduled run on a personal domain becomes
/// due from a change in a connected domain its pages cite, because the due
/// check of `reflect run` and `reflect status` asks the server. A check
/// that is not the machine's own run (the hooks, the JSON API) asks none.
#[tokio::test]
async fn a_scheduled_run_is_due_from_a_change_in_a_covered_connected_domain() {
    let (fx, team) = settled_cited_page().await;
    let calls = team.calls();
    let before = socket_status(&fx).await;
    assert_eq!(before["due"], false, "{before}");
    assert_eq!(team.calls(), calls + 1, "the status asked the server");

    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    let after = socket_status(&fx).await;
    assert_eq!(after["due"], true, "{after}");
    assert_eq!(after["counts"]["updates"], 1, "{after}");
    assert!(after.get("notes").is_none(), "{after}");

    // Not through the machine's own door: no server is asked.
    let calls = team.calls();
    let quiet = fx
        .engine
        .automation_status(
            crystalline_core::automation::Loop::Reflect,
            &["eng".to_string()],
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(quiet["domains"][0]["due"], false, "{quiet}");
    assert_eq!(team.calls(), calls, "no server call");
}

/// Final review, Important 2: an offline server makes nothing due and costs
/// the status no more than the deadline, with one note.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offline_server_makes_no_run_due_within_the_deadline() {
    let (fx, team) = settled_cited_page().await;
    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    team.down.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let status = socket_status(&fx).await;
    assert!(
        started.elapsed() < DEADLINE + Duration::from_secs(1),
        "waited {:?}",
        started.elapsed()
    );
    assert_eq!(status["due"], false, "{status}");
    assert_eq!(
        status["notes"],
        json!([
            "team cannot be reached right now; its sources show as unavailable until it answers."
        ]),
        "{status}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offline_server_leaves_its_sources_unavailable_with_a_note() {
    let (fx, team) = cited_page().await;
    team.down.store(true, Ordering::SeqCst);
    let note =
        "team cannot be reached right now; its sources show as unavailable until it answers.";

    let started = Instant::now();
    let read = read_overview(&fx, &ReflectionCaller::owner()).await;
    assert!(
        started.elapsed() < DEADLINE + Duration::from_secs(1),
        "waited {:?}",
        started.elapsed()
    );
    let sources = read_sources(&read);
    assert_eq!(sources.as_array().unwrap().len(), 1, "kept: {read}");
    assert_eq!(sources[0]["state"], "unavailable", "{read}");
    assert_eq!(read["notes"], json!([note]), "{read}");

    let started = Instant::now();
    let queue = fx
        .engine
        .reflect(&eng_queue(), &ReflectionCaller::owner())
        .await
        .unwrap();
    assert!(started.elapsed() < DEADLINE + Duration::from_secs(1));
    let unavailable = queue_items(&queue, "source_unavailable");
    assert_eq!(unavailable.len(), 1, "{queue}");
    assert_eq!(unavailable[0]["source_domain"], "corp", "{queue}");
    assert!(queue_items(&queue, "source_missing").is_empty(), "{queue}");
    assert_eq!(queue["notes"], json!([note]), "{queue}");
    // The page as stored still names it.
    assert_eq!(stored_sources(&fx).len(), 1);
}

/// Move the recorded reconcile time of `path` `ago` seconds into the past.
async fn backdate(fx: &Fx, path: &str, ago: i64) {
    let store = fx.engine.store();
    let store = store.lock().await;
    let id = store.domain_id("eng").await.unwrap().unwrap();
    let mut state = store
        .reflection_reconcile(id, path)
        .await
        .unwrap()
        .expect("a recorded reconcile");
    let at = crystalline_core::time::now()
        .saturating_sub(crystalline_core::time::saturating_seconds(ago));
    state.last_reconciled = at.rfc3339();
    store.set_reflection_reconcile(id, &state).await.unwrap();
}

#[tokio::test]
async fn changed_engrams_is_a_number_for_an_owner_private_page() {
    let fx = personal().await;
    let team = Team::new();
    connect_team(&fx, team.app()).await;
    let owner = ReflectionCaller::owner();
    let mut p = citing(&["crystalline://corp/guides/onboarding"]);
    p.markdown = Some(
        "---\nfreshness: 1d\n---\n# Overview\n\nFor me.\n\n## Onboarding\n\nHow I joined.\n".into(),
    );
    fx.engine.write_reflection(&p, &owner).await.unwrap();
    fx.engine
        .write_reflection(
            &WriteReflectionParams {
                domain: "eng".into(),
                action: Some("reconciled".into()),
                path: "overview.md".into(),
                outcome: Some("updated".into()),
                version: Some(String::new()),
                ..Default::default()
            },
            &owner,
        )
        .await
        .unwrap();
    backdate(&fx, "overview.md", 2 * 86_400).await;
    let stale = crystalline_service::params::ReflectParams {
        stale: Some(true),
        ..eng_queue()
    };
    let changed = |q: &Value| queue_items(q, "stale")[0]["changed_engrams"].clone();

    let before = changed(&fx.engine.reflect(&stale, &owner).await.unwrap());
    assert!(before.is_u64(), "a number, not unknown: {before}");
    // The cited engram changes on the server now.
    team.set(
        HELD,
        HELD_SUM,
        "current",
        crystalline_core::time::now().unix_seconds(),
    );
    let after = changed(&fx.engine.reflect(&stale, &owner).await.unwrap());
    assert_eq!(
        after.as_u64(),
        Some(before.as_u64().unwrap() + 1),
        "{after}"
    );
}

/// Review Focus 2: once someone else may read the domain, its pages no
/// longer reach the server: no call, and a stored connected source is too
/// wide for the page.
#[tokio::test]
async fn a_page_that_lost_owner_private_shows_source_too_wide() {
    let (fx, team) = cited_page().await;
    let auth = Arc::new(
        AuthStore::open(&fx.tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("ann", "ann", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    fx.engine
        .set_domain_access(Arc::new(DomainAccess::new(auth.clone())));
    assert!(!fx.engine.owner_private("eng").await.unwrap(), "shared now");

    let queue = fx
        .engine
        .reflect(&eng_queue(), &ReflectionCaller::owner())
        .await
        .unwrap();
    let wide = queue_items(&queue, "source_too_wide");
    assert_eq!(wide.len(), 1, "{queue}");
    assert_eq!(wide[0]["sources"][0]["permalink"], HELD, "{queue}");
    assert!(
        queue_items(&queue, "source_unavailable").is_empty(),
        "{queue}"
    );
    let _ = read_overview(&fx, &ReflectionCaller::owner()).await;
    assert_eq!(
        team.calls(),
        0,
        "no server call for a page that is not owner-private"
    );
}

/// Review Focus 3: a local domain named like the server's domain never
/// stands in for it, and a mount renamed here still finds the source.
#[tokio::test]
async fn a_local_domain_of_the_same_name_does_not_capture_a_connected_source() {
    let fx = fixture_with(
        &[("MANIFEST.md", &crate::fixture::manifest("reflection: on\n"))],
        |cfg, base| {
            cfg.remote = Some(crystalline_core::config::RemoteConfig {
                deadline_ms: Some(DEADLINE.as_millis() as u64),
            });
            let root = base.join(REMOTE);
            std::fs::create_dir_all(root.join("guides")).unwrap();
            std::fs::write(
                root.join("MANIFEST.md"),
                crystalline_core::manifest_template(REMOTE, "2026-01-01"),
            )
            .unwrap();
            std::fs::write(
                root.join("guides/onboarding.md"),
                crate::fixture::engram("Local", "guides/onboarding", "- [fact] local"),
            )
            .unwrap();
            cfg.domains.insert(
                REMOTE.to_string(),
                crystalline_core::config::DomainEntry::file(root),
            );
        },
    )
    .await;
    let team = Team::new();
    let url = serve(team.app()).await;
    connect_team_at(&fx, &url);
    let owner = ReflectionCaller::owner();
    fx.engine
        .write_reflection(&citing(&["crystalline://corp/guides/onboarding"]), &owner)
        .await
        .unwrap();
    assert_eq!(stored_sources(&fx)[0].checksum, HELD_SUM);

    let read = read_overview(&fx, &owner).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["domain"], "corp", "{read}");
    assert_eq!(
        sources[0]["state"], "current",
        "the server's, not the local: {read}"
    );
    // The local domain's engram changes: the connected source does not.
    std::fs::write(
        fx.tmp.path().join(REMOTE).join("guides/onboarding.md"),
        crate::fixture::engram("Local", "guides/onboarding", "- [fact] local, changed"),
    )
    .unwrap();
    fx.engine.sync(None).await.unwrap();
    let queue = fx.engine.reflect(&eng_queue(), &owner).await.unwrap();
    assert!(queue_items(&queue, "source_changed").is_empty(), "{queue}");
    assert!(queue_items(&queue, "source_too_wide").is_empty(), "{queue}");

    // The mount is renamed here: the source follows it.
    fx.engine
        .sources()
        .unwrap()
        .rename_local("corp", "work")
        .unwrap();
    let read = read_overview(&fx, &owner).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["domain"], "work", "{read}");
    assert_eq!(sources[0]["state"], "current", "{read}");
    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    let read = read_overview(&fx, &owner).await;
    assert_eq!(read_sources(&read)[0]["state"], "changed", "{read}");
}

#[tokio::test]
async fn read_reflection_gives_a_connected_source_its_server_link() {
    let (fx, team) = cited_page().await;
    let read = read_overview(&fx, &ReflectionCaller::owner()).await;
    let sources = read_sources(&read);
    assert_eq!(
        sources[0]["web_url"], "https://team.example/d/handbook/e/guides/onboarding",
        "{read}"
    );
    assert_eq!(sources[0]["state"], "current", "{read}");
    assert_eq!(sources[0]["title"], "Onboarding", "{read}");
    assert!(read.get("notes").is_none(), "{read}");
    assert_eq!(team.calls(), 1, "one call for the read");
}

/// Final review, Minor 4: a connected source's link encodes its permalink
/// (and its domain), as the sidebar link does.
#[tokio::test]
async fn a_connected_source_link_encodes_the_permalink() {
    let fx = personal().await;
    let team = Team::new();
    team.set("guides/über", HELD_SUM, "current", 1_700_000_000);
    connect_team(&fx, team.app()).await;
    fx.engine
        .write_reflection(
            &citing(&["crystalline://corp/guides/über"]),
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap();
    let read = read_overview(&fx, &ReflectionCaller::owner()).await;
    assert_eq!(
        read_sources(&read)[0]["web_url"],
        "https://team.example/d/handbook/e/guides/%C3%BCber",
        "{read}"
    );
}

/// Review Focus 5, the engine half: an account that is no instance admin
/// never sees a connected source, and its read asks no server.
#[tokio::test]
async fn a_non_admin_reader_does_not_see_connected_sources() {
    let (fx, team) = cited_page().await;
    let auth = Arc::new(
        AuthStore::open(&fx.tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("ann", "ann", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    fx.engine
        .set_domain_access(Arc::new(DomainAccess::new(auth.clone())));
    let ann = ReflectionCaller::person(user("ann", false), "ann");
    let read = read_overview(&fx, &ann).await;
    assert_eq!(read_sources(&read), json!([]), "{read}");
    let section = read["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["heading"] == "Onboarding")
        .unwrap();
    assert_eq!(section["hidden_sources"], 1, "{read}");
    let markdown = read["markdown"].as_str().unwrap();
    assert!(!markdown.contains(REMOTE), "{markdown}");
    assert!(!markdown.contains(HELD), "{markdown}");
    let queue = fx.engine.reflect(&eng_queue(), &ann).await.unwrap();
    assert!(!queue.to_string().contains(HELD), "{queue}");
    assert_eq!(team.calls(), 0);
}

/// Ruling 1: an instance admin over MCP on HTTP is no machine owner: the
/// page shows no connected source and the server is never asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_over_http_mcp_sees_no_connected_sources_and_causes_no_server_call() {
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
    let team = Team::new();
    connect_team(&fx, team.app()).await;
    let admin = user("boss", true);
    fx.engine
        .write_reflection(
            &citing(&["crystalline://corp/guides/onboarding"]),
            &ReflectionCaller::person(admin.clone(), "boss"),
        )
        .await
        .unwrap();
    team.calls.store(0, Ordering::SeqCst);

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
    let session = McpTestSession::open(&addr, Some(&token)).await;
    let read = rpc_message(
        &session
            .call_tool(
                "read_reflection",
                json!({ "domain": "eng", "path": "overview.md" }),
            )
            .await,
    );
    let text = read.to_string();
    assert!(read.get("error").is_none(), "{read}");
    assert!(!text.contains(HELD), "no connected source: {read}");
    let queue = rpc_message(
        &session
            .call_tool("reflect", json!({ "domains": ["eng"] }))
            .await,
    );
    assert!(queue.get("error").is_none(), "{queue}");
    let text = queue.to_string();
    assert!(!text.contains(HELD), "{queue}");
    assert!(
        !text.contains("source_changed"),
        "no hidden change either: {queue}"
    );
    assert!(!text.contains("source_unavailable"), "{queue}");
    assert_eq!(team.calls(), 0, "no server call");
}

/// Ruling 2: the daemon's count tick (what the hooks and the session start
/// read) never asks a server, and a connected source it cannot check is
/// no open item.
#[tokio::test]
async fn a_hook_path_count_makes_no_server_call() {
    let (fx, team) = cited_page().await;
    let before = fx.engine.record_reflect_counts().await.unwrap();
    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    let counts = fx.engine.record_reflect_counts().await.unwrap();
    assert_eq!(team.calls(), 0, "no server call from the count tick");
    assert_eq!(counts, before, "the connected source is no open item");
    let nudge = fx
        .engine
        .reflect_open_counts(&["eng".to_string()], &ReflectionCaller::owner())
        .await
        .unwrap();
    assert_eq!(
        nudge
            .into_iter()
            .collect::<BTreeMap<_, _>>()
            .get("eng")
            .copied(),
        before.get("eng").map(|n| *n as usize)
    );
    assert_eq!(team.calls(), 0);
    // Asked, the same source is an item.
    let queue = fx
        .engine
        .reflect(&eng_queue(), &ReflectionCaller::owner())
        .await
        .unwrap();
    assert_eq!(queue_items(&queue, "source_changed").len(), 1, "{queue}");
}

/// Ruling 5 and 6: a server disconnected here leaves its stored sources
/// unavailable under "<remote> on <server>", asks nothing, and a new write
/// naming its old mount gets the refusal an unknown domain gets, byte for
/// byte.
#[tokio::test]
async fn a_disconnected_server_leaves_its_sources_unavailable_and_unknown() {
    let fx = personal().await;
    let owner = ReflectionCaller::owner();
    let mut other = citing(&["crystalline://corp/guides/onboarding"]);
    other.path = "other.md".into();
    let before = fx
        .engine
        .write_reflection(&other, &owner)
        .await
        .unwrap_err()
        .to_string();
    let team = Team::new();
    connect_team(&fx, team.app()).await;
    fx.engine
        .write_reflection(&citing(&["crystalline://corp/guides/onboarding"]), &owner)
        .await
        .unwrap();
    let key = fx.engine.sources().unwrap().records()[0].key();
    crystalline_remote::update_sources(&fx.tmp.path().join("remote"), |file| {
        file.remove("team");
        Ok(())
    })
    .unwrap();
    fx.engine.sources().unwrap().reload();
    team.calls.store(0, Ordering::SeqCst);

    let read = read_overview(&fx, &owner).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["state"], "unavailable", "{read}");
    assert_eq!(sources[0]["domain"], format!("{REMOTE} on {key}"), "{read}");
    let queue = fx.engine.reflect(&eng_queue(), &owner).await.unwrap();
    assert_eq!(
        queue_items(&queue, "source_unavailable").len(),
        1,
        "{queue}"
    );
    assert!(queue_items(&queue, "source_too_wide").is_empty(), "{queue}");
    let after = fx
        .engine
        .write_reflection(&other, &owner)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(after, before, "the unknown-domain refusal, byte for byte");
    assert_eq!(team.calls(), 0);
}

/// A take-in of a section whose connected engram changed records the
/// server's checksum now, so the item goes.
#[tokio::test]
async fn taking_in_a_changed_connected_source_records_its_new_checksum() {
    let (fx, team) = cited_page().await;
    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    let owner = ReflectionCaller::owner();
    fx.engine
        .settle_reflection("eng", "overview.md", &[], "taken_in", &owner)
        .await
        .unwrap();
    assert_eq!(stored_sources(&fx)[0].checksum, "7a7a7a");
    let queue = fx.engine.reflect(&eng_queue(), &owner).await.unwrap();
    assert!(queue_items(&queue, "source_changed").is_empty(), "{queue}");
}

// ---------------------------------------------------------------------------
// `## Covers`: the folders of other domains an owner-private Reflection
// reflects, as unreflected items.
// ---------------------------------------------------------------------------

/// The note a queue carries while `team` cannot be reached (Task 6's).
const TEAM_UNREACHABLE: &str =
    "team cannot be reached right now; its sources show as unavailable until it answers.";

/// Write `eng`'s PACT.md with `covers` as its `## Covers` bullets; the receipt.
async fn write_covers(fx: &Fx, covers: &[&str], caller: &ReflectionCaller) -> Value {
    let bullets: String = covers.iter().map(|c| format!("- {c}\n")).collect();
    fx.engine
        .write_reflection(
            &WriteReflectionParams {
                domain: "eng".into(),
                path: "PACT.md".into(),
                markdown: Some(format!(
                    "# Pact\n\n## Audience\n\n- me\n\n## Covers\n\n{bullets}"
                )),
                ..Default::default()
            },
            caller,
        )
        .await
        .unwrap()
}

/// The `unreflected` items of the queue whose folder starts with `prefix`.
fn covered<'a>(queue: &'a Value, prefix: &str) -> Vec<&'a Value> {
    queue_items(queue, "unreflected")
        .into_iter()
        .filter(|i| i["folder"].as_str().unwrap_or_default().starts_with(prefix))
        .collect()
}

/// The one `unreflected` item of `folder`.
fn folder_item<'a>(queue: &'a Value, folder: &str) -> &'a Value {
    let found: Vec<&Value> = queue_items(queue, "unreflected")
        .into_iter()
        .filter(|i| i["folder"] == folder)
        .collect();
    assert_eq!(found.len(), 1, "one item for {folder}: {queue}");
    found[0]
}

/// `team` holding [`HELD`] and `guides/payroll` under `guides/`, and
/// `policies/leave` under `policies/`; connected to `personal()`.
async fn covered_team() -> (Fx, Team) {
    let fx = personal().await;
    let team = Team::new();
    team.set("guides/payroll", "9b9b9b", "current", 1_700_000_100);
    team.set("policies/leave", "3c3c3c", "current", 1_700_000_200);
    connect_team(&fx, team.app()).await;
    (fx, team)
}

fn dismissing(folder: &str, version: &str) -> WriteReflectionParams {
    WriteReflectionParams {
        domain: "eng".into(),
        action: Some("dismiss".into()),
        folder: Some(folder.into()),
        version: Some(version.into()),
        ..Default::default()
    }
}

async fn owner_queue(fx: &Fx) -> Value {
    fx.engine
        .reflect(&eng_queue(), &ReflectionCaller::owner())
        .await
        .unwrap()
}

#[tokio::test]
async fn covers_adds_unreflected_items_from_a_connected_folder() {
    let (fx, team) = covered_team().await;
    let owner = ReflectionCaller::owner();
    let receipt = write_covers(&fx, &["corp/guides/**"], &owner).await;
    assert!(receipt.get("covers_findings").is_none(), "{receipt}");
    team.calls.store(0, Ordering::SeqCst);

    let queue = owner_queue(&fx).await;
    let item = folder_item(&queue, "corp/guides");
    assert_eq!(item["count"], 2, "{queue}");
    assert_eq!(
        item["engrams"],
        json!(["corp/guides/onboarding", "corp/guides/payroll"]),
        "{queue}"
    );
    assert!(item["version"].as_str().is_some_and(|v| !v.is_empty()));
    assert_eq!(item["domain"], "eng");
    // The glob names guides alone: policies are not this page's business.
    assert_eq!(covered(&queue, "corp/").len(), 1, "{queue}");
    assert!(
        queue.get("notes").is_none_or(|n| n == &json!([])),
        "{queue}"
    );
    assert_eq!(team.calls(), 1, "one call for the queue");
}

/// `notes` beside `eng`: a local domain with `ideas/a`, `ideas/b` and
/// `misc/c`; `personal()` otherwise.
async fn personal_with_notes() -> Fx {
    fixture_with(
        &[("MANIFEST.md", &crate::fixture::manifest("reflection: on\n"))],
        |cfg, base| {
            cfg.remote = Some(crystalline_core::config::RemoteConfig {
                deadline_ms: Some(DEADLINE.as_millis() as u64),
            });
            let root = base.join("notes");
            std::fs::create_dir_all(root.join("ideas")).unwrap();
            std::fs::create_dir_all(root.join("misc")).unwrap();
            std::fs::write(
                root.join("MANIFEST.md"),
                crystalline_core::manifest_template("notes", "2026-01-01"),
            )
            .unwrap();
            for permalink in ["ideas/a", "ideas/b", "misc/c"] {
                std::fs::write(
                    root.join(format!("{permalink}.md")),
                    crate::fixture::engram(permalink, permalink, "- [fact] noted"),
                )
                .unwrap();
            }
            cfg.domains.insert(
                "notes".to_string(),
                crystalline_core::config::DomainEntry::file(root),
            );
        },
    )
    .await
}

#[tokio::test]
async fn covers_adds_unreflected_items_from_another_local_domain() {
    let fx = personal_with_notes().await;
    let owner = ReflectionCaller::owner();
    write_covers(&fx, &["notes/ideas/**"], &owner).await;
    // A page that cites `notes/ideas/b` reflects it.
    fx.engine
        .write_reflection(&citing(&["crystalline://notes/ideas/b"]), &owner)
        .await
        .unwrap();
    let queue = owner_queue(&fx).await;
    let item = folder_item(&queue, "notes/ideas");
    assert_eq!(item["count"], 1, "{queue}");
    assert_eq!(item["engrams"], json!(["notes/ideas/a"]), "{queue}");
    assert_eq!(
        covered(&queue, "notes/").len(),
        1,
        "misc is not covered: {queue}"
    );
}

#[tokio::test]
async fn a_cited_connected_engram_is_not_unreflected() {
    let (fx, team) = cited_page().await;
    team.set("guides/payroll", "9b9b9b", "current", 1_700_000_100);
    write_covers(&fx, &["corp/guides/**"], &ReflectionCaller::owner()).await;
    team.calls.store(0, Ordering::SeqCst);

    let queue = owner_queue(&fx).await;
    let item = folder_item(&queue, "corp/guides");
    assert_eq!(item["count"], 1, "{queue}");
    assert_eq!(item["engrams"], json!(["corp/guides/payroll"]), "{queue}");
    assert_eq!(team.calls(), 1, "cited and covered in one call");
}

#[tokio::test]
async fn dismissing_a_connected_folder_holds_until_its_engrams_change() {
    let (fx, team) = covered_team().await;
    let owner = ReflectionCaller::owner();
    write_covers(&fx, &["corp/guides/**"], &owner).await;
    let queue = owner_queue(&fx).await;
    let version = folder_item(&queue, "corp/guides")["version"]
        .as_str()
        .unwrap()
        .to_string();
    let receipt = fx
        .engine
        .write_reflection(&dismissing("corp/guides", &version), &owner)
        .await
        .unwrap();
    assert_eq!(receipt["dismissed"], true, "{receipt}");
    let queue = owner_queue(&fx).await;
    assert!(covered(&queue, "corp/").is_empty(), "{queue}");

    // An edit of an engram there does not bring it back.
    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    assert!(covered(&owner_queue(&fx).await, "corp/").is_empty());

    // A new engram in the folder does.
    team.set("guides/benefits", "4d4d4d", "current", 1_800_000_000);
    let queue = owner_queue(&fx).await;
    let item = folder_item(&queue, "corp/guides");
    assert_eq!(item["count"], 3, "{queue}");
    assert_ne!(item["version"], json!(version), "{queue}");
}

#[tokio::test]
async fn covers_on_a_shared_domain_gives_a_finding_and_no_items() {
    let fx = personal_with_notes().await;
    let team = Team::new();
    connect_team(&fx, team.app()).await;
    let auth = Arc::new(
        AuthStore::open(&fx.tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("ann", "ann", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    fx.engine
        .set_domain_access(Arc::new(DomainAccess::new(auth.clone())));
    assert!(!fx.engine.owner_private("eng").await.unwrap(), "shared");
    let owner = ReflectionCaller::owner();

    let receipt = write_covers(&fx, &["corp/guides/**", "notes/ideas/**"], &owner).await;
    assert_eq!(
        receipt["covers_findings"],
        json!([{
            "bullet": "## Covers",
            "reason": format!(
                "{}: this instance has accounts, and 'eng' is shared with all of them; once it is private, the other accounts lose the domain and the instance admins keep it. Make it private with: crystalline domain visibility eng private --owner <account>",
                crystalline_core::reflection::COVERS_NOT_PERSONAL
            ),
        }]),
        "{receipt}"
    );
    assert_eq!(
        crystalline_core::reflection::COVERS_NOT_PERSONAL,
        "read only on a domain only you read"
    );
    team.calls.store(0, Ordering::SeqCst);
    let queue = owner_queue(&fx).await;
    assert!(covered(&queue, "corp/").is_empty(), "{queue}");
    assert!(covered(&queue, "notes/").is_empty(), "{queue}");
    assert_eq!(team.calls(), 0, "no server call");
}

/// [`covered_team`] whose connections keep their down window for
/// `window` alone, so a server back up is asked again soon.
async fn covered_team_with_window(window: Duration) -> (Fx, Team) {
    let fx = personal().await;
    let team = Team::new();
    team.set("guides/payroll", "9b9b9b", "current", 1_700_000_100);
    team.set("policies/leave", "3c3c3c", "current", 1_700_000_200);
    let url = serve(team.app()).await;
    register_team(&fx, &url);
    fx.engine.set_sources(Arc::new(
        SourceSet::load(
            fx.tmp.path().join("remote"),
            fx.engine.local_domains(),
            |_| None,
        )
        .with_health(crystalline_remote::Health::new(window)),
    ));
    (fx, team)
}

/// The dismissals the index holds for `eng`: folder and version.
async fn held_dismissals(fx: &Fx) -> Vec<(String, String)> {
    let store = fx.engine.store();
    let store = store.lock().await;
    let id = store.domain_id("eng").await.unwrap().unwrap();
    store
        .reflection_dismissals(id)
        .await
        .unwrap()
        .into_iter()
        .map(|d| (d.folder, d.version))
        .collect()
}

/// Ruling 4: an offline server changes nothing of its folders: no item,
/// no version, the dismissal kept, and one note; back online, all is as
/// it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn covers_of_an_offline_server_change_no_item_and_keep_the_dismissal() {
    let window = Duration::from_millis(200);
    let (fx, team) = covered_team_with_window(window).await;
    let owner = ReflectionCaller::owner();
    write_covers(&fx, &["corp/**"], &owner).await;
    let queue = owner_queue(&fx).await;
    let guides = folder_item(&queue, "corp/guides")["version"].clone();
    let policies = folder_item(&queue, "corp/policies")["version"].clone();
    fx.engine
        .write_reflection(&dismissing("corp/guides", guides.as_str().unwrap()), &owner)
        .await
        .unwrap();

    team.down.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let queue = owner_queue(&fx).await;
    assert!(
        started.elapsed() < DEADLINE + Duration::from_secs(1),
        "waited {:?}",
        started.elapsed()
    );
    assert!(covered(&queue, "corp/").is_empty(), "{queue}");
    assert_eq!(queue["notes"], json!([TEAM_UNREACHABLE]), "{queue}");

    let kept = vec![(
        "corp/guides".to_string(),
        guides.as_str().unwrap().to_string(),
    )];
    assert_eq!(held_dismissals(&fx).await, kept);

    // Back up, once the short down window has passed: as it was.
    team.down.store(false, Ordering::SeqCst);
    tokio::time::sleep(window).await;
    let queue = owner_queue(&fx).await;
    assert_eq!(
        covered(&queue, "corp/").len(),
        1,
        "guides still dismissed: {queue}"
    );
    assert_eq!(folder_item(&queue, "corp/policies")["version"], policies);
    assert_eq!(held_dismissals(&fx).await, kept);
}

/// Ruling 4: a cut answer may lack engrams of a folder, so its folders
/// change nothing, and the queue says so once per glob.
#[tokio::test]
async fn covers_of_a_cut_answer_change_no_item_and_say_so() {
    let (fx, team) = covered_team().await;
    write_covers(&fx, &["corp/guides/**"], &ReflectionCaller::owner()).await;
    team.cut.store(true, Ordering::SeqCst);
    let queue = owner_queue(&fx).await;
    assert!(covered(&queue, "corp/").is_empty(), "{queue}");
    assert_eq!(
        queue["notes"],
        json!([
            "corp/guides/** has more engrams than one answer holds; its unreflected items are not complete. Name a narrower folder in ## Covers."
        ]),
        "no cited-engram note when nothing is cited: {queue}"
    );
}

/// Ruling 5: a Covers line naming a mount whose server was disconnected
/// asks nothing and says the name is not connected.
#[tokio::test]
async fn covers_naming_a_disconnected_server_say_it_is_not_connected() {
    let (fx, team) = covered_team().await;
    write_covers(&fx, &["corp/guides/**"], &ReflectionCaller::owner()).await;
    crystalline_remote::update_sources(&fx.tmp.path().join("remote"), |file| {
        file.remove("team");
        Ok(())
    })
    .unwrap();
    fx.engine.sources().unwrap().reload();
    team.calls.store(0, Ordering::SeqCst);
    let queue = owner_queue(&fx).await;
    assert!(covered(&queue, "corp/").is_empty(), "{queue}");
    assert_eq!(queue["notes"], json!(["corp is not connected"]), "{queue}");
    assert_eq!(team.calls(), 0);
}

/// Ruling 2: the hook counts never ask a server for a covered folder; the
/// local Covers still count.
#[tokio::test]
async fn covers_in_a_hook_path_count_make_no_server_call() {
    let fx = personal_with_notes().await;
    let team = Team::new();
    connect_team(&fx, team.app()).await;
    let owner = ReflectionCaller::owner();
    // The pact names the connected folder alone first, then the local one
    // too (its own change is one item either way).
    write_covers(&fx, &["corp/guides/**"], &owner).await;
    let before = fx.engine.record_reflect_counts().await.unwrap();
    write_covers(&fx, &["corp/guides/**", "notes/ideas/**"], &owner).await;
    team.calls.store(0, Ordering::SeqCst);
    let counts = fx.engine.record_reflect_counts().await.unwrap();
    let nudge = fx
        .engine
        .reflect_open_counts(&["eng".to_string()], &owner)
        .await
        .unwrap();
    assert_eq!(team.calls(), 0, "no server call from the counts");
    assert_eq!(
        counts.get("eng").copied().unwrap_or(0),
        before.get("eng").copied().unwrap_or(0) + 1,
        "the local folder counts, the connected one does not"
    );
    assert_eq!(
        nudge
            .into_iter()
            .collect::<BTreeMap<_, _>>()
            .get("eng")
            .copied(),
        counts.get("eng").map(|n| *n as usize)
    );
    // Asked, both are items.
    let queue = owner_queue(&fx).await;
    folder_item(&queue, "corp/guides");
    folder_item(&queue, "notes/ideas");
}

/// Ruling 3: a covered local domain the caller may not read gives no item
/// and is named nowhere in the answer.
#[tokio::test]
async fn covers_of_a_domain_the_caller_may_not_read_give_nothing() {
    let fx = personal_with_notes().await;
    let owner = ReflectionCaller::owner();
    write_covers(&fx, &["notes/ideas/**"], &owner).await;
    folder_item(&owner_queue(&fx).await, "notes/ideas");
    let limit = Limit {
        hidden: ["notes".to_string()].into_iter().collect(),
        ..Default::default()
    };
    let queue = within(Some(limit), fx.engine.reflect(&eng_queue(), &owner))
        .await
        .unwrap();
    assert!(covered(&queue, "notes/").is_empty(), "{queue}");
    // The pact's own text names it (the pact_changed diff); nothing else does.
    assert!(queue_items(&queue, "unreflected").is_empty(), "{queue}");
    assert!(
        queue.get("notes").is_none_or(|n| n == &json!([])),
        "{queue}"
    );
    assert!(!queue.to_string().contains("is not connected"), "{queue}");
}

/// Ruling 6 (plan correction 7): an instance admin over MCP on HTTP gets
/// no connected Covers item and causes no server call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn covers_over_http_mcp_give_an_admin_no_connected_items() {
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
    let team = Team::new();
    connect_team(&fx, team.app()).await;
    let admin = user("boss", true);
    write_covers(
        &fx,
        &["corp/guides/**"],
        &ReflectionCaller::person(admin.clone(), "boss"),
    )
    .await;
    team.calls.store(0, Ordering::SeqCst);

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
    let session = McpTestSession::open(&addr, Some(&token)).await;
    let queue = rpc_message(
        &session
            .call_tool("reflect", json!({ "domains": ["eng"] }))
            .await,
    );
    assert!(queue.get("error").is_none(), "{queue}");
    let text = queue.to_string();
    // The one item is the pact's own change (its diff names the line).
    assert!(text.contains("total: 1"), "{queue}");
    assert!(text.contains("pact_changed"), "{queue}");
    assert!(!text.contains("is not connected"), "{queue}");
    assert_eq!(team.calls(), 0, "no server call");
    // The same admin through a door that reaches the servers sees it.
    let queue = fx
        .engine
        .reflect(&eng_queue(), &ReflectionCaller::person(admin, "boss"))
        .await
        .unwrap();
    folder_item(&queue, "corp/guides");
}

/// Fix round 1: a dismiss of a connected folder whose server is down says
/// so, within the deadline, and dismisses nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dismissing_a_covers_folder_of_an_offline_server_says_why_and_dismisses_nothing() {
    let (fx, team) = covered_team().await;
    let owner = ReflectionCaller::owner();
    write_covers(&fx, &["corp/guides/**"], &owner).await;
    let version = folder_item(&owner_queue(&fx).await, "corp/guides")["version"]
        .as_str()
        .unwrap()
        .to_string();
    team.down.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let err = fx
        .engine
        .write_reflection(&dismissing("corp/guides", &version), &owner)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        started.elapsed() < DEADLINE + Duration::from_secs(1),
        "waited {:?}",
        started.elapsed()
    );
    assert_eq!(
        err,
        "team cannot be reached right now; nothing is dismissed"
    );
    assert!(held_dismissals(&fx).await.is_empty());
}

/// Fix round 1: a dismiss of a connected folder whose answer was cut says
/// so and dismisses nothing.
#[tokio::test]
async fn dismissing_a_covers_folder_of_a_cut_answer_says_why_and_dismisses_nothing() {
    let (fx, team) = covered_team().await;
    let owner = ReflectionCaller::owner();
    write_covers(&fx, &["corp/guides/**"], &owner).await;
    let version = folder_item(&owner_queue(&fx).await, "corp/guides")["version"]
        .as_str()
        .unwrap()
        .to_string();
    team.cut.store(true, Ordering::SeqCst);
    let err = fx
        .engine
        .write_reflection(&dismissing("corp/guides", &version), &owner)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "corp/guides has more engrams than one answer holds; nothing is dismissed"
    );
    assert!(held_dismissals(&fx).await.is_empty());
}

// ---------------------------------------------------------------------------
// Task 8: a run on owner-private domains reads the connected domains its
// pages cite or its pact covers, and nothing else.
// ---------------------------------------------------------------------------

/// The server's name of the second mounted domain, mounted as `corp2`.
const OTHER: &str = "other";

/// `personal()` with `team` connected mounting [`REMOTE`] as `corp` and
/// [`OTHER`] as `corp2`, and `overview.md` written by the owner citing
/// [`HELD`] on both; the call log starts empty.
async fn cited_on_two_mounts() -> (Fx, Team) {
    let fx = personal().await;
    let team = Team::new();
    let url = serve(team.app()).await;
    register_team_mounting(&fx, &url, &[(REMOTE, "corp"), (OTHER, "corp2")]);
    mount(&fx);
    let mut page = citing(&["crystalline://corp/guides/onboarding"]);
    page.markdown = Some(
        "# Overview\n\nFor me.\n\n## Onboarding\n\nHow I joined.\n\n## Elsewhere\n\nThe other side.\n"
            .into(),
    );
    page.sources.insert(
        "Elsewhere".to_string(),
        vec!["crystalline://corp2/guides/onboarding".to_string()],
    );
    fx.engine
        .write_reflection(&page, &ReflectionCaller::owner())
        .await
        .unwrap();
    team.asked.lock().unwrap().clear();
    (fx, team)
}

/// A run on `eng` whose limit admits `admitted` alone.
fn run_admitting(admitted: &[&str]) -> Limit {
    Limit {
        hidden: Default::default(),
        writes: Some(vec!["eng".to_string()]),
        unattended: true,
        mounts: Some(admitted.iter().map(|m| m.to_string()).collect()),
    }
}

/// Ruling 7: what a run may reach is worked out per limit from the pages
/// and the pact as they stand, through the mount table as it stands: a
/// mount that is not connected any more is simply not admitted.
#[tokio::test]
async fn a_run_admits_the_mounted_domains_its_pages_cite_and_its_pact_covers() {
    let (fx, _team) = cited_on_two_mounts().await;
    let leases = [(
        crystalline_core::automation::Loop::Reflect,
        "eng".to_string(),
    )];
    let limit = fx
        .engine
        .read_limit_from_leases(Some(&leases), true, Some("eng"), None)
        .await
        .unwrap();
    let mut admitted: Vec<String> = limit.mounts.unwrap().into_iter().collect();
    admitted.sort();
    assert_eq!(admitted, vec!["corp", "corp2"]);

    // corp2 no longer connected: not admitted, nothing else changes.
    let url = fx.engine.sources().unwrap().records()[0].url.clone();
    register_team_mounting(&fx, &url, &[(REMOTE, "corp")]);
    fx.engine.sources().unwrap().reload();
    let limit = fx
        .engine
        .read_limit_from_leases(Some(&leases), true, Some("eng"), None)
        .await
        .unwrap();
    assert_eq!(
        limit.mounts.unwrap().into_iter().collect::<Vec<_>>(),
        vec!["corp".to_string()]
    );

    // A run that may also write elsewhere reaches no connected domain.
    let wide = fx
        .engine
        .read_limit_from_leases(Some(&[]), true, None, None)
        .await
        .unwrap();
    assert_eq!(wide.mounts, None, "a run with no lease writes anywhere");
}

/// Ruling 3: a run's queue asks only the admitted mounted domain, with the
/// run's limit, and does not see the other one at all: no call, no item,
/// no note that it is unavailable.
#[tokio::test]
async fn a_runs_queue_asks_only_the_admitted_mount_and_hides_the_other() {
    let (fx, team) = cited_on_two_mounts().await;
    let queue = within(
        Some(run_admitting(&["corp"])),
        fx.engine.reflect(&eng_queue(), &ReflectionCaller::owner()),
    )
    .await
    .unwrap();
    let asked = team.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].0, REMOTE, "only corp's server name: {asked:?}");
    assert_eq!(
        asked[0].1,
        Some(json!({ "v": 1, "domains": [REMOTE] })),
        "the run's limit goes with the call"
    );
    let text = queue.to_string();
    assert!(!text.contains("corp2"), "{queue}");
    assert!(
        queue_items(&queue, "source_unavailable").is_empty(),
        "{queue}"
    );
    assert!(
        queue["notes"].as_array().is_none_or(Vec::is_empty),
        "{queue}"
    );

    let read = within(
        Some(run_admitting(&["corp"])),
        fx.engine
            .read_reflection("eng", "overview.md", &ReflectionCaller::owner()),
    )
    .await
    .unwrap();
    assert!(!read.to_string().contains("corp2"), "{read}");
    assert_eq!(read_sources(&read)[0]["domain"], "corp", "{read}");
}

/// A server that does not confirm it applied the run's limit (one older
/// than 0.39.0) is not trusted with it: its domain's sources stay
/// unavailable, with the sentence that says why.
#[tokio::test]
async fn a_runs_queue_does_not_take_an_answer_without_the_limit_applied() {
    let fx = personal().await;
    let calls = Arc::new(AtomicUsize::new(0));
    connect_team(&fx, facts_app(calls.clone(), false)).await;
    fx.engine
        .write_reflection(
            &citing(&["crystalline://corp/guides/onboarding"]),
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap();
    let queue = within(
        Some(run_admitting(&["corp"])),
        fx.engine.reflect(&eng_queue(), &ReflectionCaller::owner()),
    )
    .await
    .unwrap();
    assert_eq!(
        queue["notes"],
        json!([
            "'corp' comes from team, which runs an older Crystalline; this run may not reach it until it runs 0.39.0"
        ]),
        "{queue}"
    );
    assert_eq!(
        queue_items(&queue, "source_unavailable").len(),
        1,
        "{queue}"
    );
}

// ---------------------------------------------------------------------------
// Sources written while their domain was a local one, before a connected
// server served it, and why a source reads unavailable.
// ---------------------------------------------------------------------------

/// Rewrite the stored sources of `overview.md` the way a page written while
/// `domain` was a local domain stores them: `domain` set, no `server`, the
/// checksum kept. The page is indexed again.
async fn store_as_local(fx: &Fx, domain: &str) {
    let path = fx.root.join("reflections/overview.md");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut prov = crystalline_core::reflection::read_provenance(&text);
    for record in prov.sections.values_mut() {
        for src in &mut record.sources {
            src.server = None;
            src.domain = Some(domain.to_string());
        }
    }
    let text = crystalline_core::reflection::write_provenance(&text, &prov).unwrap();
    std::fs::write(&path, text).unwrap();
    fx.engine.sync(None).await.unwrap();
}

/// [`cited_page`] with its source stored as `domain: corp` and no server,
/// as a page written while `corp` was a local domain; `corp` is now the
/// mount of [`REMOTE`] on `team`. The call count starts at zero.
async fn page_from_before_the_mount() -> (Fx, Team) {
    let (fx, team) = cited_page().await;
    store_as_local(&fx, "corp").await;
    let stored = stored_sources(&fx);
    assert_eq!(stored[0].server, None);
    assert_eq!(stored[0].domain.as_deref(), Some("corp"));
    team.calls.store(0, Ordering::SeqCst);
    (fx, team)
}

/// The owner over a door that does not reach connected servers, as MCP
/// over HTTP is.
fn owner_over_http() -> ReflectionCaller {
    ReflectionCaller {
        reaches_mounts: false,
        ..ReflectionCaller::owner()
    }
}

#[tokio::test]
async fn a_source_written_while_its_domain_was_local_is_checked_through_the_mount() {
    let (fx, team) = page_from_before_the_mount().await;
    let owner = ReflectionCaller::owner();
    let read = read_overview(&fx, &owner).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["state"], "current", "{read}");
    assert_eq!(sources[0]["title"], "Onboarding", "{read}");
    assert_eq!(sources[0]["domain"], "corp", "{read}");
    assert!(sources[0].get("reason").is_none(), "{read}");
    assert!(team.calls() >= 1, "asked of its server");
    let queue = fx.engine.reflect(&eng_queue(), &owner).await.unwrap();
    assert!(
        queue_items(&queue, "source_unavailable").is_empty(),
        "{queue}"
    );
    assert!(queue_items(&queue, "source_changed").is_empty(), "{queue}");
    // A read does not rewrite the stored record.
    assert_eq!(stored_sources(&fx)[0].server, None);
}

#[tokio::test]
async fn a_changed_engram_behind_such_a_source_gives_an_update_item() {
    let (fx, team) = page_from_before_the_mount().await;
    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    let queue = fx
        .engine
        .reflect(&eng_queue(), &ReflectionCaller::owner())
        .await
        .unwrap();
    let changed = queue_items(&queue, "source_changed");
    assert_eq!(changed.len(), 1, "{queue}");
    assert_eq!(changed[0]["sources"][0]["state"], "changed", "{queue}");
    assert_eq!(changed[0]["sources"][0]["domain"], "corp", "{queue}");
    assert!(
        queue_items(&queue, "source_unavailable").is_empty(),
        "{queue}"
    );
}

#[tokio::test]
async fn settling_the_section_stores_the_connected_form() {
    let (fx, _team) = page_from_before_the_mount().await;
    let key = fx.engine.sources().unwrap().records()[0].key();
    fx.engine
        .settle_reflection(
            "eng",
            "overview.md",
            &[],
            "kept",
            &ReflectionCaller::owner(),
        )
        .await
        .unwrap();
    let stored = stored_sources(&fx);
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].server.as_deref(), Some(key.as_str()));
    assert_eq!(stored[0].domain.as_deref(), Some(REMOTE));
    assert_eq!(stored[0].engram, HELD);
    assert_eq!(stored[0].checksum, HELD_SUM, "the checksum it had");
}

#[tokio::test]
async fn a_rewrite_of_another_section_stores_the_connected_form() {
    let (fx, _team) = page_from_before_the_mount().await;
    let key = fx.engine.sources().unwrap().records()[0].key();
    let text = std::fs::read_to_string(fx.root.join("reflections/overview.md")).unwrap();
    let write = WriteReflectionParams {
        domain: "eng".into(),
        path: "overview.md".into(),
        markdown: Some(format!("{text}\n## Later\n\nMore.\n")),
        ..Default::default()
    };
    fx.engine
        .write_reflection(&write, &ReflectionCaller::owner())
        .await
        .unwrap();
    let stored = stored_sources(&fx);
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].server.as_deref(), Some(key.as_str()));
    assert_eq!(stored[0].domain.as_deref(), Some(REMOTE));
    assert_eq!(stored[0].checksum, HELD_SUM);
}

/// While the server does not answer, a section that stores such a source
/// may be written again citing it by the mount's name: it keeps the
/// checksum it had, in the connected form.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offline_server_lets_a_section_keep_a_source_from_before_the_mount() {
    let (fx, team) = page_from_before_the_mount().await;
    let key = fx.engine.sources().unwrap().records()[0].key();
    team.down.store(true, Ordering::SeqCst);
    let mut rewrite = citing(&["crystalline://corp/guides/onboarding"]);
    rewrite.markdown =
        Some("# Overview\n\nFor me.\n\n## Onboarding\n\nHow I joined, offline.\n".into());
    fx.engine
        .write_reflection(&rewrite, &ReflectionCaller::owner())
        .await
        .unwrap();
    let stored = stored_sources(&fx);
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].server.as_deref(), Some(key.as_str()));
    assert_eq!(stored[0].checksum, HELD_SUM, "the stored checksum");
}

#[tokio::test]
async fn an_unregistered_domain_reads_unavailable_with_reason_not_registered() {
    let (fx, team) = cited_page().await;
    store_as_local(&fx, "project2030").await;
    team.calls.store(0, Ordering::SeqCst);
    let owner = ReflectionCaller::owner();
    let read = read_overview(&fx, &owner).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["state"], "unavailable", "{read}");
    assert_eq!(sources[0]["reason"], "not_registered", "{read}");
    assert_eq!(
        sources[0]["note"], "project2030 is not registered here",
        "{read}"
    );
    let queue = fx.engine.reflect(&eng_queue(), &owner).await.unwrap();
    let items = queue_items(&queue, "source_unavailable");
    assert_eq!(items.len(), 1, "{queue}");
    assert_eq!(items[0]["reason"], "not_registered", "{queue}");
    assert_eq!(
        items[0]["note"],
        "project2030 is not registered here; keep these sources while it may come back, or drop one by writing its section's sources without it",
        "{queue}"
    );
    assert_eq!(team.calls(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_server_reads_unavailable_with_reason_no_answer_and_names_it() {
    let (fx, team) = page_from_before_the_mount().await;
    team.down.store(true, Ordering::SeqCst);
    let owner = ReflectionCaller::owner();
    let read = read_overview(&fx, &owner).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["state"], "unavailable", "{read}");
    assert_eq!(sources[0]["reason"], "no_answer", "{read}");
    let note = sources[0]["note"].as_str().unwrap();
    assert!(
        note.starts_with("corp comes from team, which did not answer ("),
        "{note}"
    );
    let queue = fx.engine.reflect(&eng_queue(), &owner).await.unwrap();
    let items = queue_items(&queue, "source_unavailable");
    assert_eq!(items.len(), 1, "{queue}");
    assert_eq!(items[0]["reason"], "no_answer", "{queue}");
    let note = items[0]["note"].as_str().unwrap();
    assert!(
        note.starts_with("corp comes from team, which did not answer (")
            && note.ends_with("); keep these sources"),
        "{note}"
    );
    assert_eq!(stored_sources(&fx).len(), 1, "kept");
}

#[tokio::test]
async fn an_http_session_reads_reason_not_asked() {
    let (fx, team) = page_from_before_the_mount().await;
    let read = read_overview(&fx, &owner_over_http()).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["state"], "unavailable", "{read}");
    assert_eq!(sources[0]["reason"], "not_asked", "{read}");
    assert_eq!(
        sources[0]["note"],
        "corp comes from team, which is not asked here: this session does not reach connected servers",
        "{read}"
    );
    assert_eq!(team.calls(), 0);
}

#[tokio::test]
async fn the_shared_refusal_names_the_admin_accounts_to_a_stdio_session() {
    let (fx, auth) = with_accounts().await;
    auth.add_user("chief", "chief", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    let why = fx.engine.not_owner_private("eng").await.unwrap().unwrap();
    let accounts = fx.engine.owner_accounts(&Scope::Unrestricted).await;
    assert_eq!(accounts, vec!["boss".to_string(), "chief".to_string()]);
    let sentence = why.sentence("eng", &accounts);
    assert!(
        sentence.contains(
            "\ncrystalline domain visibility eng private --owner boss\ncrystalline domain visibility eng private --owner chief"
        ),
        "{sentence}"
    );
    assert!(!sentence.contains("<account>"), "{sentence}");
    assert!(
        sentence.contains("the other accounts lose the domain and the instance admins keep it"),
        "{sentence}"
    );
    let signed_in = fx.engine.owner_accounts(&user("boss", true)).await;
    assert_eq!(signed_in, vec!["boss".to_string()]);
}

/// Review Focus 5 for a source from before the mount: an account that is
/// no instance admin learns nothing of it or of its server, and its read
/// asks no server. An admin sees it as a connected source: through the
/// JSON API, not over MCP on HTTP.
#[tokio::test]
async fn a_non_admin_reader_does_not_see_a_source_from_before_the_mount() {
    let (fx, team) = page_from_before_the_mount().await;
    let auth = Arc::new(
        AuthStore::open(&fx.tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("ann", "ann", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    auth.add_user("boss", "boss", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    fx.engine
        .set_domain_access(Arc::new(DomainAccess::new(auth.clone())));
    let ann = ReflectionCaller::person(user("ann", false), "ann");
    let read = read_overview(&fx, &ann).await;
    assert_eq!(read_sources(&read), json!([]), "{read}");
    let section = read["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["heading"] == "Onboarding")
        .unwrap();
    assert_eq!(section["hidden_sources"], 1, "{read}");
    let markdown = read["markdown"].as_str().unwrap();
    assert!(!markdown.contains("corp"), "{markdown}");
    assert!(!markdown.contains(HELD), "{markdown}");
    let text = read.to_string();
    assert!(
        !text.contains("team") && !text.contains("not_asked"),
        "{read}"
    );
    let queue = fx.engine.reflect(&eng_queue(), &ann).await.unwrap();
    let text = queue["queue"].to_string();
    assert!(
        !text.contains(HELD) && !text.contains("team") && !text.contains("not_asked"),
        "{queue}"
    );
    assert!(queue_items(&queue, "source_changed").is_empty(), "{queue}");
    assert!(
        queue_items(&queue, "source_unavailable").is_empty(),
        "{queue}"
    );
    assert_eq!(team.calls(), 0);

    // An admin over MCP on HTTP is no machine owner: as for a connected
    // source, nothing shows and no server is asked.
    let admin_over_http = ReflectionCaller {
        reaches_mounts: false,
        ..ReflectionCaller::person(user("boss", true), "boss")
    };
    let read = read_overview(&fx, &admin_over_http).await;
    assert_eq!(read_sources(&read), json!([]), "{read}");
    assert_eq!(team.calls(), 0);
    // The same admin through the JSON API is the owner's stand-in and sees
    // it, but `eng` is shared with ann now, so no server is asked, and the
    // source says why.
    let boss = ReflectionCaller::person(user("boss", true), "boss");
    let read = read_overview(&fx, &boss).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["state"], "unavailable", "{read}");
    assert_eq!(sources[0]["reason"], "not_asked", "{read}");
    assert_eq!(
        sources[0]["note"],
        "corp comes from team, which is not asked here: only a page in a domain only you read asks them, and 'eng' is not one",
        "{read}"
    );
    assert_eq!(team.calls(), 0);
}

/// A source from before the mount whose local domain is still registered,
/// now shadowed by the mount of the same name, is read through the mount.
#[tokio::test]
async fn a_source_whose_local_domain_a_mount_shadows_is_checked_through_the_mount() {
    let fx = fixture_with(
        &[("MANIFEST.md", &crate::fixture::manifest("reflection: on\n"))],
        |cfg, base| {
            cfg.remote = Some(crystalline_core::config::RemoteConfig {
                deadline_ms: Some(DEADLINE.as_millis() as u64),
            });
            let root = base.join("corp");
            std::fs::create_dir_all(root.join("guides")).unwrap();
            std::fs::write(
                root.join("MANIFEST.md"),
                crystalline_core::manifest_template("corp", "2026-01-01"),
            )
            .unwrap();
            std::fs::write(
                root.join("guides/onboarding.md"),
                crate::fixture::engram("Local", "guides/onboarding", "- [fact] local"),
            )
            .unwrap();
            cfg.domains.insert(
                "corp".to_string(),
                crystalline_core::config::DomainEntry::file(root),
            );
        },
    )
    .await;
    let team = Team::new();
    let url = serve(team.app()).await;
    connect_team_at(&fx, &url);
    assert!(
        fx.engine.shadowed_domains().contains("corp"),
        "the mount shadows the local corp"
    );
    let owner = ReflectionCaller::owner();
    fx.engine
        .write_reflection(&citing(&["crystalline://corp/guides/onboarding"]), &owner)
        .await
        .unwrap();
    store_as_local(&fx, "corp").await;
    let read = read_overview(&fx, &owner).await;
    let sources = read_sources(&read);
    assert_eq!(sources[0]["state"], "current", "the server's: {read}");
    assert_eq!(sources[0]["title"], "Onboarding", "{read}");

    // The local copy changes: no item.
    std::fs::write(
        fx.tmp.path().join("corp").join("guides/onboarding.md"),
        crate::fixture::engram("Local", "guides/onboarding", "- [fact] local, changed"),
    )
    .unwrap();
    fx.engine.sync(None).await.unwrap();
    let queue = fx.engine.reflect(&eng_queue(), &owner).await.unwrap();
    assert!(queue_items(&queue, "source_changed").is_empty(), "{queue}");
    assert!(
        queue_items(&queue, "source_unavailable").is_empty(),
        "{queue}"
    );
    // The server's engram changes: an update item.
    team.set(HELD, "7a7a7a", "current", 1_800_000_000);
    let queue = fx.engine.reflect(&eng_queue(), &owner).await.unwrap();
    assert_eq!(queue_items(&queue, "source_changed").len(), 1, "{queue}");
}
