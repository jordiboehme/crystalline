//! The takeover over the JSON API: who may, what a start answers and when,
//! the sentences of the refusals, and the list over all domains.

use crystalline_core::config::{DomainEntry, GlobalConfig, OriginConfig, load_yaml, save_yaml};
use crystalline_service::rest::Role;
use reqwest::Method;

use super::*;
use crate::rest::{Served, Session, serve_fx};

const TAKEOVER: &str = "/api/v1/domains/eng/reflection/takeover";
const RESOLVE: &str = "/api/v1/domains/eng/reflection/takeover/resolve";
const LIST: &str = "/api/v1/reflection/takeovers";

/// `b` over HTTP, with `boss` as an instance admin beside the accounts of
/// [`serve_fx`]. With `private`, `keeper` owns the domain `eng`.
pub(super) async fn serve(b: &Instance, private: bool) -> (Served, Session) {
    let fx = crate::fixture::Fx {
        tmp: tempfile::tempdir().unwrap(),
        engine: b.eng.clone(),
        root: b.root(),
    };
    let served = serve_fx(fx, private).await;
    served
        .auth
        .add_user("boss", "boss", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    let boss = Session::login(served.addr, "boss").await;
    (served, boss)
}

/// The body of a start as the preview words it.
fn confirmed(mode: &str, home: &str) -> Option<Value> {
    Some(json!({"mode": mode, "home": home}))
}

/// What the forge was asked so far, reads and writes.
pub(super) fn asked(mock: &MockProvider) -> (usize, usize, usize, usize) {
    (
        mock.calls().len(),
        mock.branch_head_calls(),
        mock.tarball_calls(),
        mock.read_file_calls().len(),
    )
}

/// The status once it is no longer at a step that goes on by itself here.
pub(super) async fn settled(session: &Session, path: &str) -> Value {
    for _ in 0..600 {
        let (status, body) = session.get(path).await;
        assert_eq!(status, 200, "{body}");
        let step = body["step"].as_str().unwrap_or_default();
        if step != "changing_home" && step != "restoring" {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the takeover did not go on");
}

/// `call`, which must not wait for a restore that is held.
async fn at_once<T>(call: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), call)
        .await
        .expect("the answer waited for the restore")
}

pub(super) fn detail(body: &Value) -> &str {
    body["detail"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn a_start_answers_the_first_step_and_the_restore_goes_on() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let (_served, boss) = serve(&b, true).await;

    let before = asked(&mock);
    let (status, offered) = boss.get(TAKEOVER).await;
    assert_eq!(status, 200, "{offered}");
    assert_eq!(offered["step"], "none");
    assert_eq!(offered["mode"], "take_over");
    assert!(offered.get("only_here").is_none(), "{offered}");
    assert_eq!(asked(&mock), before, "no call to GitHub");
    let (status, preview) = boss.get(&format!("{TAKEOVER}?preview=true")).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["only_here"], json!(["own.md"]));
    assert_eq!(preview["home"], HOME);

    let hold = b.eng.hold_next_reflection_swap();
    let (status, started) =
        at_once(boss.send(Method::POST, TAKEOVER, confirmed("take_over", HOME))).await;
    assert_eq!(status, 200, "{started}");
    assert_eq!(started["step"], "changing_home", "{started}");
    assert_eq!(record(&b)["by"], "boss");
    hold.reached().await;

    // Whoever asks while the restore runs is answered at once too.
    let (status, second) =
        at_once(boss.send(Method::POST, TAKEOVER, confirmed("take_over", HOME))).await;
    assert_eq!((status, &second["step"]), (200, &json!("restoring")));
    let (status, body) = at_once(boss.send(Method::DELETE, TAKEOVER, None)).await;
    assert_eq!(status, 409, "{body}");
    assert!(detail(&body).contains("nothing to cancel"), "{body}");
    let choice = Some(json!({"choice": "keep_here"}));
    let (status, body) = at_once(boss.send(Method::POST, RESOLVE, choice)).await;
    assert_eq!(status, 409, "{body}");
    assert!(detail(&body).contains("nothing to choose"), "{body}");
    let (_, list) = at_once(boss.get(LIST)).await;
    assert_eq!(list["domains"][0]["step"], "restoring", "{list}");
    assert_eq!(list["domains"][0]["home"], HOME, "the old home");

    hold.release();
    let done = settled(&boss, TAKEOVER).await;
    assert_eq!(done, assert_taken_over(&b).await);
    let (_, list) = boss.get(LIST).await;
    assert_eq!(list, json!({"domains": []}), "the home is here now");

    // The same button restores once the home is here.
    let hold = b.eng.hold_next_reflection_swap();
    let body = confirmed("restore", OTHER);
    let (status, again) = at_once(boss.send(Method::POST, TAKEOVER, body)).await;
    assert_eq!((status, &again["step"]), (200, &json!("restoring")));
    hold.reached().await;
    hold.release();
    assert_eq!(settled(&boss, TAKEOVER).await["step"], "done");
}

/// The admin confirmed one thing, and GitHub says another by now.
#[tokio::test]
async fn a_start_that_was_confirmed_for_something_else_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let (_served, boss) = serve(&b, true).await;
    let main = mock.branch_commit("main");
    let homeless = Some(json!({"mode": "take_over", "home": null}));
    for body in [
        confirmed("take_over", THIRD),
        confirmed("restore", HOME),
        homeless,
    ] {
        let (status, answer) = boss.send(Method::POST, TAKEOVER, body.clone()).await;
        assert_eq!(status, 409, "{body:?}: {answer}");
        assert!(detail(&answer).contains(HOME), "{answer}");
        assert!(detail(&answer).contains("preview again"), "{answer}");
    }
    for body in [
        json!({}),
        json!({"mode": "take_over"}),
        json!({"home": HOME}),
        json!({"mode": "later", "home": HOME}),
        json!({"mode": "take_over", "home": 7}),
    ] {
        let (status, answer) = boss.send(Method::POST, TAKEOVER, Some(body.clone())).await;
        assert_eq!(status, 422, "{body}: {answer}");
    }
    let (status, answer) = boss.send(Method::POST, TAKEOVER, None).await;
    assert_eq!(status, 415, "{answer}");
    assert!(!record_file(&b).exists());
    assert_eq!(mock.branch_commit("main"), main);
    assert_eq!(b.page("own.md"), OWN);
}

#[tokio::test]
async fn a_client_that_goes_away_does_not_stop_a_start() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let (_served, boss) = serve(&b, true).await;
    let downloads = mock.tarball_calls();
    let gate = mock.block_tarball();
    {
        let start = boss.send(Method::POST, TAKEOVER, confirmed("take_over", HOME));
        tokio::pin!(start);
        while mock.tarball_calls() == downloads {
            tokio::select! {
                answer = &mut start => panic!("{answer:?}"),
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
    }
    assert!(!record_file(&b).exists(), "nothing is saved yet");
    gate.send(true).unwrap();
    for _ in 0..600 {
        if record_file(&b).exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    settled(&boss, TAKEOVER).await;
    assert_taken_over(&b).await;
}

#[tokio::test]
async fn a_takeover_that_waits_for_its_merge_is_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let (_served, boss) = serve(&b, true).await;
    boss.send(Method::POST, TAKEOVER, confirmed("take_over", HOME))
        .await;
    let waiting = settled(&boss, TAKEOVER).await;
    assert_eq!(waiting["step"], "waiting_merge", "{waiting}");
    let (_, list) = boss.get(LIST).await;
    let row = &list["domains"][0];
    assert_eq!(row["number"], 1, "{list}");
    assert_eq!(row["can_cancel"], true, "{list}");
    assert_eq!(row["url"], waiting["url"], "{list}");
    let (status, body) = boss.send(Method::DELETE, TAKEOVER, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["step"], "declined", "{body}");
    assert!(mock.calls().contains(&"close_proposal:1".to_string()));
}

#[tokio::test]
async fn a_held_backup_is_settled_by_the_choice() {
    for choice in ["keep_here", "restore_again"] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "sharing: direct\n");
        let b = stopped_in_the_swap(tmp.path(), &mock).await;
        b.eng.skip_reflection_restore("eng", true).await.unwrap();
        let (_served, boss) = serve(&b, true).await;
        let (status, body) = boss
            .send(Method::POST, RESOLVE, Some(json!({"choice": "later"})))
            .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(b.status().await["step"], "backup_held");
        let hold = (choice == "restore_again").then(|| b.eng.hold_next_reflection_swap());
        let body = Some(json!({ "choice": choice }));
        let (status, body) = at_once(boss.send(Method::POST, RESOLVE, body)).await;
        assert_eq!(status, 200, "{body}");
        if let Some(hold) = hold {
            assert_eq!(body["step"], "restoring", "{body}");
            hold.reached().await;
            hold.release();
            settled(&boss, TAKEOVER).await;
            assert_taken_over(&b).await;
        } else {
            assert_eq!(body["step"], "done", "{body}");
            assert_eq!(b.page("own.md"), OWN);
        }
    }
}

#[tokio::test]
async fn only_an_instance_admin_reaches_a_takeover() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let (served, boss) = serve(&b, true).await;
    let before = asked(&mock);
    let choice = json!({"choice": "keep_here"});
    let routes = [
        (Method::GET, TAKEOVER, None),
        (Method::GET, LIST, None),
        (Method::POST, TAKEOVER, confirmed("take_over", HOME)),
        (Method::DELETE, TAKEOVER, None),
        (Method::POST, RESOLVE, Some(choice)),
    ];
    // `keeper` manages the domain, `vera` reads it.
    for name in ["keeper", "vera"] {
        let session = Session::login(served.addr, name).await;
        for (method, path, body) in &routes {
            let (status, answer) = session.send(method.clone(), path, body.clone()).await;
            assert_eq!(status, 403, "{name}: {method} {path}: {answer}");
        }
    }
    // `nora` may not see the domain, and a name nobody registered reads the
    // same.
    let nora = Session::login(served.addr, "nora").await;
    for (method, path, body) in &routes {
        let hidden = nora.send(method.clone(), path, body.clone()).await;
        let ghost = path.replace("/eng/", "/ghost/");
        let ghost = nora.send(method.clone(), &ghost, body.clone()).await;
        assert_eq!(hidden.0, 403, "{method} {path}");
        assert_eq!(
            (hidden.0, detail(&hidden.1)),
            (ghost.0, detail(&ghost.1)),
            "{method} {path}"
        );
    }
    let nobody = reqwest::Client::builder().no_proxy().build().unwrap();
    for (method, path, body) in &routes {
        let url = format!("http://{}{path}", served.addr);
        let mut request = nobody.request(method.clone(), url);
        if let Some(body) = body {
            request = request.json(body);
        }
        let status = request.send().await.unwrap().status();
        assert_eq!(status, 401, "{method} {path}");
    }
    assert_eq!(asked(&mock), before);
    assert!(!record_file(&b).exists());
    let (status, body) = boss
        .get("/api/v1/domains/nowhere/reflection/takeover")
        .await;
    assert_eq!(status, 404, "{body}");
}

#[tokio::test]
async fn a_read_only_instance_shows_the_step_and_starts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = read_only(new_server(tmp.path(), &mock).await, &mock).await;
    let (_served, boss) = serve(&b, true).await;
    for path in [TAKEOVER, LIST] {
        assert_eq!(boss.get(path).await.0, 200, "{path}");
    }
    let choice = json!({"choice": "keep_here"});
    let before = asked(&mock);
    for (method, path, body) in [
        (Method::GET, format!("{TAKEOVER}?preview=true"), None),
        (
            Method::POST,
            TAKEOVER.to_string(),
            confirmed("take_over", HOME),
        ),
        (Method::DELETE, TAKEOVER.to_string(), None),
        (Method::POST, RESOLVE.to_string(), Some(choice)),
    ] {
        let (status, answer) = boss.send(method.clone(), &path, body).await;
        assert_eq!(status, 403, "{method} {path}: {answer}");
        assert!(detail(&answer).contains("read-only"), "{answer}");
    }
    assert_eq!(asked(&mock), before);
}

/// The same server started again with `edit` made to its config file.
async fn reconfigured(
    b: Instance,
    mock: &Arc<MockProvider>,
    edit: impl FnOnce(&mut GlobalConfig),
) -> Instance {
    let path = b.dir.join("config.yaml");
    let mut cfg: GlobalConfig = load_yaml(&path).unwrap();
    edit(&mut cfg);
    save_yaml(&path, &cfg).unwrap();
    restarted(b, mock).await
}

/// The API words some refusals anew for a caller it does not know. An
/// instance admin reads the engine's own.
#[tokio::test]
async fn a_refusal_arrives_as_the_engine_says_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let refused = async |b: &Instance, says: &str| {
        let (_served, boss) = serve(b, true).await;
        let sentence = b.try_start().await.unwrap_err();
        assert!(sentence.contains(says), "{sentence}");
        for (method, path, body) in [
            (
                Method::POST,
                TAKEOVER.to_string(),
                confirmed("take_over", HOME),
            ),
            (Method::GET, format!("{TAKEOVER}?preview=true"), None),
        ] {
            let (status, body) = boss.send(method, &path, body).await;
            assert_eq!(status, 409, "{body}");
            assert_eq!(detail(&body), sentence);
        }
        assert!(!record_file(b).exists());
    };
    let b = reconfigured(b, &mock, |cfg| {
        cfg.github.as_mut().unwrap().enabled = Some(false);
    })
    .await;
    refused(&b, "GitHub collaboration is not enabled").await;
    let b = reconfigured(b, &mock, |cfg| {
        cfg.github.as_mut().unwrap().enabled = Some(true);
        cfg.service.as_mut().unwrap().public_url = None;
    })
    .await;
    refused(&b, "service.public_url").await;
    let b = reconfigured(b, &mock, |cfg| {
        cfg.service.as_mut().unwrap().public_url = Some(OTHER.into());
    })
    .await;
    let empty = mock.add_commit(BTreeMap::new());
    mock.set_branch(BACKUP_BRANCH, &empty);
    refused(&b, "holds no backup").await;
}

#[tokio::test]
async fn a_domain_with_an_accent_in_its_name_is_taken_over() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    first_home(tmp.path(), &mock).await;
    let b = instance(&tmp.path().join("b"), mock.clone(), OTHER).await;
    b.eng
        .origin_add(REPO, Some("café"), None, None, None, None)
        .await
        .unwrap();
    let (_served, boss) = serve(&b, false).await;
    let (_, list) = boss.get(LIST).await;
    assert_eq!(list["domains"][0]["domain"], "café", "{list}");
    let path = "/api/v1/domains/caf%C3%A9/reflection/takeover";
    let (status, body) = boss
        .send(Method::POST, path, confirmed("take_over", HOME))
        .await;
    assert_eq!(status, 200, "{body}");
    let done = settled(&boss, path).await;
    assert_eq!(done["step"], "done", "{done}");
    let folder = b.dir.join("domains/café/reflections");
    assert_eq!(visible(tree(&folder)), BACKED_UP);
}

/// One server with a domain in every state the list knows.
#[tokio::test]
async fn the_list_names_only_what_another_server_is_the_home_of() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let dir = tmp.path().join("b");
    let mut cfg = GlobalConfig {
        domains_root: Some(dir.join("domains")),
        ..GlobalConfig::default()
    };
    cfg.github.get_or_insert_default().enabled = Some(true);
    cfg.service.get_or_insert_default().public_url = Some(OTHER.into());
    let elsewhere = format!("reflection: on\nreflection_home: {HOME}\n");
    let here = format!("reflection: on\nreflection_home: {OTHER}\n");
    let homeless = "reflection: on\n".to_string();
    let off = format!("reflection: off\nreflection_home: {HOME}\n");
    let record = |step: Value, old_home: &str| {
        json!({
            "v": 1, "step": step, "old_home": old_home, "new_home": OTHER, "by": "boss",
            "started_at": "2026-12-21T14:02:00Z", "set_aside": "20261221T140200Z",
        })
        .to_string()
    };
    let restoring = json!({"name": "restoring"});
    let waiting = json!({"name": "waiting_merge", "number": 7, "url": "https://github.test/7"});
    // The name, the MANIFEST, connected or not, and a file in its state.
    let domains = [
        (
            "waits",
            &elsewhere,
            true,
            Some(("reflections-takeover.json", record(waiting, HOME))),
        ),
        (
            "restores",
            &here,
            true,
            Some(("reflections-takeover.json", record(restoring.clone(), HOME))),
        ),
        (
            "own-restore",
            &here,
            true,
            Some(("reflections-takeover.json", record(restoring, OTHER))),
        ),
        ("offered", &elsewhere, true, None),
        (
            "broken",
            &elsewhere,
            true,
            Some(("state.json", "{ half".to_string())),
        ),
        (
            "bad-record",
            &elsewhere,
            true,
            Some(("reflections-takeover.json", "{ half".to_string())),
        ),
        ("here", &here, true, None),
        ("homeless", &homeless, true, None),
        ("off", &off, true, None),
        ("local", &elsewhere, false, None),
        ("gone", &elsewhere, true, None),
    ];
    for (name, lines, connected, state) in &domains {
        let root = dir.join("domains").join(name);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("MANIFEST.md"), manifest(lines)).unwrap();
        let mut entry = DomainEntry::file(root);
        entry.origin = connected.then(|| OriginConfig {
            repo: REPO.into(),
            path: Some(name.to_string()),
            branch: None,
            poll_secs: None,
        });
        cfg.domains.insert(name.to_string(), entry);
        if let Some((file, text)) = state {
            let origin = dir.join("origins").join(name);
            std::fs::create_dir_all(&origin).unwrap();
            std::fs::write(origin.join(file), text).unwrap();
        }
    }
    std::fs::create_dir_all(&dir).unwrap();
    save_yaml(&dir.join("config.yaml"), &cfg).unwrap();
    let b = instance(&dir, mock.clone(), OTHER).await;
    std::fs::remove_dir_all(dir.join("domains/gone")).unwrap();

    let (_served, boss) = serve(&b, false).await;
    let before = asked(&mock);
    let (status, list) = boss.get(LIST).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(asked(&mock), before, "no call to GitHub");
    let rows = list["domains"].as_array().unwrap();
    let names: Vec<&str> = rows.iter().filter_map(|r| r["domain"].as_str()).collect();
    assert_eq!(
        names,
        ["bad-record", "broken", "offered", "restores", "waits"],
        "{list}"
    );
    assert!(rows.iter().all(|row| row["home"] == HOME), "{list}");
    let row = |name: &str| rows.iter().find(|r| r["domain"] == name).unwrap();
    assert_eq!(
        *row("offered"),
        json!({
            "domain": "offered", "home": HOME, "step": "none", "refusal": null,
            "number": null, "url": null, "last_error": null, "next_try": null,
            "can_cancel": false,
        })
    );
    assert!(row("broken")["refusal"].is_string(), "{list}");
    assert_eq!(row("broken")["step"], "none", "{list}");
    assert_eq!(row("bad-record")["step"], Value::Null, "{list}");
    assert!(row("bad-record")["last_error"].is_string(), "{list}");
    assert_eq!(row("restores")["step"], "restoring", "{list}");
    assert_eq!(row("waits")["step"], "waiting_merge", "{list}");
    assert_eq!(row("waits")["number"], 7, "{list}");
    assert_eq!(row("waits")["url"], "https://github.test/7", "{list}");
}

/// The schema `schema` names the fields of `answer`, no more and no less.
pub(super) fn assert_named(schema: &str, answer: &Value) {
    let doc = serde_json::to_value(crystalline_service::rest::openapi_document()).unwrap();
    let mut named: Vec<&String> = doc["components"]["schemas"][schema]["properties"]
        .as_object()
        .unwrap_or_else(|| panic!("no schema {schema}"))
        .keys()
        .collect();
    named.sort();
    let mut given: Vec<&String> = answer.as_object().unwrap().keys().collect();
    given.sort();
    assert_eq!(named, given, "{schema}");
}

/// The answers pass through as the engine gives them, and the schemas name
/// their fields for the generated client.
#[tokio::test]
async fn the_api_document_names_every_field_of_the_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let preview = b.eng.reflection_takeover_preview("eng").await.unwrap();
    assert_named("ReflectionTakeover", &preview);
    let list = b.eng.reflection_takeovers().await.unwrap();
    assert_named("ReflectionTakeovers", &list);
    assert_named("ReflectionTakeoverRow", &list["domains"][0]);
}
