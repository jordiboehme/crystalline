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
use crystalline_index::{Store, StoreLock, TursoStore};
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
    connect(&eng, &root).await;
    walk_log::take(&root);
    (Arc::new(eng), mock, root)
}

/// Connects `brand` at `root`.
async fn connect(eng: &Engine, root: &Path) {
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

/// The entry of `brand` in the daemon's own status.
async fn daemon_status(eng: &Engine) -> serde_json::Value {
    let status = eng.status_report().await.unwrap();
    let domains = status["origins"]["domains"].as_array().unwrap();
    assert_eq!(domains.len(), 1, "{status}");
    domains[0].clone()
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
    let (eng, _mock, root) = connected(tmp.path()).await;
    local_changes(&eng).await;
    assert!(eng.digest_memory("brand").is_some());
    assert_eq!(daemon_status(&eng).await["local_changes"], 0);
    eng.domain_remove("brand").await.unwrap();
    assert!(eng.digest_memory("brand").is_none());

    // The same folder under the same name, so only the removal can have
    // dropped the count.
    connect(&eng, &root).await;
    let entry = daemon_status(&eng).await;
    assert!(entry["local_changes"].is_null(), "{entry}");
    assert!(entry["local_changes_at"].is_null(), "{entry}");
}

/// A change list holds no lock a removal waits for, so its walk can end after
/// the domain is gone. Its count belongs to no domain then, and one connected
/// later under the name starts without a count.
#[tokio::test]
async fn a_walk_that_ends_after_the_removal_leaves_no_count() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _mock, root) = connected(tmp.path()).await;
    edit(&root, "notes/a.md", "edited here");
    let hold = walk_log::hold(&root);
    let listing = tokio::spawn({
        let eng = eng.clone();
        async move { eng.local_changes("brand", &ShareActor::Owner).await }
    });
    walked(&root, 1).await;
    eng.domain_remove("brand").await.unwrap();
    drop(hold);
    let _ = listing.await.unwrap();

    connect(&eng, &root).await;
    let entry = daemon_status(&eng).await;
    assert!(entry["local_changes"].is_null(), "{entry}");
}

/// A status asks GitHub before it walks. A change list that walks in between
/// has seen less than the status, however long GitHub took.
#[tokio::test]
async fn a_slow_probe_does_not_make_the_count_after_it_an_old_one() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, mock, root) = connected(tmp.path()).await;
    let probe = mock.hold_next("branch_head");
    let status = tokio::spawn({
        let eng = eng.clone();
        async move { local_changes(&eng).await }
    });
    probe.reached.notified().await;
    edit(&root, "notes/a.md", "edited here");
    eng.local_changes("brand", &ShareActor::Owner)
        .await
        .unwrap();
    assert_eq!(daemon_status(&eng).await["local_changes"], 1);

    edit(&root, "notes/b.md", "edited here too");
    probe.release.notify_one();
    assert_eq!(status.await.unwrap(), 2);
    assert_eq!(daemon_status(&eng).await["local_changes"], 2);
}

/// `crystalline status` on a very large domain has to answer at once, so the
/// daemon's status reads the saved origin state and never the folder.
#[tokio::test]
async fn the_daemon_status_walks_no_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _mock, root) = connected(tmp.path()).await;
    walk_log::take(&root);
    walk_log::take_reads(&root);

    let entry = daemon_status(&eng).await;
    assert_eq!(walk_log::peek(&root), 0);
    assert_eq!(walk_log::take_reads(&root), Vec::<String>::new());
    let keys = entry.as_object().unwrap();
    for key in ["local_changes", "local_changes_at"] {
        assert!(keys.contains_key(key), "{key} is there: {entry}");
        assert!(entry[key].is_null(), "nothing has counted yet: {entry}");
    }
}

#[tokio::test]
async fn the_daemon_status_shows_the_count_of_the_last_walk() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _mock, root) = connected(tmp.path()).await;
    edit(&root, "notes/a.md", "edited here");
    assert_eq!(local_changes(&eng).await, 1);
    let entry = daemon_status(&eng).await;
    assert_eq!(entry["local_changes"], 1, "{entry}");
    let at = entry["local_changes_at"].as_str().expect("a time");
    assert!(crystalline_core::time::parse_rfc3339(at).is_some(), "{at}");

    edit(&root, "notes/b.md", "edited here too");
    walk_log::take(&root);
    assert_eq!(daemon_status(&eng).await["local_changes"], 1);
    assert_eq!(walk_log::peek(&root), 0);

    assert_eq!(local_changes(&eng).await, 2);
    assert_eq!(daemon_status(&eng).await["local_changes"], 2);
}

#[tokio::test]
async fn the_daemon_status_does_not_wait_for_a_walk() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _mock, root) = connected(tmp.path()).await;
    assert_eq!(local_changes(&eng).await, 0);
    edit(&root, "notes/a.md", "edited here");
    walk_log::take(&root);

    let hold = walk_log::hold(&root);
    let walking = tokio::spawn({
        let eng = eng.clone();
        async move { local_changes(&eng).await }
    });
    walked(&root, 1).await;
    let entry = tokio::time::timeout(Duration::from_secs(5), daemon_status(&eng))
        .await
        .expect("the status waits for the walk");
    assert_eq!(entry["local_changes"], 0, "the last count: {entry}");
    assert!(!walking.is_finished());
    drop(hold);
    assert_eq!(walking.await.unwrap(), 1);
    assert_eq!(daemon_status(&eng).await["local_changes"], 1);
}

#[tokio::test]
async fn a_change_list_counts_for_the_status_too() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _mock, root) = connected(tmp.path()).await;
    edit(&root, "notes/a.md", "edited here");
    eng.local_changes("brand", &ShareActor::Owner)
        .await
        .unwrap();
    assert_eq!(daemon_status(&eng).await["local_changes"], 1);
}

/// The engine after a restart: the same folder, config and origin state, and
/// `store` as its index.
fn restarted_on(
    eng: &Engine,
    mock: &Arc<MockProvider>,
    tmp: &Path,
    store: Arc<StoreLock<dyn Store>>,
) -> Engine {
    Engine::new(store, eng.config(), None, Some(tmp.join("config.yaml")))
        .with_origin_provider(mock.clone())
        .with_origins_dir(tmp.join("origins"))
        .with_state_dir(tmp.to_path_buf())
}

fn restarted(eng: &Engine, mock: &Arc<MockProvider>, tmp: &Path) -> Engine {
    restarted_on(eng, mock, tmp, eng.store())
}

/// The engine over an index made from the files as they are now, so that its
/// rows carry the times [`settle`] gave them: a sync leaves the row of a file
/// that was only touched as it is.
async fn indexed_anew(eng: &Engine, mock: &Arc<MockProvider>, tmp: &Path) -> Engine {
    let store = TursoStore::open_in_memory().await.unwrap();
    let eng = restarted_on(eng, mock, tmp, Arc::new(StoreLock::new(store)));
    eng.sync(Some("brand")).await.unwrap();
    eng
}

/// The local changes the next status counts and the files it reads for it.
async fn status(eng: &Engine, root: &Path) -> (u64, Vec<String>) {
    walk_log::take_reads(root);
    (local_changes(eng).await, walk_log::take_reads(root))
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot much of a picture";

/// A domain in a sub folder of its repository with a file of every kind that
/// has a row of its own, and one that has none.
async fn connected_with_every_kind(tmp: &Path) -> (Engine, Arc<MockProvider>, PathBuf) {
    let mock = Arc::new(MockProvider::new());
    let commit = mock.add_commit(commit_files(&[
        ("docs/MANIFEST.md", manifest()),
        ("docs/notes/a.md", engram("A", "a", "the team's copy")),
        ("docs/reflections/r.md", engram("R", "r", "an engram here")),
        ("docs/assets/deep/flow.png", PNG.to_vec()),
        ("docs/tools/run.py", b"print(1)\n".to_vec()),
    ]));
    mock.set_branch("main", &commit);
    let root = tmp.join("brand-knowledge");
    let (config, origins) = (tmp.join("config.yaml"), tmp.join("origins"));
    let eng = engine_with(&config, &origins, mock.clone(), true, false).await;
    eng.origin_add(
        "acme/brand-knowledge",
        Some("brand"),
        Some("docs"),
        None,
        Some(root.to_str().unwrap()),
        None,
    )
    .await
    .unwrap();
    // Not from the team: a pull would write it with other line endings.
    let crlf = String::from_utf8(engram("C", "c", "written on Windows")).unwrap();
    std::fs::write(root.join("notes/c.md"), crlf.replace('\n', "\r\n")).unwrap();
    settle(
        &root,
        &[
            "MANIFEST.md",
            "notes/a.md",
            "notes/c.md",
            "reflections/r.md",
            "assets/deep/flow.png",
            "tools/run.py",
        ],
    );
    (indexed_anew(&eng, &mock, tmp).await, mock, root)
}

/// The first status after a start takes from the index what a sync recorded,
/// and reads only what has no row.
#[tokio::test]
async fn the_first_status_after_a_restart_reads_no_indexed_file() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, mock, root) = connected_with_every_kind(tmp.path()).await;
    let eng = restarted(&eng, &mock, tmp.path());
    let unindexed = vec!["tools/run.py".to_string()];
    assert_eq!(status(&eng, &root).await, (1, unindexed));
    assert_eq!(status(&eng, &root).await, (1, vec![]));

    // Every other report asks the index as well.
    let owner = ShareActor::Owner;
    let eng = restarted(&eng, &mock, tmp.path());
    eng.local_changes("brand", &owner).await.unwrap();
    let read = walk_log::take_reads(&root);
    // The listing opens the changed file itself, outside the walk's log.
    assert_eq!(read, ["tools/run.py"]);
}

#[tokio::test]
async fn after_a_restart_an_edited_or_touched_file_is_read() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, mock, root) = connected_with_every_kind(tmp.path()).await;
    // The same length, so that only the time tells.
    edit(&root, "notes/a.md", "the TEAM's copy");
    let touched = std::time::SystemTime::now() - Duration::from_secs(50);
    std::fs::File::options()
        .write(true)
        .open(root.join("assets/deep/flow.png"))
        .unwrap()
        .set_modified(touched)
        .unwrap();
    let eng = restarted(&eng, &mock, tmp.path());
    let read = ["assets/deep/flow.png", "notes/a.md", "tools/run.py"];
    assert_eq!(
        status(&eng, &root).await,
        (2, read.map(String::from).to_vec())
    );
}

/// The folder's spelling on disk is the one a walk names its files by, while
/// the rows say `assets/`.
#[tokio::test]
async fn an_attachment_is_known_under_the_folders_own_spelling() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, mock, root) = connected_with_every_kind(tmp.path()).await;
    std::fs::rename(root.join("assets"), root.join("assets.tmp")).unwrap();
    std::fs::rename(root.join("assets.tmp"), root.join("Assets")).unwrap();
    let folds = root.join("assets").exists();
    let eng = indexed_anew(&eng, &mock, tmp.path()).await;
    let eng = restarted(&eng, &mock, tmp.path());
    let (_, read) = status(&eng, &root).await;
    if folds {
        assert_eq!(read, ["tools/run.py"]);
        return;
    }
    // Here `Assets` is an ordinary folder without rows. With `assets` beside
    // it, a row says too little about whose it is, so both are read.
    assert_eq!(read, ["Assets/deep/flow.png", "tools/run.py"]);
    std::fs::create_dir_all(root.join("assets/deep")).unwrap();
    std::fs::write(root.join("assets/deep/flow.png"), PNG).unwrap();
    settle(&root, &["assets/deep/flow.png"]);
    let eng = indexed_anew(&eng, &mock, tmp.path()).await;
    let eng = restarted(&eng, &mock, tmp.path());
    assert_eq!(
        status(&eng, &root).await.1,
        [
            "Assets/deep/flow.png",
            "assets/deep/flow.png",
            "tools/run.py"
        ]
    );
}

/// Rows the engine writes beside a file it wrote itself are as good as the
/// sync's.
#[tokio::test]
async fn files_the_engine_wrote_are_known_after_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, mock, root) = connected(tmp.path()).await;
    let written: crystalline_service::params::WriteParams =
        serde_json::from_value(serde_json::json!({
            "domain": "brand", "title": "New", "folder": "notes",
            "content": "one\r\ntwo\r\n", "tags": ["test"],
        }))
        .unwrap();
    eng.write_engram(&written).await.unwrap();
    let edited: crystalline_service::params::EditParams =
        serde_json::from_value(serde_json::json!({
            "domain": "brand", "identifier": "a", "operation": "append", "content": "more",
        }))
        .unwrap();
    eng.edit_engram(&edited).await.unwrap();
    let before = std::fs::read(root.join("notes/b.md")).unwrap();
    let saved = crystalline_service::params::SaveParams {
        domain: "brand".into(),
        identifier: "b".into(),
        content: String::from_utf8(engram("B", "b", "saved here"))
            .unwrap()
            .replace('\n', "\r\n"),
        expected_checksum: crate::support::sha256_hex(&before),
    };
    eng.save_engram(&saved, &Scope::Unrestricted).await.unwrap();
    eng.attachment_write_as(
        "brand",
        "assets/flow.png",
        PNG.to_vec(),
        &Scope::Unrestricted,
    )
    .await
    .unwrap();

    {
        let store = eng.store();
        let store = store.lock().await;
        let id = store.domain_id("brand").await.unwrap().unwrap();
        let mut rows = std::collections::BTreeMap::new();
        for (path, stamp) in store.file_stamps(id).await.unwrap() {
            rows.insert(path, (stamp.size, stamp.sha256));
        }
        for row in store.list_attachments(id).await.unwrap() {
            rows.insert(row.path, (row.size, row.sha256));
        }
        assert_eq!(rows.len(), 5, "{rows:?}");
        for (path, row) in rows {
            let bytes = std::fs::read(root.join(&path)).unwrap();
            let on_disk = (bytes.len() as u64, crate::support::sha256_hex(&bytes));
            assert_eq!(row, on_disk, "{path}");
        }
    }

    // Past the moment in which a file counts as changed just now.
    tokio::time::sleep(Duration::from_millis(3100)).await;
    let eng = restarted(&eng, &mock, tmp.path());
    // A file that differs from the team's copy is opened on every status, to
    // see whether only its line endings do.
    let compared = ["notes/a.md", "notes/b.md"].map(String::from).to_vec();
    assert_eq!(status(&eng, &root).await, (4, compared.clone()));
    assert_eq!(status(&eng, &root).await, (4, compared));
    let plan = preview(&eng).await;
    assert_eq!(plan["changes"].as_array().unwrap().len(), 4, "{plan}");
    assert!(!walk_log::take_reads(&root).is_empty());
    assert_eq!(
        status(&eng, &root).await.0,
        4,
        "every file read says so too"
    );
}

/// A row that is wrong, here because of a rewrite within its second and of
/// its length, which the sync misses too, may make a report wrong. A share,
/// its preview, a discard and the review switch are the first thing the
/// engine does after its start here, and none of them believes it.
#[tokio::test]
async fn a_wrong_row_reaches_no_share_discard_or_review_switch() {
    for what in ["review", "preview", "discard", "share"] {
        let tmp = tempfile::tempdir().unwrap();
        let (eng, mock, root) = connected(tmp.path()).await;
        settle(&root, &FILES);
        let eng = indexed_anew(&eng, &mock, tmp.path()).await;
        let stat = std::fs::metadata(root.join("notes/a.md")).unwrap();
        edit(&root, "notes/a.md", "the TEAM's copy");
        std::fs::File::options()
            .write(true)
            .open(root.join("notes/a.md"))
            .unwrap()
            .set_modified(stat.modified().unwrap())
            .unwrap();
        eng.sync(Some("brand")).await.unwrap();
        let fooled = restarted(&eng, &mock, tmp.path());
        assert_eq!(status(&fooled, &root).await, (0, vec![]), "a report");

        // Both with the seed taken by a report before and without any.
        for eng in [fooled, restarted(&eng, &mock, tmp.path())] {
            match what {
                "review" => {
                    let refused = review(&eng).await.unwrap_err();
                    assert!(refused.contains("notes/a.md"), "{refused}");
                }
                "preview" => {
                    let plan = preview(&eng).await;
                    assert_eq!(plan["changes"][0]["path"], "notes/a.md", "{plan}");
                }
                "discard" => {
                    let gone = eng
                        .discard_local_changes("brand", &target("notes/a.md"), &ShareActor::Owner)
                        .await
                        .unwrap();
                    assert_eq!(gone["restored"], serde_json::json!(["notes/a.md"]));
                    break;
                }
                _ => {
                    let shared = eng
                        .origin_share("brand", None, None, None, None, ShareActor::Owner)
                        .await
                        .unwrap();
                    assert_eq!(shared["outcome"], "proposed", "{shared}");
                    break;
                }
            }
            assert_eq!(local_changes(&eng).await, 1, "{what} corrected it");
        }
    }
}

/// On a shared database the rows follow the files of the instance that hosts
/// the domain. Another one with a folder of its own reads its files.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn an_instance_that_does_not_host_the_domain_reads_its_files() {
    let Some(schema) = crate::support::scratch_schema("digest_seeds") else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let (eng, mock, root) = connected(tmp.path()).await;
    settle(&root, &FILES);
    let store = crystalline_index::PostgresStore::open_in_schema(
        &crate::support::pg_url().unwrap(),
        schema.name(),
    )
    .await
    .unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let on = |id: &str| {
        restarted_on(&eng, &mock, tmp.path(), store.clone()).with_instance_id(id.to_string())
    };
    on("host").sync(Some("brand")).await.unwrap();

    let every = FILES.map(String::from).to_vec();
    assert_eq!(status(&on("host"), &root).await, (0, vec![]));
    assert_eq!(status(&on("other"), &root).await, (0, every.clone()));
    let nameless = restarted_on(&eng, &mock, tmp.path(), store.clone());
    assert_eq!(status(&nameless, &root).await, (0, every));
}
