//! What reads a team domain's working tree, where and how often.
//!
//! Reading a large domain takes minutes, so three things hold for every
//! request: no walk of a tree runs on a thread that serves requests, the
//! domain's origin lock stays taken until the walk under it has ended, and
//! only a report may answer from the digests an earlier walk left.
//!
//! `tokio::test` runs on the current thread, which stands for the serving one
//! here: with the engine and its server on it, a walk recorded on that thread
//! is a walk that stopped everybody else.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::origin::{commit_files, engine_with, engram, manifest};
use crate::support::MockProvider;
use crystalline_core::config::ReviewMode;
use crystalline_remote::changes::walk_log;
use crystalline_remote::ops::DiscardTarget;
use crystalline_service::engine::{PreviewCredential, ShareActor};
use crystalline_service::{Engine, ReviewModeConfirm, Scope};

/// A connected domain `brand` of three files nobody has edited.
async fn connected(tmp: &Path) -> (Arc<Engine>, Arc<MockProvider>, PathBuf) {
    let mock = Arc::new(MockProvider::new());
    let commit = mock.add_commit(commit_files(&[
        ("MANIFEST.md", manifest()),
        ("notes/a.md", engram("A", "a", "the team's copy")),
        ("notes/b.md", engram("B", "b", "the team's copy")),
    ]));
    mock.set_branch("main", &commit);
    let root = tmp.join("brand-knowledge");
    let eng = engine_with(
        &tmp.join("config.yaml"),
        &tmp.join("origins"),
        mock.clone(),
        true,
        false,
    )
    .await;
    eng.origin_add(
        "acme/brand-knowledge",
        Some("brand"),
        None,
        None,
        Some(root.to_str().unwrap()),
        None,
    )
    .await
    .unwrap();
    walk_log::take(&root);
    (Arc::new(eng), mock, root)
}

fn edit(root: &Path, rel: &str, body: &str) {
    let name = Path::new(rel).file_stem().unwrap().to_str().unwrap();
    std::fs::write(root.join(rel), engram(&name.to_uppercase(), name, body)).unwrap();
}

/// The walks of `root` since the last look: at least one, and none of them on
/// this thread.
fn walks_off_this_thread(root: &Path, what: &str) -> usize {
    let walks = walk_log::take(root);
    assert!(!walks.is_empty(), "{what} read the tree");
    let serving = std::thread::current().id();
    assert!(
        walks.iter().all(|walk| walk.thread != serving),
        "{what} walked the tree on the serving thread: {walks:?}"
    );
    walks.len()
}

async fn preview(eng: &Engine) -> serde_json::Value {
    eng.origin_share_preview(
        "brand",
        None,
        None,
        None,
        ShareActor::Owner,
        PreviewCredential::ActingIdentity,
    )
    .await
    .unwrap()
}

async fn local_changes(eng: &Engine) -> u64 {
    let status = eng
        .origin_status(Some("brand"), false, false, &Scope::Unrestricted)
        .await
        .unwrap();
    status["domains"][0]["local_changes"].as_u64().unwrap()
}

async fn review(eng: &Engine) -> Result<serde_json::Value, String> {
    eng.set_review_mode(
        "brand",
        Some(ReviewMode::Overlay),
        ReviewModeConfirm::Confirmed { folds: Vec::new() },
        &Scope::Unrestricted,
    )
    .await
    .map_err(|e| e.to_string())
}

fn target(path: &str) -> Vec<DiscardTarget> {
    vec![DiscardTarget {
        path: path.to_string(),
        sha256: None,
    }]
}

#[tokio::test]
async fn no_request_walks_the_tree_on_the_serving_thread() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _mock, root) = connected(tmp.path()).await;
    let owner = ShareActor::Owner;
    edit(&root, "notes/a.md", "edited here");

    for diff in [false, true] {
        eng.origin_status(Some("brand"), true, diff, &Scope::Unrestricted)
            .await
            .unwrap();
        walks_off_this_thread(&root, if diff { "a diff" } else { "a status" });
    }
    let listed = eng.local_changes("brand", &owner).await.unwrap();
    assert_eq!(listed["changes"][0]["path"], "notes/a.md", "{listed}");
    walks_off_this_thread(&root, "the change list");
    eng.local_change("brand", "notes/a.md", &owner, None)
        .await
        .unwrap();
    walks_off_this_thread(&root, "one change");
    let refused = review(&eng).await.unwrap_err();
    assert!(refused.contains("notes/a.md"), "{refused}");
    walks_off_this_thread(&root, "the review switch");
    let gone = eng
        .discard_local_changes("brand", &target("notes/a.md"), &owner)
        .await
        .unwrap();
    assert_eq!(gone["restored"], serde_json::json!(["notes/a.md"]));
    walks_off_this_thread(&root, "a discard");

    edit(&root, "notes/a.md", "edited again");
    let plan = preview(&eng).await;
    assert_eq!(plan["changes"][0]["path"], "notes/a.md", "{plan}");
    walks_off_this_thread(&root, "a share preview");
    let shared = eng
        .origin_share("brand", None, None, None, None, ShareActor::Owner)
        .await
        .unwrap();
    assert_eq!(shared["outcome"], "proposed", "{shared}");
    walks_off_this_thread(&root, "a share");
    eng.origin_withdraw("brand", None, true, ShareActor::Owner)
        .await
        .unwrap();
    walks_off_this_thread(&root, "a withdrawal");
    assert_eq!(local_changes(&eng).await, 0);
}

/// Waits until `root` was walked `count` times, by the log.
async fn walked(root: &Path, count: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while walk_log::peek(root) < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the walk never started");
}

/// A client that gives up drops its request, but the walk cannot be stopped.
/// The domain's origin lock stays with the walk, so the retry waits for it
/// instead of reading the same tree beside it.
#[tokio::test]
async fn a_dropped_request_keeps_the_lock_until_its_walk_ended() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _mock, root) = connected(tmp.path()).await;
    edit(&root, "notes/a.md", "edited here");

    for what in ["status", "discard", "preview", "share"] {
        walk_log::take(&root);
        let hold = walk_log::hold(&root);
        let dropped = tokio::spawn({
            let eng = eng.clone();
            async move {
                match what {
                    "status" => drop(local_changes(&eng).await),
                    "preview" => drop(preview(&eng).await),
                    "discard" => drop(
                        eng.discard_local_changes(
                            "brand",
                            &target("notes/a.md"),
                            &ShareActor::Owner,
                        )
                        .await,
                    ),
                    _ => drop(
                        eng.origin_share("brand", None, None, None, None, ShareActor::Owner)
                            .await,
                    ),
                }
            }
        });
        walked(&root, 1).await;
        dropped.abort();
        assert!(dropped.await.unwrap_err().is_cancelled(), "{what}");

        let retry = tokio::spawn({
            let eng = eng.clone();
            async move { local_changes(&eng).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!retry.is_finished(), "{what}: the retry waits");
        assert_eq!(
            walk_log::peek(&root),
            1,
            "{what}: the retry reads the tree beside the walk of the dropped request"
        );
        drop(hold);
        let counted = tokio::time::timeout(Duration::from_secs(20), retry)
            .await
            .expect("the lock goes with the walk")
            .unwrap();
        assert_eq!(counted, 1, "{what}: the dropped request changed nothing");
    }
}

/// Ages the domain's files past the moment a report will remember them.
fn settle(root: &Path, files: &[&str]) {
    let then = std::time::SystemTime::now() - Duration::from_secs(60);
    for rel in files {
        std::fs::File::options()
            .write(true)
            .open(root.join(rel))
            .unwrap()
            .set_modified(then)
            .unwrap();
    }
}

const FILES: [&str; 3] = ["MANIFEST.md", "notes/a.md", "notes/b.md"];

/// What makes a large domain's status fast: after the first, only the files
/// that moved are read again, and the answer is still right. The other reports
/// answer from the same memory, a preview reads every file.
#[tokio::test]
async fn a_later_report_reads_only_the_files_that_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _mock, root) = connected(tmp.path()).await;
    settle(&root, &FILES);
    let status = async || {
        walk_log::take_reads(&root);
        (local_changes(&eng).await, walk_log::take_reads(&root))
    };

    assert_eq!(status().await, (0, FILES.map(String::from).to_vec()));
    assert_eq!(status().await, (0, vec![]));

    edit(&root, "notes/a.md", "edited here");
    let edited = vec!["notes/a.md".to_string()];
    assert_eq!(status().await, (1, edited.clone()));
    let owner = ShareActor::Owner;
    eng.local_changes("brand", &owner).await.unwrap();
    assert_eq!(walk_log::take_reads(&root), edited);
    eng.local_change("brand", "notes/a.md", &owner, None)
        .await
        .unwrap();
    assert_eq!(walk_log::take_reads(&root), edited);

    preview(&eng).await;
    let read = walk_log::take_reads(&root);
    assert!(
        FILES.iter().all(|rel| read.iter().any(|r| r == rel)),
        "{read:?}"
    );
}

/// Makes the engine remember that the edited `notes/a.md` is still the team's
/// copy, and shows that a report falls for it. The edit has to keep the size,
/// or the size alone gives it away.
async fn remember_no_edit(eng: &Engine, root: &Path) {
    let team = crate::support::sha256_hex(&engram("A", "a", "the team's copy"));
    settle(root, &["notes/a.md"]);
    eng.digest_memory("brand")
        .expect("a walk made the memory")
        .plant("notes/a.md", &team);
    assert_eq!(local_changes(eng).await, 0, "the report believes it");
}

/// The memory can be wrong where a stat misses a rewrite. That may make a
/// count stale and nothing else: whatever sends, puts back or decides reads
/// the files, and the next report is right again.
#[tokio::test]
async fn a_wrong_digest_reaches_no_share_discard_or_review_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, mock, root) = connected(tmp.path()).await;
    edit(&root, "notes/a.md", "our own version");
    assert_eq!(local_changes(&eng).await, 1);

    remember_no_edit(&eng, &root).await;
    let refused = review(&eng).await.unwrap_err();
    assert!(refused.contains("notes/a.md"), "{refused}");
    assert_eq!(local_changes(&eng).await, 1, "the switch corrected it");

    remember_no_edit(&eng, &root).await;
    let plan = preview(&eng).await;
    assert_eq!(plan["changes"][0]["path"], "notes/a.md", "{plan}");
    assert_eq!(local_changes(&eng).await, 1, "the preview corrected it");

    remember_no_edit(&eng, &root).await;
    let gone = eng
        .discard_local_changes("brand", &target("notes/a.md"), &ShareActor::Owner)
        .await
        .unwrap();
    assert_eq!(
        gone["restored"],
        serde_json::json!(["notes/a.md"]),
        "{gone}"
    );
    assert_eq!(local_changes(&eng).await, 0);

    edit(&root, "notes/a.md", "another version");
    remember_no_edit(&eng, &root).await;
    let shared = eng
        .origin_share("brand", None, None, None, None, ShareActor::Owner)
        .await
        .unwrap();
    assert_eq!(shared["outcome"], "proposed", "{shared}");
    let commit = mock
        .branch_commit(shared["branch"].as_str().unwrap())
        .unwrap();
    assert_eq!(
        mock.commit_file(&commit, "notes/a.md").unwrap(),
        engram("A", "a", "another version")
    );
}

/// The memory goes with the domain: a folder connected again under the name is
/// read from the start.
#[tokio::test]
async fn a_removed_domain_leaves_no_memory() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _mock, _root) = connected(tmp.path()).await;
    local_changes(&eng).await;
    assert!(eng.digest_memory("brand").is_some());
    eng.domain_remove("brand").await.unwrap();
    assert!(eng.digest_memory("brand").is_none());
}
