//! A home instance that connects a domain again, or becomes its home later,
//! with an empty Reflection folder takes the Reflection back from its
//! backup branch, and no Reflection work runs on the domain until that has
//! finished.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crystalline_core::config::{GitHubConfig, GlobalConfig, ServiceConfig};
use crystalline_index::TursoStore;
use crystalline_remote::reflections_backup::{BACKUP_BRANCH, BackupOutcome};
use crystalline_service::Engine;
use crystalline_service::engine::{REFUSED_RESTORING, ReflectionSearch};
use crystalline_service::params::{DiscussParams, ReflectParams};
use crystalline_service::reflection_backup::BackupCause;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::docs::{agent, person, write};
use crate::fixture::{engram, manifest};
use crate::support::MockProvider;

const REPO: &str = "acme/kb";
const HOME: &str = "https://kb.example.com";
const OTHER: &str = "https://other.example.com";

const OVERVIEW: &str =
    "# Overview\n\nFor people.\n\n## Night\n\nDeploys run at night, when the harbour is quiet.\n";
/// A page with a section id, so it reads as the Reflection's own.
const OWN: &str = "# Own\n\nMine.\n\n## Part\n<!-- r:aaaa1111 -->\n\nText.\n";
const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\nnot really a picture";

/// The tracked branch: a MANIFEST that switches the Reflection on with
/// `home` as its home, and one engram.
fn main_tree(home: &str) -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([
        (
            "MANIFEST.md".to_string(),
            manifest(&format!("reflection: on\nreflection_home: {home}\n")).into_bytes(),
        ),
        (
            "runbooks/deploy.md".to_string(),
            engram("Deploy", "runbooks/deploy", "- [fact] deploys run at night").into_bytes(),
        ),
    ])
}

/// A forge whose `main` holds [`main_tree`] for `home`.
fn forge(home: &str) -> Arc<MockProvider> {
    let mock = Arc::new(MockProvider::new());
    let head = mock.add_commit(main_tree(home));
    mock.set_branch("main", &head);
    mock
}

/// One instance: its config file, its domains root and its origin state
/// all under `dir`, `public_url` as its address.
struct Instance {
    eng: Arc<Engine>,
    dir: PathBuf,
}

async fn instance(dir: &Path, mock: Arc<MockProvider>, public_url: &str) -> Instance {
    let config_path = dir.join("config.yaml");
    let cfg = if config_path.exists() {
        crystalline_core::config::load_yaml(&config_path).unwrap()
    } else {
        GlobalConfig {
            github: Some(GitHubConfig {
                enabled: Some(true),
                ..GitHubConfig::default()
            }),
            service: Some(ServiceConfig {
                public_url: Some(public_url.into()),
                ..Default::default()
            }),
            domains_root: Some(dir.join("domains")),
            ..GlobalConfig::default()
        }
    };
    let store = TursoStore::open_in_memory().await.unwrap();
    let eng = Engine::new(Arc::new(Mutex::new(store)), cfg, None, Some(config_path))
        .with_origin_provider(mock)
        .with_origins_dir(dir.join("origins"))
        .with_state_dir(dir.to_path_buf());
    eng.sync(None).await.unwrap();
    Instance {
        eng: Arc::new(eng),
        dir: dir.to_path_buf(),
    }
}

impl Instance {
    fn root(&self) -> PathBuf {
        self.dir.join("domains").join("eng")
    }

    fn state_dir(&self) -> PathBuf {
        self.dir.join("origins").join("eng")
    }

    async fn connect(&self) -> Value {
        self.eng
            .origin_add(REPO, Some("eng"), None, None, None, None)
            .await
            .unwrap()
    }

    async fn state(&self) -> String {
        self.eng.reflection_status("eng", &person()).await.unwrap()["state"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// One backup pass with the domain marked, as the daemon runs it.
    async fn back_up(&self) -> Vec<(String, Result<BackupOutcome, String>)> {
        self.eng.mark_reflection_dirty("eng", BackupCause::Settled);
        self.eng
            .reflection_backup_tick(Instant::now() + Duration::from_secs(120))
            .await
    }
}

/// The first home: connects, writes a page, a thread, a file and the pact,
/// and backs them up. Answers the backup branch's head.
async fn first_home(tmp: &Path, mock: &Arc<MockProvider>) -> String {
    let a = instance(&tmp.join("a"), mock.clone(), HOME).await;
    let added = a.connect().await;
    assert_eq!(
        added["reflection_restore"]["state"], "nothing_to_restore",
        "no backup branch yet: {added}"
    );
    a.eng
        .write_reflection(&write("overview.md", OVERVIEW), &agent())
        .await
        .unwrap();
    let read = a
        .eng
        .read_reflection("eng", "overview.md", &person())
        .await
        .unwrap();
    let section = read["sections"][0]["id"]
        .as_str()
        .or_else(|| read["page"]["sections"][0]["id"].as_str())
        .map(str::to_string);
    a.eng
        .discuss(
            &DiscussParams {
                domain: "eng".into(),
                action: Some("open".into()),
                path: Some("overview.md".into()),
                section,
                text: Some("Still true in winter?".into()),
                ..Default::default()
            },
            &person(),
        )
        .await
        .unwrap();
    let folder = a.root().join("reflections");
    std::fs::create_dir_all(folder.join("assets")).unwrap();
    std::fs::write(folder.join("assets/flow.png"), PICTURE).unwrap();
    a.eng
        .write_reflection(
            &write(
                "PACT.md",
                "# How we write about eng\n\n## Pages\n\nShort pages.\n",
            ),
            &person(),
        )
        .await
        .unwrap();
    let done = a.back_up().await;
    assert!(
        matches!(done.as_slice(), [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{done:?}"
    );
    mock.branch_commit(BACKUP_BRANCH).expect("a backup branch")
}

/// The four files the first home backed up, below `reflections/`.
const BACKED_UP: [&str; 4] = [
    "PACT.md",
    "assets/flow.png",
    "overview.md",
    "overview.threads.md",
];

#[tokio::test]
async fn a_home_that_connects_again_gets_its_reflection_back() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let head = first_home(tmp.path(), &mock).await;

    let b = instance(&tmp.path().join("b"), mock.clone(), HOME).await;
    let added = b.connect().await;
    let restore = &added["reflection_restore"];
    assert_eq!(restore["state"], "restored", "{added}");
    assert_eq!(restore["commit"], head.as_str());
    assert_eq!(restore["files"], 4);
    assert_eq!(restore["skipped_large"], serde_json::json!([]));

    let folder = b.root().join("reflections");
    for inner in BACKED_UP {
        assert!(folder.join(inner).is_file(), "{inner} is restored");
    }
    assert_eq!(
        std::fs::read(folder.join("assets/flow.png")).unwrap(),
        PICTURE
    );
    assert!(
        !b.state_dir().join("reflections-restore.pending").exists(),
        "the marker is gone"
    );
    assert_eq!(b.state().await, "on");

    // Indexed: the page reads, and the search finds it.
    let read = b
        .eng
        .read_reflection("eng", "overview.md", &person())
        .await
        .unwrap();
    assert!(read.to_string().contains("harbour"), "{read}");
    let found = b
        .eng
        .search_reflection(
            "eng",
            &ReflectionSearch {
                query: "harbour",
                search_type: Some("text"),
                limit: 10,
                page: 1,
            },
            &person(),
        )
        .await
        .unwrap();
    assert!(found.to_string().contains("overview.md"), "{found}");

    // The next backup commits nothing: the state matches the branch.
    let calls_before = mock.calls().len();
    let again = b.back_up().await;
    assert!(
        matches!(again.as_slice(), [(_, Ok(BackupOutcome::NothingToBackUp))]),
        "{again:?}"
    );
    assert_eq!(
        mock.branch_commit(BACKUP_BRANCH).as_deref(),
        Some(head.as_str())
    );
    assert!(
        !mock.calls()[calls_before..]
            .iter()
            .any(|c| c.starts_with("create_commit")),
        "no commit: {:?}",
        &mock.calls()[calls_before..]
    );
}

#[tokio::test]
async fn an_instance_that_is_not_the_home_restores_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    first_home(tmp.path(), &mock).await;

    let b = instance(&tmp.path().join("b"), mock.clone(), OTHER).await;
    let added = b.connect().await;
    assert!(added.get("reflection_restore").is_none(), "{added}");
    assert!(!b.root().join("reflections/overview.md").exists());
    assert_eq!(b.state().await, "elsewhere");
    assert!(
        b.eng
            .reflection_restore_tick(Instant::now())
            .await
            .is_empty()
    );
    assert!(!b.root().join("reflections/overview.md").exists());
}

#[tokio::test]
async fn a_folder_that_holds_files_is_not_touched() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    first_home(tmp.path(), &mock).await;

    let b = instance(&tmp.path().join("b"), mock.clone(), HOME).await;
    let own = b.root().join("reflections/own.md");
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::write(&own, OWN).unwrap();
    let added = b.connect().await;
    assert_eq!(
        added["reflection_restore"]["state"], "skipped_not_empty",
        "{added}"
    );
    assert!(!b.root().join("reflections/overview.md").exists());
    assert_eq!(std::fs::read_to_string(&own).unwrap(), OWN);
    assert_eq!(b.state().await, "on");
}

#[tokio::test]
async fn without_a_backup_branch_there_is_nothing_to_restore_and_the_gate_opens() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let b = instance(&tmp.path().join("b"), mock.clone(), HOME).await;
    let added = b.connect().await;
    assert_eq!(
        added["reflection_restore"]["state"], "nothing_to_restore",
        "{added}"
    );
    assert_eq!(b.state().await, "on");
    b.eng
        .write_reflection(&write("a.md", OVERVIEW), &agent())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_pending_restore_holds_every_reflection_job_until_a_later_pass_finishes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let head = first_home(tmp.path(), &mock).await;
    mock.fail_tarball_of(&head, true);

    let b = instance(&tmp.path().join("b"), mock.clone(), HOME).await;
    let added = b.connect().await;
    assert_eq!(added["reflection_restore"]["state"], "pending", "{added}");
    assert!(b.state_dir().join("reflections-restore.pending").exists());

    // The state, the status and REST's `state` word say so.
    assert_eq!(b.state().await, "restoring");
    // A write is refused with a plain reason.
    let refused = b
        .eng
        .write_reflection(&write("new.md", OVERVIEW), &agent())
        .await
        .unwrap_err();
    assert_eq!(refused.to_string(), REFUSED_RESTORING);
    // A read too.
    assert!(
        b.eng
            .read_reflection("eng", "overview.md", &person())
            .await
            .is_err()
    );
    // The reflect queue leaves the domain out and says why.
    let queue = b
        .eng
        .reflect(&ReflectParams::default(), &person())
        .await
        .unwrap();
    assert_eq!(queue["scope"]["restoring"], serde_json::json!(["eng"]));
    assert_eq!(queue["scope"]["domains"], serde_json::json!([]));
    // A named run is refused.
    let named = b
        .eng
        .reflect(
            &ReflectParams {
                domains: vec!["eng".into()],
                ..Default::default()
            },
            &agent(),
        )
        .await
        .unwrap_err();
    assert_eq!(named.to_string(), REFUSED_RESTORING);
    // The scheduled loop and `crystalline reflect run` read the automation
    // status: nothing is due here, and the run is refused with the reason.
    let auto = b
        .eng
        .automation_status(
            crystalline_core::automation::Loop::Reflect,
            &["eng".to_string()],
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(auto["domains"][0]["due"], false, "{auto}");
    assert!(
        b.eng
            .automation_lease_take(
                crystalline_core::automation::Loop::Reflect,
                "eng",
                "cli",
                &crystalline_service::Scope::Unrestricted,
            )
            .await
            .is_err(),
        "no reflect run takes the domain"
    );
    // `crystalline status` names the domain.
    let status = b.eng.status_report().await.unwrap();
    assert_eq!(
        status["reflection_restoring"],
        serde_json::json!(["eng"]),
        "{status}"
    );
    // The backup never pushes the empty folder over the branch.
    b.back_up().await;
    assert_eq!(
        mock.branch_commit(BACKUP_BRANCH).as_deref(),
        Some(head.as_str())
    );
    // The pass waits a minute after the connect's failed attempt, then
    // tries again, and waits twice as long after that failure.
    let now = Instant::now();
    assert!(
        b.eng.reflection_restore_tick(now).await.is_empty(),
        "it waits after the connect's attempt"
    );
    let failed = b
        .eng
        .reflection_restore_tick(now + Duration::from_secs(61))
        .await;
    assert!(matches!(failed.as_slice(), [(_, Err(_))]), "{failed:?}");
    assert!(
        b.eng
            .reflection_restore_tick(now + Duration::from_secs(121))
            .await
            .is_empty(),
        "and then waits two minutes"
    );
    assert_eq!(b.state().await, "restoring");

    mock.fail_tarball_of(&head, false);
    let done = b
        .eng
        .reflection_restore_tick(now + Duration::from_secs(3600))
        .await;
    assert!(matches!(done.as_slice(), [(_, Ok(_))]), "{done:?}");
    assert_eq!(b.state().await, "on");
    for inner in BACKED_UP {
        assert!(
            b.root().join("reflections").join(inner).is_file(),
            "{inner}"
        );
    }
    let again = b.back_up().await;
    assert!(
        matches!(again.as_slice(), [(_, Ok(BackupOutcome::NothingToBackUp))]),
        "{again:?}"
    );
}

#[tokio::test]
async fn a_restart_with_the_marker_on_disk_finishes_the_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let head = first_home(tmp.path(), &mock).await;
    mock.fail_tarball_of(&head, true);
    let b = instance(&tmp.path().join("b"), mock.clone(), HOME).await;
    assert_eq!(b.connect().await["reflection_restore"]["state"], "pending");
    // Half a folder, as a crash in the middle leaves it.
    let folder = b.root().join("reflections");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("PACT.md"), OWN).unwrap();
    drop(b);

    mock.fail_tarball_of(&head, false);
    let restarted = instance(&tmp.path().join("b"), mock.clone(), HOME).await;
    assert_eq!(restarted.state().await, "restoring", "the gate holds");
    let done = restarted.eng.reflection_restore_tick(Instant::now()).await;
    assert!(matches!(done.as_slice(), [(_, Ok(_))]), "{done:?}");
    assert_eq!(restarted.state().await, "on");
    for inner in BACKED_UP {
        assert!(folder.join(inner).is_file(), "{inner} is written");
    }
    assert_eq!(
        std::fs::read_to_string(folder.join("PACT.md")).unwrap(),
        OWN,
        "a file that is there is kept"
    );
}

#[tokio::test]
async fn an_instance_that_becomes_the_home_later_restores_too() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let head = first_home(tmp.path(), &mock).await;

    // The team moves the home to this instance's address afterwards.
    let b = instance(&tmp.path().join("b"), mock.clone(), OTHER).await;
    let added = b.connect().await;
    assert!(added.get("reflection_restore").is_none(), "{added}");
    assert_eq!(b.state().await, "elsewhere");

    let moved = mock.add_commit(main_tree(OTHER));
    mock.set_branch("main", &moved);
    b.eng
        .origin_update(Some("eng"), &crystalline_service::Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(b.state().await, "on");
    for inner in BACKED_UP {
        assert!(
            b.root().join("reflections").join(inner).is_file(),
            "{inner} is restored"
        );
    }
    let restore: Value = serde_json::from_slice(
        &std::fs::read(b.state_dir().join("reflections-restore.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(restore["state"], "restored");
    assert_eq!(restore["commit"], head.as_str());
}

#[tokio::test]
async fn switching_the_reflection_on_at_a_new_home_restores_it_over_the_starter_pact() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    first_home(tmp.path(), &mock).await;

    // The team switched the Reflection off; this instance connects and
    // switches it on again, which makes it the home.
    let off = BTreeMap::from([
        ("MANIFEST.md".to_string(), manifest("").into_bytes()),
        (
            "runbooks/deploy.md".to_string(),
            engram("Deploy", "runbooks/deploy", "- [fact] deploys run at night").into_bytes(),
        ),
    ]);
    let head = mock.add_commit(off);
    mock.set_branch("main", &head);
    let b = instance(&tmp.path().join("b"), mock.clone(), HOME).await;
    let added = b.connect().await;
    assert!(added.get("reflection_restore").is_none(), "{added}");
    b.eng
        .set_manifest_policies(
            "eng",
            &[("reflection".to_string(), "on".to_string())],
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(b.state().await, "on");
    let folder = b.root().join("reflections");
    for inner in BACKED_UP {
        assert!(folder.join(inner).is_file(), "{inner} is restored");
    }
    let pact = std::fs::read_to_string(folder.join("PACT.md")).unwrap();
    assert!(
        pact.contains("Short pages."),
        "the backed-up pact replaced the starter: {pact}"
    );
}
