//! The history of an engram over the JSON API: the answers, the statuses and
//! what never leaves the server.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use crystalline_core::time;
use crystalline_remote::RemoteError;
use crystalline_service::daemon::http_router;
use crystalline_service::rest::{AuthStore, Role};
use reqwest::Method;
use serde_json::{Value, json};

use super::github_governed::{PASSWORD, client, login, with_session};
use super::history::{ALPHA, Team, commit, connect, connect_with, list, stamped, three_versions};
use super::origin::engram;
use crate::support::{MockProvider, ScratchStateDir, maintenance_guard};

const HISTORY: &str = "/api/v1/domains/team/history";
const VERSION: &str = "/api/v1/domains/team/history/version";
const RESTORE: &str = "/api/v1/domains/team/history/restore";

type Session = (String, String);

/// `team` behind the whole router, with `ada` (Ada L) an editor, `bob` an
/// editor whose display name is his login, and `vera` a viewer.
struct Served {
    addr: std::net::SocketAddr,
    root: PathBuf,
    mock: Arc<MockProvider>,
    auth: Arc<AuthStore>,
    /// A restore marks its domain in the state directory.
    state: ScratchStateDir,
    _tmp: tempfile::TempDir,
}

async fn serve(team: Team) -> Served {
    let state = ScratchStateDir::acquire();
    let auth = team.accounts(&[]).await;
    for (name, display, role) in [
        ("ada", "Ada L", Role::Editor),
        ("bob", "Bob", Role::Editor),
        ("vera", "Vera V", Role::Viewer),
    ] {
        auth.add_user(name, display, None, role, PASSWORD)
            .await
            .unwrap();
    }
    let Team {
        tmp,
        root,
        eng,
        mock,
    } = team;
    let router = http_router(
        Arc::new(eng),
        Arc::new(AtomicUsize::new(0)),
        &[],
        auth.clone(),
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let service = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, service).await.unwrap();
    });
    Served {
        addr,
        root,
        mock,
        auth,
        state,
        _tmp: tmp,
    }
}

impl Served {
    async fn login(&self, name: &str) -> Session {
        login(self.addr, name).await.unwrap()
    }

    async fn ask(
        &self,
        who: Option<&Session>,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> (u16, reqwest::header::HeaderMap, Value) {
        let mut request = with_session(
            client().request(method, format!("http://{}{path}", self.addr)),
            who,
        );
        if let Some(body) = body {
            request = request.json(body);
        }
        let answer = request.send().await.unwrap();
        let (status, headers) = (answer.status().as_u16(), answer.headers().clone());
        (status, headers, answer.json().await.unwrap_or(Value::Null))
    }

    async fn get(&self, who: &Session, path: &str) -> (u16, Value) {
        let (status, _, body) = self.ask(Some(who), Method::GET, path, None).await;
        (status, body)
    }

    async fn restore(&self, who: &Session, body: Value) -> (u16, Value) {
        let (status, _, body) = self
            .ask(Some(who), Method::POST, RESTORE, Some(&body))
            .await;
        (status, body)
    }

    async fn checksum(&self, who: &Session) -> Value {
        let (status, page) = self.get(who, "/api/v1/domains/team/engrams/alpha").await;
        assert_eq!(status, 200, "{page}");
        page["checksum"].clone()
    }

    fn file(&self) -> Vec<u8> {
        std::fs::read(self.root.join(ALPHA)).unwrap()
    }
}

fn text(body: &str) -> String {
    String::from_utf8(engram("Alpha", "alpha", body)).unwrap()
}

#[tokio::test]
async fn the_list_a_version_and_a_restore() {
    let (team, shas) = three_versions().await;
    let s = serve(team).await;
    let ada = s.login("ada").await;
    let (status, listed) = s.get(&ada, &format!("{HISTORY}?engram=alpha")).await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["versions"].as_array().unwrap().len(), 3, "{listed}");
    assert_eq!(
        listed["versions"][1],
        json!({
            "commit": shas[1],
            "at": "2026-12-01T10:00:00Z",
            "authors": ["Ada L"],
            "server_backup": false,
            "message": format!("Edit {}", shas[1]),
            "url": listed["versions"][1]["url"],
        })
    );
    assert_eq!(
        (&listed["connected"], &listed["more"], &listed["newer_here"]),
        (&json!(true), &json!(false), &json!(false))
    );
    assert!(listed.get("held").is_none(), "{listed}");

    let one = format!("{VERSION}?engram=alpha&page=1&commit={}", shas[1]);
    let (status, version) = s.get(&ada, &one).await;
    assert_eq!(status, 200, "{version}");
    assert_eq!(
        version,
        json!({
            "commit": shas[1],
            "text": text("one\ntwo"),
            "before": text("one"),
            "added": 1,
            "removed": 0,
            "writer": null,
            "restorable": true,
        })
    );
    // A viewer reads all of it and is offered no restore.
    let vera = s.login("vera").await;
    let (status, hers) = s.get(&vera, &one).await;
    assert_eq!(status, 200, "{hers}");
    assert_eq!(hers["restorable"], false);

    let mut body = json!({
        "engram": "alpha",
        "page": 1,
        "commit": shas[0],
        "expected_checksum": s.checksum(&ada).await,
    });
    let (status, refused) = s.restore(&vera, body.clone()).await;
    assert_eq!(status, 403, "{refused}");
    assert_eq!(s.file(), engram("Alpha", "alpha", "one\n2\nthree"));
    let (status, receipt) = s.restore(&ada, body.clone()).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["permalink"], "alpha", "{receipt}");
    let saved = |who: &str| {
        let (rest, generated) = stamped(std::str::from_utf8(&s.file()).unwrap());
        assert_eq!(generated.unwrap().by, who);
        rest
    };
    assert_eq!(saved("human:ada"), text("one"));
    // The page number may be left out.
    body.as_object_mut().unwrap().remove("page");
    body["commit"] = json!(shas[1]);
    body["expected_checksum"] = s.checksum(&ada).await;
    let (status, receipt) = s.restore(&ada, body).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(saved("human:ada"), text("one\ntwo"));
}

/// A version without a text to show.
#[tokio::test]
async fn what_a_version_without_a_text_misses_is_null() {
    let mock = Arc::new(MockProvider::new());
    let binary = commit(&mock, ALPHA, vec![0xff, 0xfe, 0x00]);
    let now = commit(&mock, ALPHA, engram("Alpha", "alpha", "now"));
    list(&mock, ALPHA, &[&now, &binary]);
    let s = serve(connect(mock, &now, None).await).await;
    let ada = s.login("ada").await;
    let (status, version) = s
        .get(&ada, &format!("{VERSION}?engram=alpha&commit={binary}"))
        .await;
    assert_eq!(status, 200, "{version}");
    assert_eq!(
        version,
        json!({
            "commit": binary,
            "text": null,
            "before": null,
            "added": null,
            "removed": null,
            "writer": null,
            "restorable": false,
            "note": "This version is not UTF-8 text, so it cannot be shown.",
        })
    );
}

#[tokio::test]
async fn a_request_names_one_page_and_a_page_of_the_list_up_to_100() {
    let (team, shas) = three_versions().await;
    let s = serve(team).await;
    let ada = s.login("ada").await;
    let calls = s.mock.file_commits_calls().len();
    let sha = &shas[1];
    for (query, word) in [
        ("", "engram"),
        ("engram=", "engram"),
        ("engram=alpha&reflection=a.md", "not both"),
        ("engram=alpha&page=0", "100"),
        ("engram=alpha&page=101", "100"),
        ("engram=alpha&page=-1", "100"),
        ("engram=alpha&page=4294967297", "100"),
    ] {
        let mut body = json!({ "commit": sha, "expected_checksum": "x" });
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap();
            body[key] = match value.parse::<i64>() {
                Ok(number) => json!(number),
                Err(_) => json!(value),
            };
        }
        for (status, answer) in [
            s.get(&ada, &format!("{HISTORY}?{query}")).await,
            s.get(&ada, &format!("{VERSION}?{query}&commit={sha}"))
                .await,
            s.restore(&ada, body).await,
        ] {
            assert_eq!(status, 422, "{query}: {answer}");
            let detail = answer["detail"].as_str().unwrap();
            assert!(detail.contains(word), "{query}: {detail}");
        }
    }
    assert_eq!(s.mock.file_commits_calls().len(), calls, "no question");
    let (status, last) = s
        .get(&ada, &format!("{HISTORY}?engram=alpha&page=100"))
        .await;
    assert_eq!(status, 200, "{last}");
    // No such version.
    let unknown = format!("{VERSION}?engram=alpha&commit=main");
    let (status, answer) = s.get(&ada, &unknown).await;
    assert_eq!(status, 404, "{answer}");
}

/// `generated.by` in every form this server writes, and some that people
/// write by hand.
#[tokio::test]
async fn the_writer_is_a_name_and_never_a_login() {
    let long = format!("{}-login", "u".repeat(112));
    let forms = [
        ("human:ada", "Ada L"),
        ("Human:ADA", "Ada L"),
        // The display name says the login.
        ("human:bob", "Someone"),
        // No account here, an address, nothing.
        ("human:gone-login", "Someone"),
        ("human:gone@corp.example", "Someone"),
        ("human:", "Someone"),
        ("human: gone-login", "Someone"),
        ("human : ada", "Ada L"),
        // An agent for a person, as it is stored and as it is composed.
        ("claude-code/2.0-for-ada", "claude-code/2.0"),
        ("claude-code/2.0 for ada", "claude-code/2.0"),
        ("claude-code/2.0-for-gone-for-ever", "claude-code/2.0"),
        ("claude-code/2.0-for-gone@corp.example", "claude-code/2.0"),
        ("agent-for-ada", "agent"),
        ("-for-ada", "Someone"),
        // An agent of the loops.
        ("claude-code/2.0-for-agent:nightly", "claude-code/2.0"),
        // An agent that calls itself like an account, and a login alone.
        ("ada-for-ada", "Someone"),
        ("bob/1.0-for-ada", "Someone"),
        ("ada", "Someone"),
        ("@ada", "Someone"),
        ("gone@corp.example", "Someone"),
        ("written by ada (by hand)", "Someone"),
        // A login so long that the agent's name found no place.
        (long.as_str(), "Someone"),
        // Nobody signed in.
        ("claude-code/2.0", "claude-code/2.0"),
        ("process:crystalline-cli", "process:crystalline-cli"),
        ("team-bot/1.0", "team-bot/1.0"),
    ];
    let mock = Arc::new(MockProvider::new());
    let shas = forms.map(|(by, _)| {
        let text = text("one").replace(
            "recorded_at: 2026-01-01\n",
            &format!("recorded_at: 2026-01-01\ngenerated: {{ by: '{by}', at: 2026-08-29T09:00:00+00:00 }}\n"),
        );
        commit(&mock, ALPHA, text.into_bytes())
    });
    list(
        &mock,
        ALPHA,
        &shas.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let s = serve(connect(mock, &shas[0], None).await).await;
    let ada = s.login("ada").await;
    for ((by, shown), (index, sha)) in forms.iter().zip(shas.iter().enumerate()) {
        let page = index / 20 + 1;
        let path = format!("{VERSION}?engram=alpha&page={page}&commit={sha}");
        let (status, version) = s.get(&ada, &path).await;
        assert_eq!(status, 200, "{by}: {version}");
        assert!(version["text"].as_str().unwrap().contains(by), "{version}");
        assert_eq!(version["writer"], *shown, "{by}");
    }
}

#[tokio::test]
async fn github_that_does_not_answer_is_a_503_with_a_sentence() {
    let (team, _) = three_versions().await;
    let s = serve(team).await;
    let ada = s.login("ada").await;
    let path = format!("{HISTORY}?engram=alpha");
    s.mock
        .fail_file_commits(Some(|| RemoteError::offline("api.github.com", "refused")));
    let (status, answer) = s.get(&ada, &path).await;
    assert_eq!(status, 503, "{answer}");
    s.mock.fail_file_commits(Some(|| RemoteError::RateLimited {
        reset: Some(time::now() + time::hours(1)),
        answer: None,
    }));
    for _ in ["GitHub says so", "the pause"] {
        let (status, headers, answer) = s.ask(Some(&ada), Method::GET, &path, None).await;
        assert_eq!(status, 503, "{answer}");
        let detail = answer["detail"].as_str().unwrap();
        assert!(
            detail.starts_with("GitHub is rate limiting this server."),
            "{detail}"
        );
        let wait: u64 = headers["retry-after"].to_str().unwrap().parse().unwrap();
        assert!((3500..=3600).contains(&wait), "{wait}");
    }
}

/// A stale engram is answered as its save answers it.
#[tokio::test]
async fn a_stale_restore_writes_nothing_and_says_what_is_there() {
    let (team, shas) = three_versions().await;
    let s = serve(team).await;
    let ada = s.login("ada").await;
    let body = json!({ "engram": "alpha", "commit": shas[0], "expected_checksum": "0000" });
    let (status, answer) = s.restore(&ada, body).await;
    assert_eq!(status, 412, "{answer}");
    let there = engram("Alpha", "alpha", "one\n2\nthree");
    assert_eq!(s.file(), there);
    assert_eq!(answer["current_content"], String::from_utf8(there).unwrap());
    let checksum = s.checksum(&ada).await;
    let etag = answer["current_etag"].as_str().unwrap();
    assert!(etag.contains(checksum.as_str().unwrap()), "{answer}");

    // The same as the save says.
    let save = client()
        .put(format!(
            "http://{}/api/v1/domains/team/engrams/alpha",
            s.addr
        ))
        .header("if-match", "\"0000\"")
        .json(&json!({ "content": text("mine") }));
    let save = with_session(save, Some(&ada)).send().await.unwrap();
    let status = save.status().as_u16();
    let saved: Value = save.json().await.unwrap();
    assert_eq!(status, 412, "{saved}");
    assert_eq!(answer, saved);
}

/// Each route, asked by `who` about `page` of `domain`.
async fn each_route(
    s: &Served,
    who: Option<&Session>,
    domain: &str,
    page: &str,
) -> [(u16, Value); 3] {
    let base = format!("/api/v1/domains/{domain}/history");
    let body = json!({ "engram": page, "commit": "abc", "expected_checksum": "x" });
    let ask = |method, path: String, body: Option<Value>| async move {
        let (status, _, answer) = s.ask(who, method, &path, body.as_ref()).await;
        (status, answer["detail"].clone())
    };
    [
        ask(Method::GET, format!("{base}?engram={page}"), None).await,
        ask(
            Method::GET,
            format!("{base}/version?engram={page}&commit=abc"),
            None,
        )
        .await,
        ask(Method::POST, format!("{base}/restore"), Some(body)).await,
    ]
}

#[tokio::test]
async fn who_may_not_read_the_page_meets_a_page_that_is_not_there() {
    let (team, _) = three_versions().await;
    let s = serve(team).await;
    s.auth
        .set_domain_visibility("team", true, "ada")
        .await
        .unwrap();
    let (ada, bob) = (s.login("ada").await, s.login("bob").await);
    let hidden = each_route(&s, Some(&bob), "team", "alpha").await;
    let ghost = each_route(&s, Some(&bob), "ghost", "alpha").await;
    for ((status, detail), (_, ghost)) in hidden.iter().zip(&ghost) {
        assert_eq!(*status, 404, "{detail}");
        assert_eq!(
            detail.as_str().unwrap(),
            ghost.as_str().unwrap().replace("ghost", "team")
        );
    }
    for (status, detail) in each_route(&s, Some(&ada), "team", "nope").await {
        assert_eq!(status, 404, "{detail}");
    }
}

/// A visitor hears the same from both reads about a page, a missing one and a
/// domain nobody registered. The restore answers as every write does: 401, and
/// 404 for a domain a visitor does not see.
#[tokio::test]
async fn a_visitor_is_asked_to_sign_in() {
    let (team, _) = three_versions().await;
    team.eng
        .configure(&crystalline_service::engine::ConfigureAction::Set {
            key: "auth.anonymous".into(),
            value: "true".into(),
        })
        .await
        .unwrap();
    let s = serve(team).await;
    let calls = s.mock.file_commits_calls().len();
    let mut said = std::collections::BTreeSet::new();
    for (domain, page, write) in [
        ("team", "alpha", 401),
        ("team", "nope", 401),
        ("ghost", "alpha", 404),
    ] {
        let [list, version, (status, detail)] = each_route(&s, None, domain, page).await;
        for (status, detail) in [list, version] {
            assert_eq!(status, 403, "{detail}");
            said.insert(detail.to_string());
        }
        assert_eq!(status, write, "{domain}/{page}: {detail}");
    }
    assert_eq!(said.len(), 1, "{said:?}");
    s.auth
        .set_domain_visibility("team", true, "ada")
        .await
        .unwrap();
    let [_, _, (status, hidden)] = each_route(&s, None, "team", "alpha").await;
    let [_, _, (_, ghost)] = each_route(&s, None, "ghost", "alpha").await;
    assert_eq!(status, 404, "{hidden}");
    assert_eq!(
        hidden.as_str().unwrap(),
        ghost.as_str().unwrap().replace("ghost", "team")
    );
    assert_eq!(s.mock.file_commits_calls().len(), calls);
}

/// The save goes where the address points, and the sweep is owed there.
#[tokio::test]
async fn a_restore_by_full_address_marks_the_domain_it_saved_in() {
    let _serialized = maintenance_guard().await;
    let (team, shas) = three_versions().await;
    team.eng.domain_add_virtual("here").await.unwrap();
    let s = serve(team).await;
    std::fs::remove_file(s.state.maintenance_path()).ok();
    let ada = s.login("ada").await;
    let mut body = json!({
        "engram": "crystalline://team/alpha",
        "commit": shas[0],
        "expected_checksum": "0000",
    });
    let path = "/api/v1/domains/here/history/restore";
    let (status, _, stale) = s.ask(Some(&ada), Method::POST, path, Some(&body)).await;
    assert_eq!(status, 412, "{stale}");
    assert!(stale["current_content"].as_str().unwrap().contains("three"));
    body["expected_checksum"] = s.checksum(&ada).await;
    let (status, _, receipt) = s.ask(Some(&ada), Method::POST, path, Some(&body)).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["domain"], "team");
    let saved = String::from_utf8(s.file()).unwrap();
    assert_eq!(stamped(&saved).0, text("one"));
    let pending = crystalline_service::maintenance::load().pending_domains;
    assert!(pending.contains(&"team".to_string()), "{pending:?}");
    assert!(!pending.contains(&"here".to_string()), "{pending:?}");
}

#[tokio::test]
async fn a_locked_domain_restores_nothing() {
    let (team, shas) = three_versions().await;
    let s = serve(team).await;
    let ada = s.login("ada").await;
    let checksum = s.checksum(&ada).await;
    let manifest = s.root.join("MANIFEST.md");
    let open = std::fs::read_to_string(&manifest).unwrap();
    let locked = open.replacen("status: current\n", "status: current\nread_only: on\n", 1);
    assert_ne!(locked, open);
    std::fs::write(&manifest, locked).unwrap();
    let body = json!({ "engram": "alpha", "commit": shas[0], "expected_checksum": checksum });
    let (status, refused) = s.restore(&ada, body).await;
    assert_eq!(status, 403, "{refused}");
    assert!(
        refused["detail"].as_str().unwrap().contains("read-only"),
        "{refused}"
    );
    assert_eq!(s.file(), engram("Alpha", "alpha", "one\n2\nthree"));
}

#[tokio::test]
async fn where_changes_are_reviewed_a_restore_is_the_callers_draft() {
    let (team, shas) = three_versions().await;
    team.eng
        .set_review_mode(
            "team",
            Some(crystalline_core::config::ReviewMode::Overlay),
            crystalline_service::ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    let s = serve(team).await;
    let (ada, bob) = (s.login("ada").await, s.login("bob").await);
    let body = json!({
        "engram": "alpha",
        "commit": shas[0],
        "expected_checksum": s.checksum(&ada).await,
    });
    let (status, receipt) = s.restore(&ada, body).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["draft"], true, "{receipt}");
    let path = "/api/v1/domains/team/engrams/alpha";
    let (_, hers) = s.get(&ada, path).await;
    let (hers, generated) = stamped(hers["content"].as_str().unwrap());
    assert_eq!(hers, text("one"));
    assert_eq!(generated.unwrap().by, "human:ada");
    let (_, shared) = s.get(&bob, path).await;
    assert_eq!(shared["content"], text("one\n2\nthree"));
    assert_eq!(s.file(), text("one\n2\nthree").into_bytes());
}

#[tokio::test]
async fn a_request_without_a_commit_does_not_read() {
    let (team, _) = three_versions().await;
    let s = serve(team).await;
    let ada = s.login("ada").await;
    let (status, answer) = s.get(&ada, &format!("{VERSION}?engram=alpha")).await;
    assert_eq!(status, 400, "{answer}");
    let body = json!({ "engram": "alpha", "expected_checksum": "x" });
    // JSON that lacks a field, which every write answers with 422.
    let (status, answer) = s.restore(&ada, body).await;
    assert_eq!(status, 422, "{answer}");
}

#[tokio::test]
async fn a_restore_needs_the_csrf_token() {
    let (team, shas) = three_versions().await;
    let s = serve(team).await;
    let ada = s.login("ada").await;
    let checksum = s.checksum(&ada).await;
    let request = client()
        .post(format!("http://{}{RESTORE}", s.addr))
        .header("cookie", format!("fluid_session={}", ada.0))
        .json(&json!({ "engram": "alpha", "commit": shas[0], "expected_checksum": checksum }));
    let answer = request.send().await.unwrap();
    assert_eq!(answer.status(), 403);
    assert_eq!(s.file(), engram("Alpha", "alpha", "one\n2\nthree"));
}

#[tokio::test]
async fn a_read_only_server_shows_the_history_and_restores_nothing() {
    let mock = Arc::new(MockProvider::new());
    let shas = ["one", "two"].map(|body| commit(&mock, ALPHA, engram("Alpha", "alpha", body)));
    list(&mock, ALPHA, &[&shas[1], &shas[0]]);
    let s = serve(connect_with(mock, &shas[1], None, true).await).await;
    let ada = s.login("ada").await;
    let path = format!("{VERSION}?engram=alpha&commit={}", shas[0]);
    let (status, version) = s.get(&ada, &path).await;
    assert_eq!(status, 200, "{version}");
    assert_eq!(version["restorable"], false);
    let body = json!({
        "engram": "alpha",
        "commit": shas[0],
        "expected_checksum": s.checksum(&ada).await,
    });
    let (status, refused) = s.restore(&ada, body).await;
    assert_eq!(status, 403, "{refused}");
    assert!(
        refused["detail"]
            .as_str()
            .unwrap()
            .starts_with("this instance is read-only"),
        "{refused}"
    );
    assert_eq!(s.file(), engram("Alpha", "alpha", "two"));
}

/// The MANIFEST has a history and is not restored from it.
#[tokio::test]
async fn the_manifest_is_shown_and_not_restored() {
    let (team, shas) = three_versions().await;
    list(&team.mock, "MANIFEST.md", &[&shas[2], &shas[0]]);
    let s = serve(team).await;
    let ada = s.login("ada").await;
    let path = format!("{VERSION}?engram=manifest&commit={}", shas[0]);
    let (status, version) = s.get(&ada, &path).await;
    assert_eq!(status, 200, "{version}");
    assert_eq!(version["restorable"], false);
    let body = json!({ "engram": "manifest", "commit": shas[0], "expected_checksum": "x" });
    let (status, refused) = s.restore(&ada, body).await;
    assert_eq!(status, 422, "{refused}");
    assert!(
        refused["detail"].as_str().unwrap().contains("MANIFEST"),
        "{refused}"
    );
}

/// `history` of each row of the listing `who` gets, by domain name.
async fn offered(s: &Served, who: Option<&Session>) -> std::collections::BTreeMap<String, Value> {
    let (status, _, listing) = s.ask(who, Method::GET, "/api/v1/domains", None).await;
    assert_eq!(status, 200, "{listing}");
    listing["domains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let name = row["name"].as_str().unwrap().to_string();
            (name, row["history"].clone())
        })
        .collect()
}

/// A row of the listing offers a history exactly where the route has one, for
/// people who may not share too, and asks GitHub nothing for it.
#[tokio::test]
async fn the_listing_says_which_domains_have_a_history() {
    let (team, _) = three_versions().await;
    team.eng.domain_add_virtual("cloud").await.unwrap();
    let plain = team.tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(
        plain.join("MANIFEST.md"),
        crystalline_core::manifest_template("plain", "2026-01-01"),
    )
    .unwrap();
    std::fs::write(plain.join("alpha.md"), engram("Alpha", "alpha", "one")).unwrap();
    team.eng
        .domain_add_local(Some("plain"), Some(plain.to_str().unwrap()))
        .await
        .unwrap();
    team.eng.sync(None).await.unwrap();
    team.eng
        .configure(&crystalline_service::engine::ConfigureAction::Set {
            key: "auth.anonymous".into(),
            value: "true".into(),
        })
        .await
        .unwrap();
    let s = serve(team).await;
    let calls = s.mock.file_commits_calls().len();
    for name in ["ada", "vera"] {
        let who = s.login(name).await;
        let rows = offered(&s, Some(&who)).await;
        assert_eq!(rows["team"], true, "{name}: {rows:?}");
        assert_eq!(rows["plain"], false, "{name}: {rows:?}");
        assert_eq!(rows["cloud"], false, "{name}: {rows:?}");
    }
    let visitor = offered(&s, None).await;
    assert_eq!(visitor["team"], false, "{visitor:?}");
    assert_eq!(s.mock.file_commits_calls().len(), calls);
    let ada = s.login("ada").await;
    for (domain, connected) in [("team", true), ("plain", false)] {
        let path = format!("/api/v1/domains/{domain}/history?engram=alpha");
        let (status, answer) = s.get(&ada, &path).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["connected"], connected, "{domain}: {answer}");
    }
}

/// With GitHub switched off a connected domain has no history.
#[tokio::test]
async fn the_listing_offers_no_history_while_github_is_off() {
    let (team, _) = three_versions().await;
    team.eng
        .configure(&crystalline_service::engine::ConfigureAction::Set {
            key: "github.enabled".into(),
            value: "false".into(),
        })
        .await
        .unwrap();
    let s = serve(team).await;
    let ada = s.login("ada").await;
    assert_eq!(offered(&s, Some(&ada)).await["team"], false);
    let (status, answer) = s.get(&ada, &format!("{HISTORY}?engram=alpha")).await;
    assert_eq!((status, &answer["connected"]), (200, &json!(false)));
}
