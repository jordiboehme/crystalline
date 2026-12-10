//! Dismissing an unreflected folder (0.38.1): an agent that judged a
//! folder's engrams to need no page dismisses its `unreflected` item once,
//! and the queue leaves it out until the folder's set of engrams changes.
//! Kept in the index only; `undismiss` takes it back.

use crystalline_service::params::{ReflectParams, WriteReflectionParams};
use crystalline_service::read_limit::within;
use crystalline_service::{EngineError, ReflectionCaller};
use serde_json::Value;

use crate::docs::{agent, person, reflecting};
use crate::fixture::{Fx, engram};
use crate::page_lifecycle::{curator_agent, unattended};

/// Write the engram `permalink` (its folder is the part before the first
/// slash) and sync, so the queue sees it.
async fn note(fx: &Fx, permalink: &str, body: &str) {
    let abs = fx.root.join(format!("{permalink}.md"));
    std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
    std::fs::write(&abs, engram(permalink, permalink, body)).unwrap();
    fx.engine.sync(None).await.unwrap();
}

async fn queue(fx: &Fx, who: &ReflectionCaller) -> Value {
    fx.engine
        .reflect(
            &ReflectParams {
                domains: vec!["eng".into()],
                limit: Some(50),
                ..Default::default()
            },
            who,
        )
        .await
        .unwrap()
}

/// The `unreflected` item of `folder`, if the queue holds one.
fn unreflected(q: &Value, folder: &str) -> Option<Value> {
    q["queue"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["what"] == "unreflected" && i["folder"] == folder)
        .cloned()
}

fn version_of(q: &Value, folder: &str) -> String {
    unreflected(q, folder).unwrap_or_else(|| panic!("no item for {folder}: {q}"))["version"]
        .as_str()
        .unwrap()
        .to_string()
}

fn dismiss(folder: &str, version: &str) -> WriteReflectionParams {
    WriteReflectionParams {
        domain: "eng".into(),
        action: Some("dismiss".into()),
        folder: Some(folder.into()),
        version: Some(version.into()),
        ..Default::default()
    }
}

fn undismiss(folder: &str) -> WriteReflectionParams {
    WriteReflectionParams {
        domain: "eng".into(),
        action: Some("undismiss".into()),
        folder: Some(folder.into()),
        ..Default::default()
    }
}

/// An unreflected item carries its version; a dismiss with it takes the
/// item out of the queue, the receipt names who and when, and the answer
/// lists the folder under `dismissed`. Another folder stays. A second
/// dismiss with the same version changes nothing.
#[tokio::test]
async fn a_dismissed_folder_leaves_the_queue_and_is_listed() {
    let fx = reflecting().await;
    note(&fx, "archive/old", "- [fact] an old note").await;
    let q = queue(&fx, &agent()).await;
    let version = version_of(&q, "archive");
    assert!(unreflected(&q, "runbooks").is_some(), "{q}");
    assert!(q.get("dismissed").is_none(), "no key while none: {q}");

    let receipt = fx
        .engine
        .write_reflection(&dismiss("archive", &version), &agent())
        .await
        .unwrap();
    assert_eq!(receipt["domain"], "eng", "{receipt}");
    assert_eq!(receipt["folder"], "archive", "{receipt}");
    assert_eq!(receipt["version"], version.as_str(), "{receipt}");
    assert_eq!(receipt["dismissed"], true, "{receipt}");
    assert_eq!(receipt["by"], "claude-code", "{receipt}");
    let at = receipt["at"].as_str().unwrap().to_string();

    let q = queue(&fx, &agent()).await;
    assert!(unreflected(&q, "archive").is_none(), "{q}");
    assert!(unreflected(&q, "runbooks").is_some(), "{q}");
    assert_eq!(
        q["dismissed"],
        serde_json::json!([{ "domain": "eng", "folder": "archive", "by": "claude-code", "at": at }]),
        "{q}"
    );

    let again = fx
        .engine
        .write_reflection(&dismiss("archive", &version), &agent())
        .await
        .unwrap();
    assert_eq!(again["unchanged"], true, "{again}");
    assert_eq!(
        again["at"],
        at.as_str(),
        "the first dismissal stands: {again}"
    );
}

/// A dismiss whose version is not the item's current one is refused (a
/// stale read: the folder changed since), and so is one for a folder with
/// no unreflected item and one without a folder or a version. Nothing is
/// dismissed.
#[tokio::test]
async fn a_dismiss_that_does_not_match_the_queue_is_refused() {
    let fx = reflecting().await;
    note(&fx, "archive/old", "- [fact] an old note").await;
    let q = queue(&fx, &agent()).await;
    let version = version_of(&q, "archive");

    let stale = fx
        .engine
        .write_reflection(&dismiss("archive", "not-the-version"), &agent())
        .await
        .unwrap_err();
    assert!(matches!(stale, EngineError::Conflict(_)), "{stale}");
    assert!(stale.to_string().contains("read the"), "{stale}");

    let none = fx
        .engine
        .write_reflection(&dismiss("nothing", &version), &agent())
        .await
        .unwrap_err();
    assert!(none.to_string().contains("nothing"), "{none}");

    let mut no_folder = dismiss("archive", &version);
    no_folder.folder = None;
    let e = fx
        .engine
        .write_reflection(&no_folder, &agent())
        .await
        .unwrap_err();
    assert!(matches!(e, EngineError::Invalid(_)), "{e}");
    let mut no_version = dismiss("archive", &version);
    no_version.version = None;
    let e = fx
        .engine
        .write_reflection(&no_version, &agent())
        .await
        .unwrap_err();
    assert!(matches!(e, EngineError::Invalid(_)), "{e}");

    let q = queue(&fx, &agent()).await;
    assert!(unreflected(&q, "archive").is_some(), "{q}");
}

/// The version is the folder's set of engrams: a new engram in a dismissed
/// folder brings its item back with a new version, and the folder leaves
/// `dismissed`. An edit of an engram already there does not.
#[tokio::test]
async fn a_new_engram_brings_a_dismissed_folder_back() {
    let fx = reflecting().await;
    note(&fx, "archive/old", "- [fact] an old note").await;
    let version = version_of(&queue(&fx, &agent()).await, "archive");
    fx.engine
        .write_reflection(&dismiss("archive", &version), &agent())
        .await
        .unwrap();

    note(&fx, "archive/old", "- [fact] an old note, edited").await;
    let q = queue(&fx, &agent()).await;
    assert!(
        unreflected(&q, "archive").is_none(),
        "an edit keeps it: {q}"
    );

    note(&fx, "archive/new", "- [fact] a new note").await;
    let q = queue(&fx, &agent()).await;
    let back = version_of(&q, "archive");
    assert_ne!(back, version, "{q}");
    assert!(q.get("dismissed").is_none(), "{q}");
}

/// `undismiss` brings the item back at once; a second one finds nothing to
/// take back.
#[tokio::test]
async fn undismiss_brings_the_folder_back() {
    let fx = reflecting().await;
    note(&fx, "archive/old", "- [fact] an old note").await;
    let version = version_of(&queue(&fx, &agent()).await, "archive");
    fx.engine
        .write_reflection(&dismiss("archive", &version), &agent())
        .await
        .unwrap();
    let receipt = fx
        .engine
        .write_reflection(&undismiss("archive"), &person())
        .await
        .unwrap();
    assert_eq!(receipt["folder"], "archive", "{receipt}");
    assert_eq!(receipt["dismissed"], false, "{receipt}");
    let q = queue(&fx, &agent()).await;
    assert_eq!(version_of(&q, "archive"), version, "{q}");
    assert!(q.get("dismissed").is_none(), "{q}");

    let e = fx
        .engine
        .write_reflection(&undismiss("archive"), &person())
        .await
        .unwrap_err();
    assert!(matches!(e, EngineError::NotFound(_)), "{e}");
}

/// The folder of root-level engrams is the empty name, and it is dismissed
/// like any other.
#[tokio::test]
async fn the_root_folder_is_dismissed_too() {
    let fx = reflecting().await;
    note(&fx, "loose", "- [fact] a root note").await;
    let version = version_of(&queue(&fx, &agent()).await, "");
    fx.engine
        .write_reflection(&dismiss("", &version), &agent())
        .await
        .unwrap();
    let q = queue(&fx, &agent()).await;
    assert!(unreflected(&q, "").is_none(), "{q}");
    assert_eq!(q["dismissed"][0]["folder"], "", "{q}");
}

/// An unattended run may dismiss (it is no pact text): an agent of the
/// loops and a session whose limit says it is unattended.
#[tokio::test]
async fn an_unattended_run_may_dismiss() {
    let fx = reflecting().await;
    note(&fx, "archive/old", "- [fact] an old note").await;
    note(&fx, "attic/old", "- [fact] an attic note").await;
    let q = queue(&fx, &agent()).await;
    let archive = version_of(&q, "archive");
    let attic = version_of(&q, "attic");
    within(
        Some(unattended()),
        fx.engine
            .write_reflection(&dismiss("archive", &archive), &person()),
    )
    .await
    .unwrap();
    let curator = curator_agent(&fx).await;
    fx.engine
        .write_reflection(&dismiss("attic", &attic), &curator)
        .await
        .unwrap();
    let q = queue(&fx, &agent()).await;
    assert!(unreflected(&q, "archive").is_none(), "{q}");
    assert!(unreflected(&q, "attic").is_none(), "{q}");
}

/// A caller who may edit the Reflection but not curate it (and sees no
/// engrams) may not dismiss, and the answer it reads lists no dismissed
/// folder: folders are engram information.
#[tokio::test]
async fn a_contributor_may_not_dismiss_and_sees_no_dismissed_folders() {
    let (fx, ann) = crate::rights::contributor_engine().await;
    std::fs::write(
        fx.root.join("MANIFEST.md"),
        crate::fixture::manifest("reflection: on\n"),
    )
    .unwrap();
    fx.engine.sync(None).await.unwrap();
    let owner = ReflectionCaller::owner();
    let version = version_of(&queue(&fx, &owner).await, "runbooks");
    let ann = ReflectionCaller::person(ann, "ann");
    let e = fx
        .engine
        .write_reflection(&dismiss("runbooks", &version), &ann)
        .await
        .unwrap_err();
    assert!(matches!(e, EngineError::Forbidden(_)), "{e}");

    fx.engine
        .write_reflection(&dismiss("runbooks", &version), &owner)
        .await
        .unwrap();
    assert!(queue(&fx, &owner).await.get("dismissed").is_some());
    let seen = queue(&fx, &ann).await;
    assert!(seen.get("dismissed").is_none(), "{seen}");
}
