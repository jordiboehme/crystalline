//! The history of a Reflection page over the JSON API.

use std::sync::Arc;

use reqwest::Method;
use serde_json::{Value, json};

use crate::backup::{ANNA, edit, home_with_names, signed_in_owner};
use crate::history::{commit, listed};
use crate::rest::{Served, Session, anonymous, serve_fx, serve_with};
use crate::support::MockProvider;

const HISTORY: &str = "/api/v1/domains/eng/history";

/// `a.md` in two versions, behind the router.
async fn two_versions(private: bool) -> (Served, [String; 2]) {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "one", &signed_in_owner(ANNA)).await;
    let first = commit(&fx, &mock).await;
    edit(&fx, "a.md", "two", &signed_in_owner(ANNA)).await;
    let second = commit(&fx, &mock).await;
    listed(&mock, "a.md", &[&second, &first]);
    (serve_fx(fx, private).await, [first, second])
}

fn file(s: &Served) -> String {
    std::fs::read_to_string(s.fx.root.join("reflections/a.md")).unwrap()
}

async fn restore(who: &Session, commit: &str, checksum: &Value) -> (u16, Value) {
    let body = json!({ "reflection": "a.md", "commit": commit, "expected_checksum": checksum });
    who.send(Method::POST, &format!("{HISTORY}/restore"), Some(body))
        .await
}

#[tokio::test]
async fn the_list_a_version_and_a_restore_of_a_page() {
    let (s, [first, second]) = two_versions(true).await;
    let ed = Session::login(s.addr, "ed").await;
    let (status, listed) = ed.get(&format!("{HISTORY}?reflection=a.md")).await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(
        listed["versions"][0],
        json!({
            "commit": second,
            "at": "2026-12-01T10:00:00Z",
            "authors": ["Anna A"],
            "server_backup": false,
            "message": null,
            "url": listed["versions"][0]["url"],
        })
    );
    assert!(listed["versions"][0]["url"].is_string(), "{listed}");
    assert_eq!(listed["newer_here"], false, "a curator: {listed}");
    // Without a right to the engrams there is no link, and without the right
    // to curate no word about the backup.
    let ann = Session::login(s.addr, "ann").await;
    let (status, hers) = ann.get(&format!("{HISTORY}?reflection=a.md")).await;
    assert_eq!(status, 200, "{hers}");
    assert_eq!(hers["versions"][0]["url"], Value::Null, "{hers}");
    assert!(hers.get("newer_here").is_none(), "{hers}");
    assert!(hers.get("held").is_none(), "{hers}");

    let (status, version) = ed
        .get(&format!(
            "{HISTORY}/version?reflection=a.md&page=1&commit={second}"
        ))
        .await;
    assert_eq!(status, 200, "{version}");
    assert_eq!(
        version,
        json!({
            "commit": second,
            "text": "# Page\n\ntwo\n",
            "before": "# Page\n\none\n",
            "added": 1,
            "removed": 1,
            "writer": null,
            "restorable": false,
        })
    );

    let (_, page) = ed.get("/api/v1/domains/eng/reflections/a.md").await;
    let now = file(&s);
    let (status, stale) = restore(&ed, &first, &json!("0000")).await;
    assert_eq!(status, 409, "{stale}");
    assert!(
        stale["detail"].as_str().unwrap().starts_with("stale edit"),
        "{stale}"
    );
    let vera = Session::login(s.addr, "vera").await;
    let (status, refused) = restore(&vera, &first, &page["checksum"]).await;
    assert_eq!(status, 403, "{refused}");
    assert_eq!(file(&s), now, "nothing is written");
    let (status, receipt) = restore(&ed, &first, &page["checksum"]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["path"], "a.md", "{receipt}");
    assert!(file(&s).ends_with("# Page\n\none\n"), "{}", file(&s));
}

/// Who may not read the page learns nothing on any route, and a visitor is
/// asked to sign in on every one.
#[tokio::test]
async fn strangers_and_visitors_get_no_history_of_a_page() {
    let (s, [first, _]) = two_versions(true).await;
    let nora = Session::login(s.addr, "nora").await;
    let said = |domain: &'static str| {
        let (s, nora, first) = (&s, &nora, &first);
        async move {
            let base = format!("/api/v1/domains/{domain}/history");
            let body = json!({ "reflection": "a.md", "commit": first, "expected_checksum": "x" });
            let mut said = Vec::new();
            for (method, path, body) in [
                (Method::GET, format!("{base}?reflection=a.md"), None),
                (
                    Method::GET,
                    format!("{base}/version?reflection=a.md&commit={first}"),
                    None,
                ),
                (Method::POST, format!("{base}/restore"), Some(body)),
            ] {
                let (status, answer) = nora.send(method.clone(), &path, body.clone()).await;
                assert_eq!(status, 404, "{method} {path}: {answer}");
                said.push(answer["detail"].as_str().unwrap().to_string());
                // This instance has no anonymous viewer.
                let (status, _) = anonymous(s.addr, method, &path, body).await;
                assert_eq!(status, 401);
            }
            said
        }
    };
    let unknown: Vec<_> = said("ghost").await;
    let unknown: Vec<_> = unknown.iter().map(|w| w.replace("ghost", "eng")).collect();
    assert_eq!(said("eng").await, unknown);
    let ed = Session::login(s.addr, "ed").await;
    let (status, answer) = ed.get(&format!("{HISTORY}?reflection=nope.md")).await;
    assert_eq!(status, 404, "{answer}");
}

/// A locked domain takes no restore, and its history stays readable.
#[tokio::test]
async fn a_locked_domain_restores_no_page() {
    let (s, [first, _]) = two_versions(false).await;
    let ed = Session::login(s.addr, "ed").await;
    let (_, page) = ed.get("/api/v1/domains/eng/reflections/a.md").await;
    let manifest = s.fx.root.join("MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let locked = text.replacen("status: stable\n", "status: stable\nread_only: on\n", 1);
    assert_ne!(locked, text);
    std::fs::write(&manifest, locked).unwrap();
    let before = file(&s);
    let (status, refused) = restore(&ed, &first, &page["checksum"]).await;
    assert_eq!(status, 403, "{refused}");
    assert!(
        refused["detail"].as_str().unwrap().contains("read-only"),
        "{refused}"
    );
    assert_eq!(file(&s), before);
    let path = format!("{HISTORY}/version?reflection=a.md&commit={first}");
    let (status, version) = ed.get(&path).await;
    assert_eq!(status, 200, "{version}");
    assert_eq!(version["restorable"], false);
}

/// Where a visitor reads the Reflection, the reads say to sign in with a 403
/// and the restore with the 401 of every write.
#[tokio::test]
async fn a_visitor_who_reads_the_page_restores_nothing() {
    let s = serve_with(true).await;
    let page = "guides/deploying.md";
    let path = format!("/api/v1/domains/eng/reflections/{page}");
    let (status, read) = anonymous(s.addr, Method::GET, &path, None).await;
    assert_eq!(status, 200, "{read}");
    let list = format!("{HISTORY}?reflection={page}");
    let (status, _) = anonymous(s.addr, Method::GET, &list, None).await;
    assert_eq!(status, 403);
    let body = json!({ "reflection": page, "commit": "abc", "expected_checksum": "x" });
    let path = format!("{HISTORY}/restore");
    let (status, answer) = anonymous(s.addr, Method::POST, &path, Some(body)).await;
    assert_eq!(status, 401, "{answer}");
    assert!(
        answer["detail"].as_str().unwrap().contains("sign in"),
        "{answer}"
    );
}

/// The status a page loads says whether its history can be asked for, also to
/// a reader who may not share and reads no engrams.
#[tokio::test]
async fn the_status_says_whether_the_pages_have_a_history() {
    let status = "/api/v1/domains/eng/reflection";
    let (s, _) = two_versions(true).await;
    for name in ["ed", "ann"] {
        let who = Session::login(s.addr, name).await;
        let (code, answer) = who.get(status).await;
        assert_eq!(code, 200, "{answer}");
        assert_eq!(answer["history"], true, "{name}: {answer}");
    }
    // Local: no repository behind the domain.
    let s = serve_with(true).await;
    let ed = Session::login(s.addr, "ed").await;
    let (_, answer) = ed.get(status).await;
    assert_eq!(answer["state"], "on", "{answer}");
    assert_eq!(answer["history"], false, "{answer}");
    let (code, visitor) = anonymous(s.addr, Method::GET, status, None).await;
    assert_eq!((code, &visitor["history"]), (200, &json!(false)));
}
