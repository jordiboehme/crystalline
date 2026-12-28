//! The move of the evolve home over the JSON API: who may, what a start
//! answers and when, the refusals, and the list over all domains.

use crystalline_service::rest::openapi_document;
use reqwest::Method;

use super::evolve_home::{assert_moved, connected, forge_off, move_file, move_record};
use super::rest::{asked, assert_named, detail, serve, settled};
use super::*;
use crate::rest::Session;

const MOVE: &str = "/api/v1/domains/eng/evolve-home/move";
const LIST: &str = "/api/v1/evolve-home/moves";

/// The body of a start whose admin saw `home`.
fn seen(home: &str) -> Option<Value> {
    Some(json!({ "home": home }))
}

#[tokio::test]
async fn a_start_answers_the_first_step_and_goes_on() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let b = connected(tmp.path(), &mock).await;
    let (_served, boss) = serve(&b, true).await;
    let (status, offered) = boss.get(MOVE).await;
    assert_eq!(status, 200, "{offered}");
    assert_eq!(offered["step"], "none", "{offered}");
    assert_eq!(offered["home"], HOME, "{offered}");
    assert_eq!(offered["refusal"], Value::Null, "{offered}");
    let (status, list) = boss.get(LIST).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(
        list,
        json!({"domains": [{
            "domain": "eng", "home": HOME, "step": "none", "refusal": null,
            "number": null, "url": null, "last_error": null, "next_try": null,
            "can_cancel": false,
        }]})
    );

    let (status, started) = boss.send(Method::POST, MOVE, seen(HOME)).await;
    assert_eq!(status, 200, "{started}");
    assert_eq!(started["step"], "changing_home", "{started}");
    assert_eq!(move_record(&b)["by"], "boss");
    assert_moved(&b, &settled(&boss, MOVE).await);
    let (_, list) = boss.get(LIST).await;
    assert_eq!(list, json!({"domains": []}), "the home is here now");
}

#[tokio::test]
async fn a_move_that_waits_for_its_merge_is_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let (_served, boss) = serve(&b, true).await;
    let (status, body) = boss.send(Method::DELETE, MOVE, None).await;
    assert_eq!(status, 409, "{body}");
    assert!(detail(&body).contains("nothing to cancel"), "{body}");

    boss.send(Method::POST, MOVE, seen(HOME)).await;
    let waiting = settled(&boss, MOVE).await;
    assert_eq!(waiting["step"], "waiting_merge", "{waiting}");
    let (_, list) = boss.get(LIST).await;
    let row = &list["domains"][0];
    assert_eq!(row["home"], HOME, "the old home: {list}");
    assert_eq!(row["number"], 1, "{list}");
    assert_eq!(row["url"], waiting["url"], "{list}");
    assert_eq!(row["can_cancel"], true, "{list}");
    let (status, body) = boss.send(Method::DELETE, MOVE, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["step"], "declined", "{body}");
    assert!(mock.calls().contains(&"close_proposal:1".to_string()));
}

/// The admin confirmed one home, and GitHub names another.
#[tokio::test]
async fn a_home_that_was_not_confirmed_is_a_409() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let b = connected(tmp.path(), &mock).await;
    let (_served, boss) = serve(&b, true).await;
    let main = mock.branch_commit("main");
    let (status, answer) = boss.send(Method::POST, MOVE, seen(THIRD)).await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(
        detail(&answer),
        format!(
            "MANIFEST.md on GitHub names {HOME} as the evolve home of 'eng' now; that is not what you confirmed, so nothing was started. Sync the domain, then look again"
        )
    );
    for body in [json!({}), json!({"home": null}), json!({"home": 7})] {
        let (status, answer) = boss.send(Method::POST, MOVE, Some(body.clone())).await;
        assert_eq!(status, 422, "{body}: {answer}");
    }
    assert!(!move_file(&b).exists());
    assert_eq!(mock.branch_commit("main"), main);
}

#[tokio::test]
async fn only_an_instance_admin_reaches_a_move() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let (served, boss) = serve(&b, true).await;
    let before = asked(&mock);
    let routes = [
        (Method::GET, MOVE, None),
        (Method::GET, LIST, None),
        (Method::POST, MOVE, seen(HOME)),
        (Method::DELETE, MOVE, None),
    ];
    // `keeper` manages the domain, `vera` reads it and `nora` may not see it.
    for name in ["keeper", "vera", "nora"] {
        let session = Session::login(served.addr, name).await;
        for (method, path, body) in &routes {
            let answer = session.send(method.clone(), path, body.clone()).await;
            assert_eq!(answer.0, 403, "{name}: {method} {path}: {}", answer.1);
            // A name nobody registered reads the same.
            let ghost = path.replace("/eng/", "/ghost/");
            let ghost = session.send(method.clone(), &ghost, body.clone()).await;
            assert_eq!(
                (ghost.0, detail(&ghost.1)),
                (403, detail(&answer.1)),
                "{name}: {method} {path}"
            );
        }
    }
    let nobody = reqwest::Client::builder().no_proxy().build().unwrap();
    for (method, path, body) in &routes {
        let mut request = nobody.request(method.clone(), format!("http://{}{path}", served.addr));
        if let Some(body) = body {
            request = request.json(body);
        }
        let status = request.send().await.unwrap().status();
        assert_eq!(status, 401, "{method} {path}");
    }
    let forged = Session::login(served.addr, "boss").await.without_csrf();
    for (method, path, body) in &routes {
        let (status, answer) = forged.send(method.clone(), path, body.clone()).await;
        let expected = if *method == Method::GET { 200 } else { 403 };
        assert_eq!(status, expected, "{method} {path}: {answer}");
    }
    for (method, path, body) in &routes {
        if path.contains("/eng/") {
            let nowhere = path.replace("/eng/", "/nowhere/");
            let (status, answer) = boss.send(method.clone(), &nowhere, body.clone()).await;
            assert_eq!(status, 404, "{method} {nowhere}: {answer}");
        }
    }
    assert_eq!(asked(&mock), before);
    assert!(!move_file(&b).exists());
}

#[tokio::test]
async fn a_read_only_instance_shows_the_list_and_starts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = read_only(connected(tmp.path(), &mock).await, &mock).await;
    let (_served, boss) = serve(&b, true).await;
    let before = asked(&mock);
    let (status, list) = boss.get(LIST).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["domains"][0]["home"], HOME, "{list}");
    let refusal = list["domains"][0]["refusal"].as_str().unwrap();
    assert!(refusal.contains("read-only"), "{list}");
    assert_eq!(boss.get(MOVE).await.0, 200);
    for (method, body) in [(Method::POST, seen(HOME)), (Method::DELETE, None)] {
        let (status, answer) = boss.send(method.clone(), MOVE, body).await;
        assert_eq!(status, 403, "{method}: {answer}");
        assert!(detail(&answer).contains("read-only"), "{answer}");
    }
    assert_eq!(asked(&mock), before);
    assert!(!move_file(&b).exists());
}

#[tokio::test]
async fn reading_asks_github_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let (_served, boss) = serve(&b, true).await;
    let read = async |step: Value| {
        let before = asked(&mock);
        let (status, body) = boss.get(MOVE).await;
        assert_eq!((status, &body["step"]), (200, &step), "{body}");
        let (status, list) = boss.get(LIST).await;
        assert_eq!(status, 200, "{list}");
        assert_eq!(list["domains"][0]["step"], step, "{list}");
        assert_eq!(asked(&mock), before, "at {step}");
        list
    };
    read(json!("none")).await;
    // On this task, so nothing of the start is still at work.
    let started = b
        .eng
        .start_evolve_home_move("eng", HOME, ShareActor::Owner, "owner");
    assert_eq!(started.await.unwrap()["step"], "waiting_merge");
    read(json!("waiting_merge")).await;
    // A record nobody can read has no step.
    std::fs::write(move_file(&b), "{ half").unwrap();
    let list = read(Value::Null).await;
    assert!(list["domains"][0]["last_error"].is_string(), "{list}");
}

/// The answers pass through as the engine gives them, and the schemas name
/// their fields for the generated client.
#[tokio::test]
async fn the_api_document_names_every_field_of_a_move() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let status = b.eng.evolve_home_move_status("eng").await.unwrap();
    assert_named("EvolveHomeMove", &status);
    let list = b.eng.evolve_home_moves().await.unwrap();
    assert_named("EvolveHomeMoves", &list);
    assert_named("EvolveHomeMoveRow", &list["domains"][0]);

    // Every field is always there, and the ones that can be null say so.
    let doc = serde_json::to_value(openapi_document()).unwrap();
    let schemas = &doc["components"]["schemas"];
    for (name, answer) in [
        ("EvolveHomeMove", &status),
        ("EvolveHomeMoveRow", &list["domains"][0]),
    ] {
        let schema = &schemas[name];
        for (field, value) in answer.as_object().unwrap() {
            let required = schema["required"].as_array().unwrap();
            assert!(required.contains(&json!(field)), "{name}.{field}");
            let nullable = schema["properties"][field].to_string().contains("\"null\"");
            assert!(nullable || !value.is_null(), "{name}.{field}");
        }
        let step = schema["properties"]["step"].to_string();
        assert!(step.contains("\"null\""), "{name}: {step}");
    }
    // A move always has a home in this test, so the loop does not see it.
    let home = schemas["EvolveHomeMove"]["properties"]["home"].to_string();
    assert!(home.contains("\"null\""), "EvolveHomeMove: {home}");
    assert_eq!(
        schemas["EvolveHomeStep"]["enum"],
        json!(["none", "changing_home", "waiting_merge", "done", "declined"])
    );
}
