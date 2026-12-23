//! The backup branch.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crystalline_core::config::{
    BackupSources, GitHubConfig, OriginConfig, ReflectionConfig, ServiceConfig,
};
use crystalline_remote::backup_message::editors_of;
use crystalline_remote::reflections_backup::{BACKUP_BRANCH, BackupOutcome};
use crystalline_service::engine::{ConfigureAction, DisplayNames};
use crystalline_service::reflection_backup::BackupCause;
use crystalline_service::{ReflectionCaller, Scope};

use crate::docs::{agent, write};
use crate::fixture::{Fx, engram, fixture_with, manifest};
use crate::support::MockProvider;

const HOME: &str = "https://kb.example.com";

/// How the fixture is set up.
struct Home {
    /// Whether `eng` is connected to `acme/kb`.
    origin: bool,
    /// The `reflection_home` the MANIFEST declares, if any.
    home: Option<&'static str>,
    /// Extra MANIFEST lines.
    extra: &'static str,
    /// Whether `github.enabled` is on.
    github: bool,
    /// Whether the mock is injected as the origin provider; without it the
    /// engine reads an empty token store in the temp dir.
    inject: bool,
}

const CONNECTED: Home = Home {
    origin: true,
    home: Some(HOME),
    extra: "",
    github: true,
    inject: true,
};

async fn home_with(mock: Arc<MockProvider>, home: Home) -> Fx {
    let home_line = home
        .home
        .map(|url| format!("reflection_home: {url}\n"))
        .unwrap_or_default();
    let fx = fixture_with(
        &[
            (
                "MANIFEST.md",
                &manifest(&format!("reflection: on\n{home_line}{}", home.extra)),
            ),
            (
                "runbooks/deploy.md",
                &engram("Deploy", "runbooks/deploy", "- [fact] deploys run at night"),
            ),
        ],
        |cfg, _base| {
            if home.origin {
                cfg.domains.get_mut("eng").unwrap().origin = Some(OriginConfig {
                    repo: "acme/kb".into(),
                    path: None,
                    branch: Some("main".into()),
                    poll_secs: None,
                });
            }
            cfg.service = Some(ServiceConfig {
                public_url: Some(HOME.into()),
                ..Default::default()
            });
            if home.github {
                cfg.github = Some(GitHubConfig {
                    enabled: Some(true),
                    ..Default::default()
                });
            }
        },
    )
    .await;
    let engine = Arc::try_unwrap(fx.engine).ok().expect("one handle");
    let engine = if home.inject {
        engine.with_origin_provider(mock)
    } else {
        engine.with_token_store_dir(fx.tmp.path().join("tokens"))
    };
    let engine = Arc::new(engine);
    if home.origin && home.github && home.inject && home.home.is_some() {
        settle_restores(&engine).await;
    }
    Fx { engine, ..fx }
}

pub(crate) async fn home(mock: Arc<MockProvider>) -> Fx {
    home_with(mock, CONNECTED).await
}

pub(crate) fn main_commit(mock: &MockProvider) {
    let files = BTreeMap::from([("runbooks/deploy.md".to_string(), b"engram".to_vec())]);
    let head = mock.add_commit(files);
    mock.set_branch("main", &head);
}

#[tokio::test]
async fn a_settled_change_is_committed_once_to_the_backup_branch() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n\n## One\n\nText.\n"), &agent())
        .await
        .unwrap();
    let results = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert_eq!(results.len(), 1, "{results:?}");
    let head = mock
        .branch_commit(BACKUP_BRANCH)
        .expect("the branch was created");
    assert!(
        mock.commit_paths(&head)
            .contains(&"reflections/a.md".to_string())
    );
    assert!(
        mock.commit_parents(&head).unwrap().is_empty(),
        "the first backup has no parent"
    );
    let calls = mock.calls().len();
    assert!(
        fx.engine
            .reflection_backup_tick(Instant::now())
            .await
            .is_empty(),
        "nothing marked, nothing done"
    );
    assert_eq!(mock.calls().len(), calls, "no forge call either");
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    let again = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(
        matches!(again[0].1, Ok(BackupOutcome::NothingToBackUp)),
        "{again:?}"
    );
    assert_eq!(
        mock.branch_commit(BACKUP_BRANCH).unwrap(),
        head,
        "no empty commit"
    );
}

#[tokio::test]
async fn the_backup_branch_never_receives_an_engram() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    fx.engine
        .write_reflection(&write("b.md", "# B\n"), &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    let paths = mock.commit_paths(&head);
    assert!(
        paths.iter().all(|p| p.starts_with("reflections/")),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"reflections/a.md".to_string())
            && paths.contains(&"reflections/b.md".to_string())
    );
    assert_eq!(
        mock.commit_parents(&head).unwrap().len(),
        1,
        "the second backup builds on the first"
    );
}

#[tokio::test]
async fn an_edit_waits_for_sixty_idle_seconds() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    std::fs::create_dir_all(fx.root.join("reflections")).unwrap();
    std::fs::write(fx.root.join("reflections/typed.md"), "# Typed in a room\n").unwrap();
    let t0 = Instant::now();
    fx.engine.mark_reflection_dirty("eng", BackupCause::Edit);
    assert!(
        fx.engine
            .reflection_backup_tick(t0 + Duration::from_secs(30))
            .await
            .is_empty()
    );
    assert_eq!(
        fx.engine
            .reflection_backup_tick(t0 + Duration::from_secs(61))
            .await
            .len(),
        1
    );
    assert!(mock.branch_commit(BACKUP_BRANCH).is_some());
}

#[tokio::test]
async fn a_file_dropped_by_hand_is_backed_up() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    std::fs::create_dir_all(fx.root.join("reflections")).unwrap();
    std::fs::write(
        fx.root.join("reflections/hand.md"),
        "# By hand\n\n## Part\n<!-- r:bbbb2222 -->\n\nText.\n",
    )
    .unwrap();
    let t0 = Instant::now();
    fx.engine
        .sync_paths("eng", vec!["reflections/hand.md".into()])
        .await
        .unwrap();
    assert!(
        fx.engine.reflection_backup_tick(t0).await.is_empty(),
        "an edit found by the watcher waits like a room's"
    );
    let done = fx
        .engine
        .reflection_backup_tick(t0 + Duration::from_secs(61))
        .await;
    assert_eq!(done.len(), 1, "{done:?}");
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    assert!(
        mock.commit_paths(&head)
            .contains(&"reflections/hand.md".to_string())
    );
}

#[tokio::test]
async fn an_offline_forge_keeps_the_change_marked_and_the_next_tick_commits_it_once() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    mock.set_offline_writes(true);
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &agent())
        .await
        .unwrap();
    let t0 = Instant::now();
    let failed = fx.engine.reflection_backup_tick(t0).await;
    assert!(failed[0].1.is_err(), "{failed:?}");
    assert!(mock.branch_commit(BACKUP_BRANCH).is_none());
    mock.set_offline_writes(false);
    assert!(
        fx.engine
            .reflection_backup_tick(t0 + Duration::from_secs(10))
            .await
            .is_empty(),
        "waits before retrying"
    );
    let retried = fx
        .engine
        .reflection_backup_tick(t0 + Duration::from_secs(61))
        .await;
    assert!(retried[0].1.is_ok(), "{retried:?}");
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    assert!(
        mock.commit_paths(&head)
            .contains(&"reflections/a.md".to_string()),
        "nothing was lost"
    );
    assert!(
        fx.engine
            .reflection_backup_tick(t0 + Duration::from_secs(200))
            .await
            .is_empty(),
        "and it is committed once"
    );
}

/// A backup that fails writes one WARN naming the domain and the cause,
/// stays at DEBUG on the retries, and writes one INFO when it lands.
#[tokio::test]
async fn a_failing_backup_warns_once_and_recovers_at_info() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    mock.set_offline_writes(true);
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &agent())
        .await
        .unwrap();
    let (logs, _guard) = crate::support::capture_logs();
    let warns = || -> Vec<String> {
        logs.lines()
            .into_iter()
            .filter(|l| l.starts_with("WARN") && l.contains("reflection backup"))
            .collect()
    };
    let t0 = Instant::now();
    assert!(fx.engine.reflection_backup_tick(t0).await[0].1.is_err());
    assert!(
        fx.engine
            .reflection_backup_tick(t0 + Duration::from_secs(61))
            .await[0]
            .1
            .is_err()
    );
    let lines = warns();
    assert_eq!(lines.len(), 1, "{:?}", logs.lines());
    assert!(lines[0].contains("reflection backup failing"), "{lines:?}");
    assert!(lines[0].contains("key=\"eng\""), "{lines:?}");

    mock.set_offline_writes(false);
    assert!(
        fx.engine
            .reflection_backup_tick(t0 + Duration::from_secs(600))
            .await[0]
            .1
            .is_ok()
    );
    assert_eq!(warns().len(), 1, "{:?}", logs.lines());
    assert!(
        logs.lines()
            .iter()
            .any(|l| l.starts_with("INFO") && l.contains("reflection backup recovered")),
        "{:?}",
        logs.lines()
    );
}

/// A local Reflection (no origin, no home) is never backed up, with GitHub
/// collaboration on and a forge at hand.
#[tokio::test]
async fn a_local_reflection_has_no_backup() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with(
        mock.clone(),
        Home {
            origin: false,
            home: None,
            ..CONNECTED
        },
    )
    .await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &agent())
        .await
        .unwrap();
    assert!(
        fx.engine
            .reflection_backup_tick(Instant::now())
            .await
            .is_empty(),
        "no origin, no backup"
    );
    assert!(
        mock.calls().is_empty(),
        "and no forge call: {:?}",
        mock.calls()
    );
}

/// Only the home instance backs up: a domain connected to a repository
/// whose Reflection lives on another instance makes no forge call here.
#[tokio::test]
async fn a_reflection_homed_elsewhere_is_not_backed_up() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home_with(
        mock.clone(),
        Home {
            home: Some("https://other.example.com"),
            ..CONNECTED
        },
    )
    .await;
    std::fs::create_dir_all(fx.root.join("reflections")).unwrap();
    std::fs::write(fx.root.join("reflections/a.md"), "# A\n").unwrap();
    let calls = mock.calls().len();
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    assert!(
        fx.engine
            .reflection_backup_tick(Instant::now())
            .await
            .is_empty()
    );
    assert_eq!(mock.calls().len(), calls, "no forge call");
    assert!(mock.branch_commit(BACKUP_BRANCH).is_none());
}

/// With GitHub collaboration off nothing goes out and the marks wait: the
/// first tick after it is switched on commits what was marked before.
#[tokio::test]
async fn with_github_off_the_backup_waits_until_it_is_on() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home_with(
        mock.clone(),
        Home {
            github: false,
            ..CONNECTED
        },
    )
    .await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &agent())
        .await
        .unwrap();
    let calls = mock.calls().len();
    assert!(
        fx.engine
            .reflection_backup_tick(Instant::now())
            .await
            .is_empty()
    );
    assert_eq!(mock.calls().len(), calls, "no forge call while it is off");
    fx.engine
        .configure(&ConfigureAction::Set {
            key: "github.enabled".into(),
            value: "true".into(),
        })
        .await
        .unwrap();
    let done = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(
        matches!(done[..], [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{done:?}"
    );
}

/// Without a GitHub connection the backup waits quietly, like the origin
/// poller: no failed attempt, no forge call, the mark kept.
#[tokio::test]
async fn without_a_github_connection_the_backup_waits_quietly() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with(
        mock.clone(),
        Home {
            inject: false,
            ..CONNECTED
        },
    )
    .await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &agent())
        .await
        .unwrap();
    let t0 = Instant::now();
    assert!(fx.engine.reflection_backup_tick(t0).await.is_empty());
    assert!(
        fx.engine
            .reflection_backup_tick(t0 + Duration::from_secs(3600))
            .await
            .is_empty()
    );
}

/// A rate limit starts the pause the origin poller shares (GitHub limits
/// the token, not the repository): the backup asks nothing until it ends.
#[tokio::test]
async fn a_rate_limit_pauses_the_backup() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    mock.rate_limit_branch_ref(Some(
        crystalline_core::time::now() + crystalline_core::time::hours(1),
    ));
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &agent())
        .await
        .unwrap();
    let t0 = Instant::now();
    let limited = fx.engine.reflection_backup_tick(t0).await;
    assert!(limited[0].1.is_err(), "{limited:?}");
    mock.rate_limit_branch_ref(None);
    let calls = mock.calls().len();
    assert!(
        fx.engine
            .reflection_backup_tick(t0 + Duration::from_secs(600))
            .await
            .is_empty(),
        "paused"
    );
    assert_eq!(mock.calls().len(), calls, "no forge call during the pause");
    assert!(mock.branch_commit(BACKUP_BRANCH).is_none());
}

/// The state file of `eng`'s backup.
fn state_file(fx: &Fx) -> std::path::PathBuf {
    fx.tmp.path().join("origins/eng/reflections-backup.json")
}

/// A crash between the branch move and the state save: the next backup
/// sees a head it did not write and rewrites every file on it, but sends
/// no delete for a path that head no longer holds.
#[tokio::test]
async fn a_crash_before_the_state_save_sends_no_delete_of_nothing() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    mock.refuse_deletes_of_nothing();
    let fx = home(mock.clone()).await;
    for page in ["a.md", "b.md"] {
        fx.engine
            .write_reflection(&write(page, "# Page\n"), &agent())
            .await
            .unwrap();
    }
    assert!(
        fx.engine.reflection_backup_tick(Instant::now()).await[0]
            .1
            .is_ok()
    );
    let before = std::fs::read(state_file(&fx)).unwrap();
    fx.engine
        .write_reflection(
            &crystalline_service::params::WriteReflectionParams {
                action: Some("delete".into()),
                ..write("b.md", "")
            },
            &agent(),
        )
        .await
        .unwrap();
    assert!(
        fx.engine.reflection_backup_tick(Instant::now()).await[0]
            .1
            .is_ok()
    );
    // The crash: the branch moved, the state still names the commit before.
    std::fs::write(state_file(&fx), before).unwrap();
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    let after = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(after[0].1.is_ok(), "{after:?}");
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    let paths = mock.commit_paths(&head);
    assert!(paths.contains(&"reflections/a.md".to_string()), "{paths:?}");
    assert!(
        !paths.contains(&"reflections/b.md".to_string()),
        "{paths:?}"
    );
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    assert!(
        matches!(
            fx.engine.reflection_backup_tick(Instant::now()).await[0].1,
            Ok(BackupOutcome::NothingToBackUp)
        ),
        "and the state caught up"
    );
}

/// Two domains of one repository (two subpaths) share the backup branch.
/// A head the other domain moved does not make a domain upload every file
/// again: only what changed in its own Reflection goes out.
#[tokio::test]
async fn two_subpaths_on_one_branch_upload_only_their_own_changes() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = fixture_with(
        &[(
            "MANIFEST.md",
            &manifest(&format!("reflection: on\nreflection_home: {HOME}\n")),
        )],
        |cfg, base| {
            let ops = base.join("ops");
            std::fs::create_dir_all(&ops).unwrap();
            std::fs::write(
                ops.join("MANIFEST.md"),
                manifest(&format!("reflection: on\nreflection_home: {HOME}\n"))
                    .replace("title: eng", "title: ops"),
            )
            .unwrap();
            cfg.domains.insert(
                "ops".into(),
                crystalline_core::config::DomainEntry::file(ops),
            );
            for (name, path) in [("eng", "eng"), ("ops", "ops")] {
                cfg.domains.get_mut(name).unwrap().origin = Some(OriginConfig {
                    repo: "acme/kb".into(),
                    path: Some(path.into()),
                    branch: Some("main".into()),
                    poll_secs: None,
                });
            }
            cfg.service = Some(ServiceConfig {
                public_url: Some(HOME.into()),
                ..Default::default()
            });
            cfg.github = Some(GitHubConfig {
                enabled: Some(true),
                ..Default::default()
            });
        },
    )
    .await;
    let engine = Arc::try_unwrap(fx.engine).ok().expect("one handle");
    let fx = Fx {
        engine: Arc::new(engine.with_origin_provider(mock.clone())),
        ..fx
    };
    settle_restores(&fx.engine).await;
    let in_domain = |domain: &str, page: &str, text: &str| {
        let mut p = write(page, text);
        p.domain = domain.into();
        p
    };
    for domain in ["eng", "ops"] {
        for page in ["one.md", "two.md", "three.md"] {
            fx.engine
                .write_reflection(&in_domain(domain, page, "# Page\n"), &agent())
                .await
                .unwrap();
        }
    }
    let first = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert_eq!(first.len(), 2, "{first:?}");
    assert!(first.iter().all(|(_, r)| r.is_ok()), "{first:?}");
    // Every file a tree write put content at, inline text and blobs alike.
    let sent = |mock: &MockProvider| mock.sent_files().len();
    // `ops` moved the branch after `eng`'s backup; `eng` changes one page.
    // Its baseline moves too, but baselines stay on this disk.
    let before = sent(&mock);
    fx.engine
        .write_reflection(&in_domain("eng", "one.md", "# Changed\n"), &agent())
        .await
        .unwrap();
    let again = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(
        matches!(
            again[..],
            [(_, Ok(BackupOutcome::Committed { files: 1, .. }))]
        ),
        "{again:?}"
    );
    assert_eq!(sent(&mock), before + 1, "the changed page alone");
    // And `ops`, whose head `eng` just moved, has nothing to send.
    fx.engine.mark_reflection_dirty("ops", BackupCause::Settled);
    let ops = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(
        matches!(ops[..], [(_, Ok(BackupOutcome::NothingToBackUp))]),
        "{ops:?}"
    );
    assert_eq!(sent(&mock), before + 1, "no upload for ops");
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    let paths = mock.commit_paths(&head);
    assert!(
        paths.contains(&"eng/reflections/one.md".to_string()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"ops/reflections/one.md".to_string()),
        "{paths:?}"
    );
}

/// A home with no repository has nowhere its Reflection may go: the tick
/// drops the mark and asks the forge nothing.
#[tokio::test]
async fn a_home_without_an_origin_makes_no_forge_call() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with(
        mock.clone(),
        Home {
            origin: false,
            ..CONNECTED
        },
    )
    .await;
    std::fs::create_dir_all(fx.root.join("reflections")).unwrap();
    std::fs::write(fx.root.join("reflections/a.md"), "# A\n").unwrap();
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    assert!(
        fx.engine
            .reflection_backup_tick(Instant::now())
            .await
            .is_empty()
    );
    assert!(mock.calls().is_empty(), "{:?}", mock.calls());
}

#[tokio::test]
async fn a_read_only_domain_is_not_backed_up() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home_with(
        mock.clone(),
        Home {
            extra: "read_only: on\n",
            ..CONNECTED
        },
    )
    .await;
    std::fs::create_dir_all(fx.root.join("reflections")).unwrap();
    std::fs::write(fx.root.join("reflections/a.md"), "# A\n").unwrap();
    let calls = mock.calls().len();
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    assert!(
        fx.engine
            .reflection_backup_tick(Instant::now())
            .await
            .is_empty()
    );
    assert_eq!(mock.calls().len(), calls, "no forge call");
    assert!(mock.branch_commit(BACKUP_BRANCH).is_none());
}

/// The same on a branch that already exists: the move of the branch fails,
/// and the retry still carries the change (the state is written only after
/// the branch moved).
#[tokio::test]
async fn a_failed_move_of_the_branch_loses_nothing() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &agent())
        .await
        .unwrap();
    let t0 = Instant::now();
    assert!(fx.engine.reflection_backup_tick(t0).await[0].1.is_ok());
    let first = mock.branch_commit(BACKUP_BRANCH).unwrap();
    mock.set_offline_writes(true);
    fx.engine
        .write_reflection(&write("b.md", "# B\n"), &agent())
        .await
        .unwrap();
    let t1 = Instant::now();
    let failed = fx.engine.reflection_backup_tick(t1).await;
    assert!(failed[0].1.is_err(), "{failed:?}");
    assert_eq!(mock.branch_commit(BACKUP_BRANCH).unwrap(), first);
    mock.set_offline_writes(false);
    let retried = fx
        .engine
        .reflection_backup_tick(t1 + Duration::from_secs(61))
        .await;
    assert!(
        matches!(retried[0].1, Ok(BackupOutcome::Committed { .. })),
        "{retried:?}"
    );
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    assert!(
        mock.commit_paths(&head)
            .contains(&"reflections/b.md".to_string()),
        "nothing was lost"
    );
    assert_eq!(mock.commit_parents(&head).unwrap(), vec![first]);
    assert!(
        fx.engine
            .reflection_backup_tick(t1 + Duration::from_secs(200))
            .await
            .is_empty(),
        "and it is committed once"
    );
}

/// A backup still pending when its domain is renamed goes along under the
/// new name, with the backup state that moved with the domain.
#[tokio::test]
async fn a_pending_backup_follows_a_domain_rename() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &agent())
        .await
        .unwrap();
    fx.engine
        .rename_domain(
            "eng",
            "platform",
            false,
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    let done = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(
        matches!(&done[..], [(name, Ok(BackupOutcome::Committed { .. }))] if name == "platform"),
        "{done:?}"
    );
}

/// The daemon's start marks every Reflection once, so a change the marks
/// lost in a restart is backed up without waiting for the next one.
#[tokio::test]
async fn the_start_marks_every_reflection_once() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    std::fs::create_dir_all(fx.root.join("reflections")).unwrap();
    std::fs::write(fx.root.join("reflections/before.md"), "# Before\n").unwrap();
    assert!(
        fx.engine
            .reflection_backup_tick(Instant::now())
            .await
            .is_empty(),
        "nothing marked yet"
    );
    fx.engine.mark_every_reflection_for_backup();
    let done = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(
        matches!(done[..], [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{done:?}"
    );
}

/// An upload, a move and a removal of a Reflection's file are settled
/// changes: each reaches the backup branch byte for byte, and the old path
/// leaves it.
#[tokio::test]
async fn the_backup_branch_carries_the_reflection_files_byte_for_byte() {
    // A file change marks the backup and never the evolve sweep's state
    // file; held so a regression that writes it stays out of the
    // developer's state directory.
    let _state = crate::support::ScratchStateDir::acquire();
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    let png = crate::assets::PNG;
    fx.engine
        .reflection_asset_write("eng", "assets/diagrams/flow.png", png.to_vec(), &agent())
        .await
        .unwrap();
    let results = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert_eq!(
        results.len(),
        1,
        "an upload is a settled change: {results:?}"
    );
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    assert_eq!(
        mock.commit_file(&head, "reflections/assets/diagrams/flow.png")
            .as_deref(),
        Some(png)
    );
    fx.engine
        .move_reflection_asset(
            "eng",
            "assets/diagrams/flow.png",
            "assets/flow.png",
            &agent(),
        )
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let paths = mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(
        paths.contains(&"reflections/assets/flow.png".to_string()),
        "{paths:?}"
    );
    assert!(
        !paths.contains(&"reflections/assets/diagrams/flow.png".to_string()),
        "{paths:?}"
    );
    fx.engine
        .reflection_asset_delete("eng", "assets/flow.png", &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let paths = mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(
        !paths.iter().any(|p| p.starts_with("reflections/assets/")),
        "{paths:?}"
    );
}

/// [`home`] beside a shared `harbor` with one engram, keeper as an
/// account, and the resolver installed. With `harbor_on_github`, `harbor`
/// is connected to its own repository too.
pub(crate) async fn home_beside_harbor(
    mock: Arc<MockProvider>,
    harbor_on_github: bool,
) -> (Fx, Arc<crystalline_service::rest::AuthStore>) {
    home_beside_harbor_with(mock, harbor_on_github, None).await
}

/// [`home_beside_harbor`] with `reflection.backup_sources` set to `sources`
/// (`None`: the default, `full`).
async fn home_beside_harbor_with(
    mock: Arc<MockProvider>,
    harbor_on_github: bool,
    sources: Option<BackupSources>,
) -> (Fx, Arc<crystalline_service::rest::AuthStore>) {
    let fx = fixture_with(
        &[
            (
                "MANIFEST.md",
                &manifest(&format!("reflection: on\nreflection_home: {HOME}\n")),
            ),
            (
                "runbooks/deploy.md",
                &engram("Deploy", "runbooks/deploy", "- [fact] deploys run at night"),
            ),
        ],
        |cfg, base| {
            cfg.domains.get_mut("eng").unwrap().origin = Some(OriginConfig {
                repo: "acme/kb".into(),
                path: None,
                branch: Some("main".into()),
                poll_secs: None,
            });
            cfg.service = Some(ServiceConfig {
                public_url: Some(HOME.into()),
                ..Default::default()
            });
            cfg.github = Some(GitHubConfig {
                enabled: Some(true),
                ..Default::default()
            });
            let root = base.join("harbor");
            std::fs::create_dir_all(root.join("team")).unwrap();
            std::fs::write(
                root.join("MANIFEST.md"),
                crystalline_core::manifest_template("harbor", "2026-01-01"),
            )
            .unwrap();
            std::fs::write(
                root.join("team/harbor-team.md"),
                engram("Harbor team", "team/harbor-team", "- [fact] five people"),
            )
            .unwrap();
            let mut entry = crystalline_core::config::DomainEntry::file(root);
            if harbor_on_github {
                entry.origin = Some(OriginConfig {
                    repo: "acme/harbor".into(),
                    path: None,
                    branch: Some("main".into()),
                    poll_secs: None,
                });
            }
            cfg.domains.insert("harbor".into(), entry);
            cfg.reflection = sources.map(|sources| ReflectionConfig {
                backup_sources: Some(sources),
                ..Default::default()
            });
        },
    )
    .await;
    let engine = Arc::try_unwrap(fx.engine).ok().expect("one handle");
    let engine = engine.with_origin_provider(mock);
    let auth = Arc::new(
        crystalline_service::rest::AuthStore::open(&fx.tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user(
        "keeper",
        "keeper",
        None,
        crystalline_service::rest::Role::Editor,
        "pw12345678",
    )
    .await
    .unwrap();
    engine.set_domain_access(Arc::new(crystalline_service::DomainAccess::new(
        auth.clone(),
    )));
    let engine = Arc::new(engine);
    settle_restores(&engine).await;
    (Fx { engine, ..fx }, auth)
}

/// Settle the restore question of every empty home as the daemon's restore
/// pass does (0.40.2), so a test starts from a Reflection that is open.
async fn settle_restores(engine: &crystalline_service::Engine) {
    let settled = engine
        .reflection_restore_tick(std::time::Instant::now())
        .await;
    assert!(
        settled.iter().all(|(_, outcome)| outcome.is_ok()),
        "{settled:?}"
    );
}

/// A page that cites a domain fewer people may read than its own is held
/// back from the backup branch (with its baseline), and the branch head
/// loses the copy it had; the hold is said. Once a curator takes the source
/// out, the page goes to the branch again.
#[tokio::test]
async fn a_page_with_a_too_wide_source_is_held_back_until_it_is_settled() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    let page = "# Wide\n\nFor people.\n\n## Team\n\nFive people.\n";
    let mut wide = write("wide.md", page);
    wide.sources = BTreeMap::from([(
        "Team".to_string(),
        vec!["crystalline://harbor/team/harbor-team".to_string()],
    )]);
    fx.engine.write_reflection(&wide, &agent()).await.unwrap();
    fx.engine
        .write_reflection(&write("a.md", "# A\n\n## One\n\nText.\n"), &agent())
        .await
        .unwrap();
    let head_paths = || mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(head_paths().contains(&"reflections/wide.md".to_string()));
    assert!(fx.engine.reflection_backup_held_back("eng").is_empty());

    // harbor narrows: the next backup leaves the page and its baseline out.
    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    let now = Instant::now();
    let held = fx.engine.reflection_backup_tick(now).await;
    assert_eq!(held.len(), 1, "{held:?}");
    let paths = head_paths();
    assert!(!paths.iter().any(|p| p.contains("wide.md")), "{paths:?}");
    assert!(paths.contains(&"reflections/a.md".to_string()), "{paths:?}");
    assert_eq!(
        fx.engine.reflection_backup_held_back("eng"),
        vec!["wide.md".to_string()]
    );
    // The hold is looked at again later without a new change.
    assert!(fx.engine.reflection_backup_tick(now).await.is_empty());
    assert_eq!(
        fx.engine
            .reflection_backup_tick(now + Duration::from_secs(3600))
            .await
            .len(),
        1
    );

    // Settled: the source and its text are out, and the page goes back.
    let mut settled = write("wide.md", "# Wide\n\nFor people.\n\n## Team\n\nA team.\n");
    settled.sources = BTreeMap::from([("Team".to_string(), vec!["runbooks/deploy".to_string()])]);
    fx.engine
        .write_reflection(&settled, &agent())
        .await
        .unwrap();
    let done = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(
        matches!(done[..], [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{done:?}"
    );
    assert!(head_paths().contains(&"reflections/wide.md".to_string()));
    assert!(fx.engine.reflection_backup_held_back("eng").is_empty());
}

/// The page of `eng` (connected to GitHub) whose `Team` section cites
/// harbor's engram.
pub(crate) fn citing_harbor(path: &str) -> crystalline_service::params::WriteReflectionParams {
    let mut p = write(path, "# Wide\n\nFor people.\n\n## Team\n\nFive people.\n");
    p.sources = BTreeMap::from([(
        "Team".to_string(),
        vec!["crystalline://harbor/team/harbor-team".to_string()],
    )]);
    p
}

/// Under `reflection.backup_sources: refuse` a page of a domain backed up
/// to a GitHub repository may not cite a domain that is not connected to
/// GitHub, even when the accounts allow it (both domains are shared here):
/// personal knowledge never reaches a repository.
#[tokio::test]
async fn a_github_page_cannot_cite_a_local_domain_under_refuse() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, _) = home_beside_harbor_with(mock, false, Some(BackupSources::Refuse)).await;
    let err = fx
        .engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("this source is in a domain that is not shared through GitHub, and this page is backed up to a GitHub repository"),
        "{err}"
    );
    assert!(!fx.root.join("reflections/wide.md").exists());
}

#[tokio::test]
async fn a_github_page_can_cite_another_github_domain() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, _) = home_beside_harbor(mock, true).await;
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
}

/// Under `reflection.backup_sources: refuse` a page that cites a local
/// domain from a GitHub domain anyway (here edited on disk) is named in the
/// queue and held back from the backup.
#[tokio::test]
async fn an_existing_github_page_citing_a_local_domain_is_named_and_held_back_under_refuse() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, _) = home_beside_harbor_with(mock.clone(), false, Some(BackupSources::Refuse)).await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n\n## One\n\nText.\n"), &agent())
        .await
        .unwrap();
    std::fs::write(
        fx.root.join("reflections/forged.md"),
        "---\nreflection:\n  aaaa1111:\n    sources:\n    - domain: harbor\n      engram: team/harbor-team\n      checksum: abc\n---\n\n# Forged\n\n## Team\n<!-- r:aaaa1111 -->\n\nFive.\n",
    )
    .unwrap();
    fx.engine.sync(None).await.unwrap();
    let queue = fx
        .engine
        .reflect(
            &crystalline_service::params::ReflectParams {
                domains: vec!["eng".into()],
                limit: Some(100),
                ..Default::default()
            },
            &agent(),
        )
        .await
        .unwrap();
    let items: Vec<&serde_json::Value> = queue["queue"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["what"] == "source_too_wide")
        .collect();
    assert_eq!(items.len(), 1, "{queue}");
    assert_eq!(items[0]["path"], "forged.md", "{queue}");

    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let paths = mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(paths.contains(&"reflections/a.md".to_string()), "{paths:?}");
    assert!(!paths.iter().any(|p| p.contains("forged.md")), "{paths:?}");
    assert_eq!(
        fx.engine.reflection_backup_held_back("eng"),
        vec!["forged.md".to_string()]
    );
}

/// A narrowing marks nothing in the Reflection, so the daemon's periodic
/// recount (and every accounts change through the JSON API) looks for pages
/// that newly cite a domain fewer people may read and schedules a backup,
/// which drops them off the branch head at once.
#[tokio::test]
async fn a_narrowing_schedules_a_backup_that_drops_the_page() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let head_paths = || mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(head_paths().contains(&"reflections/wide.md".to_string()));

    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    assert!(
        fx.engine
            .reflection_backup_tick(Instant::now())
            .await
            .is_empty(),
        "nothing marked by the narrowing itself"
    );
    assert_eq!(
        fx.engine.schedule_too_wide_backups().await,
        vec!["eng".to_string()]
    );
    let done = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert_eq!(done.len(), 1, "{done:?}");
    assert!(!head_paths().iter().any(|p| p.contains("wide.md")));
    // Held now: the next look schedules nothing new.
    assert!(fx.engine.schedule_too_wide_backups().await.is_empty());

    // The periodic recount runs the same look.
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    fx.engine.record_reflect_counts().await.unwrap();
    assert_eq!(
        fx.engine.reflection_backup_tick(Instant::now()).await.len(),
        1
    );
}

/// The files only a held page links are held back with it and go out again
/// with it; a file a page that is not held links too stays on the branch.
#[tokio::test]
async fn a_held_page_holds_back_the_files_only_it_links() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    for asset in ["assets/only.png", "assets/shared.png"] {
        fx.engine
            .reflection_asset_write("eng", asset, crate::assets::PNG.to_vec(), &agent())
            .await
            .unwrap();
    }
    let mut wide = write(
        "wide.md",
        "# Wide\n\nFor people.\n\n## Team\n\nFive people.\n\n![only](assets/only.png)\n\n![shared](assets/shared.png)\n",
    );
    wide.sources = BTreeMap::from([(
        "Team".to_string(),
        vec!["crystalline://harbor/team/harbor-team".to_string()],
    )]);
    fx.engine.write_reflection(&wide, &agent()).await.unwrap();
    fx.engine
        .write_reflection(
            &write("a.md", "# A\n\n## One\n\n![shared](assets/shared.png)\n"),
            &agent(),
        )
        .await
        .unwrap();
    let head_paths = || mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(head_paths().contains(&"reflections/assets/only.png".to_string()));

    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let paths = head_paths();
    assert!(
        !paths.contains(&"reflections/assets/only.png".to_string()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"reflections/assets/shared.png".to_string()),
        "{paths:?}"
    );

    let mut settled = write(
        "wide.md",
        "# Wide\n\nFor people.\n\n## Team\n\nA team.\n\n![only](assets/only.png)\n",
    );
    settled.sources = BTreeMap::from([("Team".to_string(), vec!["runbooks/deploy".to_string()])]);
    fx.engine
        .write_reflection(&settled, &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(head_paths().contains(&"reflections/assets/only.png".to_string()));
}

/// A file an agent uploaded through `write_reflection` `write_asset` is held
/// back with the held page that alone links it, exactly as a person's upload
/// is (docs/reflection.md, the backup branch): the upload is the same write.
#[tokio::test]
async fn a_file_an_agent_uploaded_is_held_back_with_the_page_that_alone_links_it() {
    use base64::Engine as _;
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    for asset in ["assets/only.png", "assets/shared.png"] {
        let up = crystalline_service::params::WriteReflectionParams {
            domain: "eng".into(),
            action: Some("write_asset".into()),
            path: asset.into(),
            base64: Some(base64::engine::general_purpose::STANDARD.encode(crate::assets::PNG)),
            ..Default::default()
        };
        fx.engine.write_reflection(&up, &agent()).await.unwrap();
    }
    let mut wide = write(
        "wide.md",
        "# Wide\n\nFor people.\n\n## Team\n\nFive people.\n\n![only](assets/only.png)\n\n![shared](assets/shared.png)\n",
    );
    wide.sources = BTreeMap::from([(
        "Team".to_string(),
        vec!["crystalline://harbor/team/harbor-team".to_string()],
    )]);
    fx.engine.write_reflection(&wide, &agent()).await.unwrap();
    fx.engine
        .write_reflection(
            &write("a.md", "# A\n\n## One\n\n![shared](assets/shared.png)\n"),
            &agent(),
        )
        .await
        .unwrap();
    let head_paths = || mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(head_paths().contains(&"reflections/assets/only.png".to_string()));

    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let paths = head_paths();
    assert!(
        !paths.contains(&"reflections/assets/only.png".to_string()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"reflections/assets/shared.png".to_string()),
        "{paths:?}"
    );
}

/// Serve `fx`'s engine over HTTP with `auth`, adding `boss`, an instance
/// admin: the JSON API whose accounts routes run the narrowing hook.
async fn serve_backup_home(
    fx: &Fx,
    auth: Arc<crystalline_service::rest::AuthStore>,
) -> std::net::SocketAddr {
    auth.add_user(
        "boss",
        "boss",
        None,
        crystalline_service::rest::Role::Admin,
        "pw12345678",
    )
    .await
    .unwrap();
    let router = crystalline_service::daemon::http_router(
        fx.engine.clone(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        &[],
        auth,
        None,
    )
    .unwrap();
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

/// Tick until a backup ran (the hook schedules it off the request), for at
/// most five seconds; the paths of the branch head then.
async fn backed_up_after_hook(fx: &Fx, mock: &MockProvider) -> Vec<String> {
    let start = Instant::now();
    while fx
        .engine
        .reflection_backup_tick(Instant::now())
        .await
        .is_empty()
    {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "no backup was scheduled"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap())
}

/// A domain made private through the JSON API schedules the backup that
/// drops a page citing it from the branch head, with no edit and no wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_visibility_change_through_the_api_drops_the_page() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let addr = serve_backup_home(&fx, auth).await;
    let boss = crate::rest::Session::login(addr, "boss").await;
    let (status, body) = boss
        .send(
            reqwest::Method::PUT,
            "/api/v1/domains/harbor/visibility",
            Some(serde_json::json!({ "private": true })),
        )
        .await;
    assert_eq!(status, 204, "{body}");
    let paths = backed_up_after_hook(&fx, &mock).await;
    assert!(!paths.iter().any(|p| p.contains("wide.md")), "{paths:?}");
}

/// A member added through the JSON API to the page's private domain, who
/// may not read the cited domain, schedules the backup that drops the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_membership_change_through_the_api_drops_the_page() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    auth.add_user(
        "sam",
        "sam",
        None,
        crystalline_service::rest::Role::Viewer,
        "pw12345678",
    )
    .await
    .unwrap();
    for domain in ["eng", "harbor"] {
        auth.set_domain_visibility(domain, true, "keeper")
            .await
            .unwrap();
    }
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let addr = serve_backup_home(&fx, auth).await;
    let keeper = crate::rest::Session::login(addr, "keeper").await;
    let (status, body) = keeper
        .send(
            reqwest::Method::PUT,
            "/api/v1/domains/eng/members/sam",
            Some(serde_json::json!({ "level": "viewer" })),
        )
        .await;
    assert_eq!(status, 204, "{body}");
    let paths = backed_up_after_hook(&fx, &mock).await;
    assert!(!paths.iter().any(|p| p.contains("wide.md")), "{paths:?}");
}

/// The CLI's accounts commands run in their own process and tell a running
/// daemon over the control socket (`readers_changed`), which schedules the
/// backup that drops the page.
#[tokio::test]
async fn the_control_socket_hook_drops_the_page() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    let answer = crystalline_service::control::answer_for_test(
        fx.engine.clone(),
        &serde_json::json!({ "v": 1, "cmd": "readers_changed" }),
    )
    .await;
    assert_eq!(answer["ok"], true, "{answer}");
    let paths = backed_up_after_hook(&fx, &mock).await;
    assert!(!paths.iter().any(|p| p.contains("wide.md")), "{paths:?}");
}

/// A held page is looked at again after the recheck wait with no change
/// marked: once its source domain is shared again it goes back.
#[tokio::test]
async fn a_held_page_goes_back_after_the_recheck_once_nothing_holds_it() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
    fx.engine
        .write_reflection(&write("a.md", "# A\n\n## One\n\nText.\n"), &agent())
        .await
        .unwrap();
    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    let now = Instant::now();
    fx.engine.reflection_backup_tick(now).await;
    let head_paths = || mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(!head_paths().iter().any(|p| p.contains("wide.md")));
    auth.set_domain_visibility("harbor", false, "keeper")
        .await
        .unwrap();
    let recheck = crystalline_service::reflection_backup::HELD_RECHECK;
    assert!(
        fx.engine
            .reflection_backup_tick(now + recheck - Duration::from_secs(1))
            .await
            .is_empty(),
        "not before the wait"
    );
    assert_eq!(
        fx.engine.reflection_backup_tick(now + recheck).await.len(),
        1
    );
    assert!(head_paths().contains(&"reflections/wide.md".to_string()));
    assert!(fx.engine.reflection_backup_held_back("eng").is_empty());
}

/// A local domain's text on a page backed up to GitHub, shared on purpose:
/// the question names the repository the page is backed up to, and once a
/// person confirmed it the page is backed up like any other.
#[tokio::test]
async fn a_confirmed_local_source_names_the_repository_and_is_backed_up() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, _) = home_beside_harbor_with(mock.clone(), false, Some(BackupSources::Refuse)).await;
    let ask = fx
        .engine
        .reflection_disclosure_question(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap()
        .expect("a local source on a GitHub page is a question");
    assert!(
        ask.question.contains("GitHub repository acme/kb"),
        "{}",
        ask.question
    );
    let mut confirmed = citing_harbor("wide.md");
    confirmed.disclosed = Some(ask.basis);
    fx.engine
        .write_reflection(&confirmed, &agent())
        .await
        .unwrap();
    fx.engine.reflection_backup_tick(Instant::now()).await;
    let head = mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(
        head.contains(&"reflections/wide.md".to_string()),
        "{head:?}"
    );
    assert!(fx.engine.reflection_backup_held_back("eng").is_empty());
}

/// A private local domain's text shared on purpose onto a page backed up
/// to GitHub, under `reflection.backup_sources` `full` and `hold_back`. The
/// accounts half asks the person. Under `full` the question names the
/// repository too, since the page goes there in full. Under `hold_back` it
/// does not, and the yes lifts no hold: the page is served and stays off
/// the backup, with no queue item.
#[tokio::test]
async fn a_confirmed_private_local_source_follows_backup_sources() {
    for sources in [BackupSources::Full, BackupSources::HoldBack] {
        let mock = Arc::new(MockProvider::new());
        main_commit(&mock);
        let (fx, auth) = home_beside_harbor_with(mock.clone(), false, Some(sources)).await;
        auth.set_domain_visibility("harbor", true, "keeper")
            .await
            .unwrap();
        let ask = fx
            .engine
            .reflection_disclosure_question(&citing_harbor("wide.md"), &agent())
            .await
            .unwrap()
            .expect("a private source on a shared page is a question");
        assert_eq!(
            ask.question.contains("GitHub repository acme/kb"),
            sources == BackupSources::Full,
            "{sources:?}: {}",
            ask.question
        );
        assert!(
            !ask.question.contains("not shared through GitHub"),
            "{}",
            ask.question
        );
        let mut confirmed = citing_harbor("wide.md");
        confirmed.disclosed = Some(ask.basis);
        fx.engine
            .write_reflection(&confirmed, &agent())
            .await
            .unwrap();
        assert!(fx.root.join("reflections/wide.md").exists());
        assert!(too_wide_items(&fx).await.is_empty(), "{sources:?}");
        fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
        fx.engine
            .reflection_backup_tick(Instant::now() + Duration::from_secs(120))
            .await;
        let head = mock
            .branch_commit(BACKUP_BRANCH)
            .map(|commit| mock.commit_paths(&commit))
            .unwrap_or_default();
        let held = sources == BackupSources::HoldBack;
        assert_eq!(
            head.contains(&"reflections/wide.md".to_string()),
            !held,
            "{sources:?}: {head:?}"
        );
        assert_eq!(
            fx.engine.reflection_backup_held_back("eng"),
            if held {
                vec!["wide.md".to_string()]
            } else {
                Vec::new()
            },
            "{sources:?}"
        );
    }
}

/// Under `reflection.backup_sources` `refuse` and `hold_back` a run on a
/// domain backed up to GitHub reads no domain that is not connected to
/// GitHub, though the accounts would let it: its thread answers and engram
/// writes reach a repository whose readers are not the accounts here, and
/// `hold_back` holds back only pages. Under `full` it reads it, since all of
/// that goes to the repository anyway.
#[tokio::test]
async fn a_run_on_a_github_domain_reads_a_local_domain_only_under_full() {
    for (sources, hidden) in [
        (Some(BackupSources::Refuse), true),
        (Some(BackupSources::HoldBack), true),
        (None, false),
    ] {
        let mock = Arc::new(MockProvider::new());
        main_commit(&mock);
        let (fx, _) = home_beside_harbor_with(mock, false, sources).await;
        let owner = crystalline_service::Scope::Unrestricted;
        let limit = fx
            .engine
            .read_limit_for(&owner, true, Some("eng"))
            .await
            .unwrap()
            .hidden;
        assert_eq!(limit.contains("harbor"), hidden, "{sources:?}: {limit:?}");
        assert!(!limit.contains("eng"), "{limit:?}");
    }
}

/// Set `reflection.backup_sources` to `value` the way the operator does.
async fn set_backup_sources(fx: &Fx, value: &str) {
    fx.engine
        .configure_as_operator(&ConfigureAction::Set {
            key: "reflection.backup_sources".into(),
            value: value.into(),
        })
        .await
        .unwrap();
}

/// The paths the backup branch head holds, none before the first backup.
fn head_of(mock: &MockProvider) -> Vec<String> {
    mock.branch_commit(BACKUP_BRANCH)
        .map(|commit| mock.commit_paths(&commit))
        .unwrap_or_default()
}

/// A page sent in full under `full` leaves the branch head at the next pass
/// once the setting moves to `hold_back` or `refuse`, without a change to
/// the page. Only `refuse` names it in the queue.
#[tokio::test]
async fn switching_from_full_takes_a_page_off_the_branch_head() {
    for (to, queued) in [("hold_back", false), ("refuse", true)] {
        let mock = Arc::new(MockProvider::new());
        main_commit(&mock);
        let (fx, _) = home_beside_harbor(mock.clone(), false).await;
        fx.engine
            .write_reflection(&citing_harbor("wide.md"), &agent())
            .await
            .unwrap();
        fx.engine
            .reflection_backup_tick(Instant::now() + Duration::from_secs(120))
            .await;
        assert!(
            head_of(&mock).contains(&"reflections/wide.md".to_string()),
            "{to}"
        );

        set_backup_sources(&fx, to).await;
        fx.engine
            .reflection_backup_tick(Instant::now() + Duration::from_secs(240))
            .await;
        let head = head_of(&mock);
        assert!(
            !head.iter().any(|p| p.contains("wide.md")),
            "{to}: {head:?}"
        );
        assert_eq!(
            fx.engine.reflection_backup_held_back("eng"),
            vec!["wide.md".to_string()],
            "{to}"
        );
        assert_eq!(too_wide_items(&fx).await.len(), usize::from(queued), "{to}");
    }
}

/// A confirmation given under `hold_back` was never asked about the
/// repository, so it records none: after a switch to `refuse` it does not
/// stand for the GitHub half, and the page is held back with a queue item.
#[tokio::test]
async fn a_hold_back_confirmation_does_not_count_for_the_repository_under_refuse() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) =
        home_beside_harbor_with(mock.clone(), false, Some(BackupSources::HoldBack)).await;
    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    let ask = fx
        .engine
        .reflection_disclosure_question(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap()
        .expect("a private source on a shared page is a question");
    assert!(
        !ask.question.contains("GitHub repository"),
        "{}",
        ask.question
    );
    let mut confirmed = citing_harbor("wide.md");
    confirmed.disclosed = Some(ask.basis);
    fx.engine
        .write_reflection(&confirmed, &agent())
        .await
        .unwrap();
    assert!(too_wide_items(&fx).await.is_empty());

    set_backup_sources(&fx, "refuse").await;
    let items = too_wide_items(&fx).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["path"], "wide.md", "{items:?}");
    fx.engine
        .reflection_backup_tick(Instant::now() + Duration::from_secs(120))
        .await;
    assert!(
        !head_of(&mock).iter().any(|p| p.contains("wide.md")),
        "{:?}",
        head_of(&mock)
    );
    assert_eq!(
        fx.engine.reflection_backup_held_back("eng"),
        vec!["wide.md".to_string()]
    );
}

/// A confirmation given under `refuse` names the repository and sends the
/// page to the backup there. It does not lift a `hold_back` hold: after a
/// switch to `hold_back` the page leaves the branch head, with no queue
/// item.
#[tokio::test]
async fn a_refuse_confirmation_does_not_lift_a_hold_back_hold() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, _) = home_beside_harbor_with(mock.clone(), false, Some(BackupSources::Refuse)).await;
    let ask = fx
        .engine
        .reflection_disclosure_question(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap()
        .expect("a local source on a GitHub page is a question under refuse");
    assert!(
        ask.question.contains("GitHub repository acme/kb"),
        "{}",
        ask.question
    );
    let mut confirmed = citing_harbor("wide.md");
    confirmed.disclosed = Some(ask.basis);
    fx.engine
        .write_reflection(&confirmed, &agent())
        .await
        .unwrap();
    fx.engine
        .reflection_backup_tick(Instant::now() + Duration::from_secs(120))
        .await;
    assert!(head_of(&mock).contains(&"reflections/wide.md".to_string()));

    set_backup_sources(&fx, "hold_back").await;
    fx.engine
        .reflection_backup_tick(Instant::now() + Duration::from_secs(240))
        .await;
    assert!(
        !head_of(&mock).iter().any(|p| p.contains("wide.md")),
        "{:?}",
        head_of(&mock)
    );
    assert_eq!(
        fx.engine.reflection_backup_held_back("eng"),
        vec!["wide.md".to_string()]
    );
    assert!(too_wide_items(&fx).await.is_empty());
}

/// Under `full` a pass that sends a page `refuse` would hold back for the
/// GitHub half says so at warn, naming the domain, the page and the
/// setting, once per page: an upgrade from 0.35, where such a page was held
/// back, shows the operator what reached the repository.
#[tokio::test]
async fn a_page_sent_only_under_full_is_logged_once() {
    let (logs, _guard) = crate::support::capture_logs();
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, _) = home_beside_harbor(mock.clone(), false).await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n\n## One\n\nText.\n"), &agent())
        .await
        .unwrap();
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
    fx.engine
        .reflection_backup_tick(Instant::now() + Duration::from_secs(120))
        .await;
    assert!(head_of(&mock).contains(&"reflections/wide.md".to_string()));
    let said = |logs: &crate::support::CapturedLogs| {
        logs.lines()
            .into_iter()
            .filter(|l| l.contains("reflection.backup_sources is full"))
            .collect::<Vec<_>>()
    };
    let lines = said(&logs);
    assert_eq!(lines.len(), 1, "{:?}", logs.lines());
    assert!(
        lines[0].contains("wide.md") && lines[0].contains("eng"),
        "{lines:?}"
    );
    assert!(!lines[0].contains("a.md"), "{lines:?}");

    // The next pass sends it again and says nothing new.
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    fx.engine
        .reflection_backup_tick(Instant::now() + Duration::from_secs(240))
        .await;
    assert_eq!(said(&logs).len(), 1, "{:?}", logs.lines());
}

/// The `source_too_wide` items of `eng`'s queue as the agent gets them.
async fn too_wide_items(fx: &Fx) -> Vec<serde_json::Value> {
    let queue = fx
        .engine
        .reflect(
            &crystalline_service::params::ReflectParams {
                domains: vec!["eng".into()],
                limit: Some(100),
                ..Default::default()
            },
            &agent(),
        )
        .await
        .unwrap();
    queue["queue"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["what"] == "source_too_wide")
        .cloned()
        .collect()
}

/// Under `reflection.backup_sources: full` (the default) a page of a GitHub
/// domain may cite a local domain the accounts let it cite. Nothing is
/// asked, the queue names nothing, and the page is backed up in full.
#[tokio::test]
async fn under_full_a_github_page_cites_a_local_domain_and_is_backed_up() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, _) = home_beside_harbor(mock.clone(), false).await;
    assert!(
        fx.engine
            .reflection_disclosure_question(&citing_harbor("wide.md"), &agent())
            .await
            .unwrap()
            .is_none()
    );
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
    assert!(too_wide_items(&fx).await.is_empty());
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    fx.engine
        .reflection_backup_tick(Instant::now() + Duration::from_secs(120))
        .await;
    let head = mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(
        head.contains(&"reflections/wide.md".to_string()),
        "{head:?}"
    );
    assert!(fx.engine.reflection_backup_held_back("eng").is_empty());
}

/// Under `reflection.backup_sources: hold_back` the write is allowed and
/// the page is served here, but the backup holds it back, with the files
/// only it links. The queue names nothing: nothing is wrong on the server.
#[tokio::test]
async fn under_hold_back_a_github_page_cites_a_local_domain_and_is_held_back() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, _) = home_beside_harbor_with(mock.clone(), false, Some(BackupSources::HoldBack)).await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n\n## One\n\nText.\n"), &agent())
        .await
        .unwrap();
    let mut page = citing_harbor("wide.md");
    page.markdown = Some(
        "# Wide\n\nFor people.\n\n## Team\n\nFive people.\n\n![crew](assets/crew.png)\n".into(),
    );
    fx.engine
        .reflection_asset_write(
            "eng",
            "assets/crew.png",
            crate::assets::PNG.to_vec(),
            &agent(),
        )
        .await
        .unwrap();
    fx.engine.write_reflection(&page, &agent()).await.unwrap();
    assert!(fx.root.join("reflections/wide.md").exists());
    assert!(too_wide_items(&fx).await.is_empty());
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    fx.engine
        .reflection_backup_tick(Instant::now() + Duration::from_secs(120))
        .await;
    let head = mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(head.contains(&"reflections/a.md".to_string()), "{head:?}");
    assert!(!head.iter().any(|p| p.contains("wide.md")), "{head:?}");
    assert!(!head.iter().any(|p| p.contains("crew.png")), "{head:?}");
    assert_eq!(
        fx.engine.reflection_backup_held_back("eng"),
        vec!["wide.md".to_string()]
    );

    // Switched to full, the held page goes out at the next pass without a
    // change to the page.
    fx.engine
        .configure(&ConfigureAction::Set {
            key: "reflection.backup_sources".into(),
            value: "full".into(),
        })
        .await
        .unwrap();
    fx.engine
        .reflection_backup_tick(Instant::now() + Duration::from_secs(240))
        .await;
    let head = mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(
        head.contains(&"reflections/wide.md".to_string()),
        "{head:?}"
    );
    assert!(fx.engine.reflection_backup_held_back("eng").is_empty());
}

/// A new home (or one that lost its backup state) knows nothing of what the
/// branch head holds. It lists the head and removes every file of this
/// Reflection it does not send: a held page an earlier home pushed, and a
/// baseline from before baselines stayed local.
#[tokio::test]
async fn a_lost_state_removes_held_pages_and_baselines_from_the_head() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, _) = home_beside_harbor_with(mock.clone(), false, Some(BackupSources::Refuse)).await;
    fx.engine
        .write_reflection(&write("a.md", "# A\n\n## One\n\nText.\n"), &agent())
        .await
        .unwrap();
    // A page citing a local domain from this GitHub domain: held back.
    let forged = "---\nreflection:\n  aaaa1111:\n    sources:\n    - domain: harbor\n      engram: team/harbor-team\n      checksum: abc\n---\n\n# Forged\n\n## Team\n<!-- r:aaaa1111 -->\n\nFive.\n";
    std::fs::write(fx.root.join("reflections/forged.md"), forged).unwrap();
    // What the branch head holds from an earlier home, with no state here.
    let head = mock.add_commit(BTreeMap::from([
        (
            "reflections/forged.md".to_string(),
            forged.as_bytes().to_vec(),
        ),
        (
            "reflections/.reflected/a.md".to_string(),
            b"## One\n<!-- r:bbbb2222 -->\n\nOld.\n".to_vec(),
        ),
        ("notes/other.md".to_string(), b"not ours".to_vec()),
    ]));
    mock.set_branch(BACKUP_BRANCH, &head);
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    let done = fx
        .engine
        .reflection_backup_tick(Instant::now() + Duration::from_secs(120))
        .await;
    assert!(
        matches!(done[..], [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{done:?}"
    );
    let paths = mock.commit_paths(&mock.branch_commit(BACKUP_BRANCH).unwrap());
    assert!(paths.contains(&"reflections/a.md".to_string()), "{paths:?}");
    assert!(!paths.iter().any(|p| p.contains("forged")), "{paths:?}");
    assert!(!paths.iter().any(|p| p.contains(".reflected")), "{paths:?}");
    // A path outside this Reflection is never touched.
    assert!(paths.contains(&"notes/other.md".to_string()), "{paths:?}");
}

/// Display names by login, as the accounts would answer. With `during`, a
/// write that lands while the backup waits for the names.
#[derive(Default)]
pub(crate) struct Names {
    pub(crate) known: BTreeMap<String, String>,
    during: std::sync::Mutex<Option<During>>,
}

type During = (
    Arc<crystalline_service::Engine>,
    crystalline_service::params::WriteReflectionParams,
    ReflectionCaller,
);

#[async_trait::async_trait]
impl DisplayNames for Names {
    async fn display(&self, logins: &[String]) -> HashMap<String, String> {
        let during = self.during.lock().unwrap().take();
        if let Some((engine, p, caller)) = during {
            engine.write_reflection(&p, &caller).await.unwrap();
        }
        logins
            .iter()
            .filter_map(|login| Some((login.clone(), self.known.get(login)?.clone())))
            .collect()
    }
}

/// Logins that differ from the names in every way.
pub(crate) const ANNA: &str = "u4711@corp.example";
pub(crate) const JORDI: &str = "jb-login";
/// An account with no display name.
pub(crate) const NAMELESS: &str = "nameless-login";

pub(crate) fn names() -> Names {
    Names {
        known: BTreeMap::from([
            (ANNA.to_string(), "Anna A".to_string()),
            (JORDI.to_string(), "Jordi B".to_string()),
        ]),
        ..Default::default()
    }
}

fn account(login: &str) -> Scope {
    Scope::User {
        account: login.to_string(),
        admin: true,
    }
}

fn signed_in(login: &str) -> ReflectionCaller {
    ReflectionCaller::person(account(login), login)
}

/// The same person where the engine has no accounts to ask for rights.
pub(crate) fn signed_in_owner(login: &str) -> ReflectionCaller {
    ReflectionCaller::person(Scope::Unrestricted, login)
}

/// A connected home whose accounts answer [`names`].
pub(crate) async fn home_with_names(mock: &Arc<MockProvider>) -> Fx {
    main_commit(mock);
    let fx = home(mock.clone()).await;
    fx.engine.set_display_names(Arc::new(names()));
    fx
}

pub(crate) async fn edit(fx: &Fx, path: &str, text: &str, caller: &ReflectionCaller) {
    fx.engine
        .write_reflection(&write(path, &format!("# Page\n\n{text}\n")), caller)
        .await
        .unwrap();
}

/// The message of the newest backup.
fn message(mock: &MockProvider) -> String {
    mock.commit_message(&mock.branch_commit(BACKUP_BRANCH).unwrap())
        .unwrap()
}

/// Back `fx` up now, which must commit, and answer the message.
pub(crate) async fn backed_up(fx: &Fx, mock: &MockProvider) -> String {
    fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
    let done = fx.engine.reflection_backup_tick(Instant::now()).await;
    assert!(
        matches!(done[..], [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{done:?}"
    );
    message(mock)
}

const SUBJECT: &str = "Back up the Reflection of eng";

fn editors_file(fx: &Fx) -> std::path::PathBuf {
    fx.tmp.path().join("origins/eng/reflections-editors.json")
}

/// The whole message, so nothing in it escapes the look: display names and
/// agent names, and no login and no address of anybody.
#[tokio::test]
async fn a_backup_names_the_editors_of_each_page_and_never_a_login() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "One.", &signed_in(JORDI)).await;
    edit(&fx, "a.md", "Two.", &signed_in(ANNA)).await;
    edit(&fx, "b.md", "One.", &signed_in(NAMELESS)).await;
    // An agent that works for a person carries that person's login.
    let for_anna = format!("claude-code/2.0 for {ANNA}");
    edit(
        &fx,
        "c.md",
        "One.",
        &ReflectionCaller::agent(account(ANNA), &for_anna, false),
    )
    .await;
    let nightly = Scope::Agent {
        name: "nightly".into(),
        loops: crystalline_service::rest::AgentLoops::Both,
        token_id: 1,
        token_expires_at: "2099-01-01T00:00:00Z".into(),
    };
    edit(
        &fx,
        "d.md",
        "One.",
        &ReflectionCaller::agent(nightly, "claude-code for agent:nightly", false),
    )
    .await;
    // The machine owner is no account.
    edit(&fx, "e.md", "One.", &ReflectionCaller::owner()).await;
    let message = backed_up(&fx, &mock).await;
    assert_eq!(
        message,
        format!(
            "{SUBJECT}\n\nEdited by:\n\
             reflections/a.md: Anna A, Jordi B\n\
             reflections/b.md: Someone\n\
             reflections/c.md: claude-code/2.0\n\
             reflections/d.md: nightly\n\
             reflections/e.md: Someone"
        )
    );
    for secret in [ANNA, JORDI, NAMELESS, "u4711", "corp.example", "@", "owner"] {
        assert!(!message.contains(secret), "{secret} in {message}");
    }
    assert_eq!(
        editors_of(&message, "reflections/a.md"),
        ["Anna A", "Jordi B"]
    );
}

/// With nobody to ask, or accounts that cannot be read, the backup goes out
/// and says "Someone". A display name that is a login or an address counts
/// as none.
#[tokio::test]
async fn an_account_that_cannot_be_named_is_someone() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    edit(&fx, "a.md", "One.", &signed_in(ANNA)).await;
    assert_eq!(
        backed_up(&fx, &mock).await,
        format!("{SUBJECT}\n\nEdited by:\nreflections/a.md: Someone")
    );

    fx.engine.set_display_names(Arc::new(Names {
        known: BTreeMap::from([
            (JORDI.to_string(), format!("\u{200b}{JORDI} ")),
            (ANNA.to_string(), "Anna <anna@corp.example>".to_string()),
            ("jboehme".to_string(), "JBoehme".to_string()),
            ("mention".to_string(), "@Mention".to_string()),
            ("eve".to_string(), "Eve\nreflections/a.md: Anna, Bo".into()),
        ]),
        ..Default::default()
    }));
    edit(&fx, "a.md", "Two.", &signed_in(JORDI)).await;
    edit(&fx, "b.md", "Two.", &signed_in(ANNA)).await;
    edit(&fx, "c.md", "Two.", &signed_in("eve")).await;
    edit(&fx, "d.md", "Two.", &signed_in("jboehme")).await;
    edit(&fx, "e.md", "Two.", &signed_in("mention")).await;
    assert_eq!(
        backed_up(&fx, &mock).await,
        format!(
            "{SUBJECT}\n\nEdited by:\nreflections/a.md: Someone\nreflections/b.md: Someone\n\
             reflections/c.md: Eve reflections/a.md Anna Bo\n\
             reflections/d.md: Someone\nreflections/e.md: Someone"
        )
    );
}

/// An agent may carry any name, also the login of an account. The message
/// says neither the login nor that the person made the edit.
#[tokio::test]
async fn an_agent_with_the_login_of_an_account_is_someone() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    auth.add_user(
        "login-a",
        "Anna A",
        None,
        crystalline_service::rest::Role::Editor,
        "pw12345678",
    )
    .await
    .unwrap();
    let agent = |name: &str| ReflectionCaller::agent(Scope::Unrestricted, name, false);
    edit(&fx, "a.md", "One.", &agent("login-a")).await;
    edit(&fx, "b.md", "One.", &agent("Login-A")).await;
    edit(&fx, "c.md", "One.", &agent("claude-code")).await;
    assert_eq!(
        backed_up(&fx, &mock).await,
        format!(
            "{SUBJECT}\n\nEdited by:\nreflections/a.md: Someone\n\
             reflections/b.md: Someone\nreflections/c.md: claude-code"
        )
    );
}

/// A change found on disk, a comment and a file have no line.
#[tokio::test]
async fn a_disk_change_and_a_comment_name_nobody() {
    let _state = crate::support::ScratchStateDir::acquire();
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    std::fs::create_dir_all(fx.root.join("reflections")).unwrap();
    std::fs::write(
        fx.root.join("reflections/hand.md"),
        crate::fixture::page("By hand"),
    )
    .unwrap();
    fx.engine
        .sync_paths("eng", vec!["reflections/hand.md".into()])
        .await
        .unwrap();
    fx.engine
        .discuss(
            &crystalline_service::params::DiscussParams {
                domain: "eng".into(),
                action: Some("open".into()),
                path: Some("hand.md".into()),
                section: Some("Part".into()),
                text: Some("Still true?".into()),
                ..Default::default()
            },
            &signed_in(ANNA),
        )
        .await
        .unwrap();
    fx.engine
        .reflection_asset_write(
            "eng",
            "assets/flow.png",
            crate::assets::PNG.to_vec(),
            &signed_in(ANNA),
        )
        .await
        .unwrap();
    assert_eq!(backed_up(&fx, &mock).await, SUBJECT);
}

/// A failed backup keeps the names for the next one, and a landed one takes
/// them away.
#[tokio::test]
async fn the_names_wait_for_the_backup_that_lands() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    mock.set_offline_writes(true);
    edit(&fx, "a.md", "One.", &signed_in(ANNA)).await;
    let t0 = Instant::now();
    assert!(fx.engine.reflection_backup_tick(t0).await[0].1.is_err());
    mock.set_offline_writes(false);
    let retried = fx
        .engine
        .reflection_backup_tick(t0 + Duration::from_secs(61))
        .await;
    assert!(retried[0].1.is_ok(), "{retried:?}");
    let first = message(&mock);
    assert_eq!(editors_of(&first, "reflections/a.md"), ["Anna A"]);

    // Changed by hand since: the backup before named Anna already.
    let path = fx.root.join("reflections/a.md");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("One.", "By hand.")).unwrap();
    assert_eq!(backed_up(&fx, &mock).await, SUBJECT);
}

/// Another person, and also the same one again, edits a page while its
/// backup runs: that edit is not in the commit, and the next one names them.
#[tokio::test]
async fn a_name_noted_while_the_backup_runs_waits_for_the_next() {
    for late in [JORDI, ANNA] {
        let mock = Arc::new(MockProvider::new());
        main_commit(&mock);
        let fx = home(mock.clone()).await;
        let resolver = Arc::new(names());
        fx.engine.set_display_names(resolver.clone());
        edit(&fx, "a.md", "One.", &signed_in(ANNA)).await;
        *resolver.during.lock().unwrap() = Some((
            fx.engine.clone(),
            write("a.md", "# Page\n\nLate.\n"),
            signed_in(late),
        ));
        let first = backed_up(&fx, &mock).await;
        assert_eq!(editors_of(&first, "reflections/a.md"), ["Anna A"]);
        let second = backed_up(&fx, &mock).await;
        assert_eq!(
            editors_of(&second, "reflections/a.md"),
            [names().known[late].clone()]
        );
    }
}

/// A page written back to its old text is no change for a commit to carry:
/// the note goes, or it would name the person on a later change by hand.
#[tokio::test]
async fn a_page_written_back_leaves_no_name_behind() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "One.", &signed_in(JORDI)).await;
    backed_up(&fx, &mock).await;
    let path = fx.root.join("reflections/a.md");
    let before = std::fs::read_to_string(&path).unwrap();
    for with_another_page in [false, true] {
        edit(&fx, "a.md", "Two.", &signed_in(ANNA)).await;
        std::fs::write(&path, &before).unwrap();
        if with_another_page {
            edit(&fx, "b.md", "One.", &signed_in(JORDI)).await;
            assert_eq!(
                backed_up(&fx, &mock).await,
                format!("{SUBJECT}\n\nEdited by:\nreflections/b.md: Jordi B")
            );
        } else {
            fx.engine.mark_reflection_dirty("eng", BackupCause::Settled);
            let done = fx.engine.reflection_backup_tick(Instant::now()).await;
            assert!(
                matches!(done[..], [(_, Ok(BackupOutcome::NothingToBackUp))]),
                "{done:?}"
            );
        }
        std::fs::write(&path, before.replace("One.", "By hand.")).unwrap();
        assert_eq!(backed_up(&fx, &mock).await, SUBJECT);
        std::fs::write(&path, &before).unwrap();
        backed_up(&fx, &mock).await;
    }
}

/// A held back page is not in the message, and its names wait with it.
#[tokio::test]
async fn a_held_page_is_not_named_until_it_goes_out() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    fx.engine.set_display_names(Arc::new(names()));
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &signed_in_owner(ANNA))
        .await
        .unwrap();
    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    fx.engine
        .write_reflection(&write("a.md", "# A\n"), &signed_in_owner(JORDI))
        .await
        .unwrap();
    assert_eq!(
        backed_up(&fx, &mock).await,
        format!("{SUBJECT}\n\nEdited by:\nreflections/a.md: Jordi B")
    );
    assert_eq!(fx.engine.reflection_backup_held_back("eng"), ["wide.md"]);
    auth.set_domain_visibility("harbor", false, "keeper")
        .await
        .unwrap();
    assert_eq!(
        backed_up(&fx, &mock).await,
        format!("{SUBJECT}\n\nEdited by:\nreflections/wide.md: Anna A")
    );
}

/// A move names who moved the page at its new path, and takes along who
/// edited it at the old one; the pages it relinks name nobody. A deleted
/// page has no line.
#[tokio::test]
async fn a_move_takes_the_names_along_and_a_delete_drops_them() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "link.md", "See [the page](old.md).", &signed_in(JORDI)).await;
    edit(&fx, "gone.md", "One.", &signed_in(ANNA)).await;
    edit(&fx, "old.md", "One.", &signed_in(ANNA)).await;
    backed_up(&fx, &mock).await;
    edit(&fx, "old.md", "Two.", &signed_in(ANNA)).await;
    edit(&fx, "gone.md", "Two.", &signed_in(ANNA)).await;
    fx.engine
        .move_reflection("eng", "old.md", "new.md", &signed_in(JORDI))
        .await
        .unwrap();
    fx.engine
        .delete_reflection("eng", "gone.md", &signed_in(JORDI))
        .await
        .unwrap();
    assert!(
        std::fs::read_to_string(fx.root.join("reflections/link.md"))
            .unwrap()
            .contains("new.md")
    );
    assert_eq!(
        backed_up(&fx, &mock).await,
        format!("{SUBJECT}\n\nEdited by:\nreflections/new.md: Anna A, Jordi B")
    );
}

/// The page is written or moved before the confirmations of its sources are
/// kept: when that fails, the change is there, and so is the name.
#[tokio::test]
async fn a_change_that_fails_after_the_page_landed_is_still_named() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    fx.engine.fail_next_disclosures();
    fx.engine
        .write_reflection(&write("old.md", "# Page\n\nOne.\n"), &signed_in(ANNA))
        .await
        .unwrap_err();
    assert_eq!(
        editors_of(&backed_up(&fx, &mock).await, "reflections/old.md"),
        ["Anna A"]
    );
    edit(&fx, "old.md", "Two.", &signed_in(ANNA)).await;
    fx.engine.fail_next_disclosures();
    fx.engine
        .move_reflection("eng", "old.md", "new.md", &signed_in(JORDI))
        .await
        .unwrap_err();
    assert_eq!(
        editors_of(&backed_up(&fx, &mock).await, "reflections/new.md"),
        ["Anna A", "Jordi B"]
    );
}

/// Everyone who typed since the last save is named, not only a single one.
#[tokio::test]
async fn a_room_save_names_every_typist() {
    use crystalline_service::collab::session::{CollabSessions, SAVE_DEBOUNCE_MS};
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "One.", &agent()).await;
    backed_up(&fx, &mock).await;
    let sessions = CollabSessions::new(fx.engine.clone());
    let mut joined = Vec::new();
    for login in [ANNA, JORDI, NAMELESS] {
        joined.push(
            sessions
                .join_reflection("eng", "a.md", login)
                .await
                .unwrap(),
        );
    }
    // The third one only reads.
    for one in &joined[..2] {
        crate::takeover::typed(one, "\nTyped.\n").await;
    }
    joined[0]
        .session
        .tick_save(Instant::now() + Duration::from_millis(SAVE_DEBOUNCE_MS + 100))
        .await;
    assert_eq!(
        backed_up(&fx, &mock).await,
        format!("{SUBJECT}\n\nEdited by:\nreflections/a.md: Anna A, Jordi B")
    );
}

/// A curator's change of a page's settings, a retire and a settle are
/// writes of that page too.
#[tokio::test]
async fn a_change_of_the_page_record_names_the_curator() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    let text = "# Page\n\nTop.\n\n## Part\n\nText.\n";
    for page in ["retired.md", "settled.md"] {
        fx.engine
            .write_reflection(&write(page, text), &signed_in(ANNA))
            .await
            .unwrap();
    }
    backed_up(&fx, &mock).await;
    for (page, action) in [("retired.md", "retire"), ("settled.md", "settle")] {
        let p = crystalline_service::params::WriteReflectionParams {
            domain: "eng".into(),
            path: page.into(),
            action: Some(action.into()),
            ..Default::default()
        };
        fx.engine
            .write_reflection(&p, &signed_in(JORDI))
            .await
            .unwrap();
    }
    assert_eq!(
        backed_up(&fx, &mock).await,
        format!(
            "{SUBJECT}\n\nEdited by:\nreflections/retired.md: Jordi B\nreflections/settled.md: Jordi B"
        )
    );
}

/// The notes are a side matter: a broken file stops neither a save nor a
/// backup, and the next note replaces it.
#[tokio::test]
async fn a_broken_file_of_names_stops_nothing() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "One.", &signed_in(ANNA)).await;
    std::fs::write(editors_file(&fx), "{ not json").unwrap();
    assert_eq!(backed_up(&fx, &mock).await, SUBJECT);
    std::fs::write(editors_file(&fx), "{ not json").unwrap();
    edit(&fx, "a.md", "Two.", &signed_in(ANNA)).await;
    let message = backed_up(&fx, &mock).await;
    assert_eq!(editors_of(&message, "reflections/a.md"), ["Anna A"]);

    // No place to write it at all.
    std::fs::remove_file(editors_file(&fx)).unwrap();
    std::fs::create_dir_all(editors_file(&fx).join("in-the-way")).unwrap();
    edit(&fx, "a.md", "Three.", &signed_in(ANNA)).await;
    assert_eq!(backed_up(&fx, &mock).await, SUBJECT);
}

/// The notes are on disk: a server that starts again still knows them.
#[tokio::test]
async fn a_restart_keeps_the_names() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let head = mock.add_commit(crate::restore::main_tree(HOME));
    mock.set_branch("main", &head);
    let a = crate::restore::instance(tmp.path(), mock.clone(), HOME).await;
    a.connect().await;
    a.eng
        .write_reflection(&write("a.md", "# A\n"), &signed_in_owner(ANNA))
        .await
        .unwrap();
    drop(a);
    let a = crate::restore::instance(tmp.path(), mock.clone(), HOME).await;
    a.eng.set_display_names(Arc::new(names()));
    a.back_up().await;
    assert_eq!(editors_of(&message(&mock), "reflections/a.md"), ["Anna A"]);
}

/// The names follow a renamed domain, and a domain that is removed takes
/// them with it.
#[tokio::test]
async fn a_rename_carries_the_names_and_a_removal_drops_them() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "One.", &signed_in(ANNA)).await;
    fx.engine
        .rename_domain("eng", "ops", true, &Scope::Unrestricted)
        .await
        .unwrap();
    fx.engine.mark_reflection_dirty("ops", BackupCause::Settled);
    fx.engine.reflection_backup_tick(Instant::now()).await;
    assert_eq!(editors_of(&message(&mock), "reflections/a.md"), ["Anna A"]);

    let mut p = write("a.md", "# Page\n\nTwo.\n");
    p.domain = "ops".into();
    fx.engine
        .write_reflection(&p, &signed_in(ANNA))
        .await
        .unwrap();
    let file = fx.tmp.path().join("origins/ops/reflections-editors.json");
    assert!(file.exists());
    fx.engine
        .unregister_domain("ops", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert!(!file.exists());
}

/// Through the accounts the daemon opens: the display name an account has at
/// the backup counts, and an account that is deleted by then is nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_asks_the_accounts_for_the_names() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    // Created as somebody types it: the login is lower case then, and the
    // display name keeps the capitals.
    for login in ["login-a", "login-b", "login-c", "Login-D"] {
        auth.add_user(
            login,
            login,
            None,
            crystalline_service::rest::Role::Editor,
            "pw12345678",
        )
        .await
        .unwrap();
    }
    auth.set_display("login-a", Some("Anna A")).await.unwrap();
    auth.set_display("login-b", Some("Bo B")).await.unwrap();
    serve_backup_home(&fx, auth.clone()).await;
    for login in ["login-a", "login-b", "login-c", "login-d"] {
        let caller = ReflectionCaller::person(Scope::Unrestricted, login);
        edit(&fx, &format!("{login}-page.md"), "One.", &caller).await;
    }
    auth.remove_user("login-b").await.unwrap();
    assert_eq!(
        backed_up(&fx, &mock).await,
        format!(
            "{SUBJECT}\n\nEdited by:\nreflections/login-a-page.md: Anna A\n\
             reflections/login-b-page.md: Someone\nreflections/login-c-page.md: Someone\n\
             reflections/login-d-page.md: Someone"
        )
    );
}
