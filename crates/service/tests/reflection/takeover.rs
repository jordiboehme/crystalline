//! An admin makes this server the Reflection home of a GitHub-connected
//! domain: the home changes on GitHub first, then the folder is replaced by
//! the backup, with the old folder kept. No page is lost, and no server
//! writes over another one's backup unseen.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crystalline_core::config::{BackupSources, ReflectionConfig};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_remote::provider::ProposalState;
use crystalline_remote::reflections_backup::{BACKUP_BRANCH, BackupOutcome};
use crystalline_service::collab::session::{CollabSessions, Joined};
use crystalline_service::engine::REFUSED_RESTORING;
use crystalline_service::{
    BackupChoice, ConfirmedTakeover, Engine, Scope, ShareActor, TakeoverMode,
};
use serde_json::{Value, json};

use crate::docs::{agent, person, write};
use crate::fixture::{engram, manifest};
use crate::restore::{
    BACKED_UP, HOME, Instance, OTHER, OVERVIEW, OWN, REPO, first_home, instance, main_tree,
};
use crate::support::MockProvider;

mod evolve_home;
mod evolve_home_rest;
mod rest;

/// This server's own older copy of a page the backup has too.
const OLD_OVERVIEW: &str = "# Overview\n\nAn old copy.\n\n## Night\n<!-- r:bbbb2222 -->\n\nOld.\n";
const FIVE_MIB: usize = 5 * 1024 * 1024;

type Tree = BTreeMap<String, Vec<u8>>;

/// Every file under `folder`, hidden ones included.
fn tree(folder: &Path) -> Tree {
    fn walk(base: &Path, dir: &Path, out: &mut Tree) {
        for entry in std::fs::read_dir(dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = crystalline_core::slash_rel(base, &path);
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = Tree::new();
    walk(folder, folder, &mut out);
    out
}

/// The files of `tree` a backup carries.
fn visible(tree: Tree) -> Vec<String> {
    tree.into_keys().filter(|p| !p.starts_with('.')).collect()
}

/// The MANIFEST of `home` with `extra` lines.
fn manifest_of(home: &str, extra: &str) -> Vec<u8> {
    manifest(&format!("reflection: on\nreflection_home: {home}\n{extra}")).into_bytes()
}

/// `main` with a MANIFEST that names `home` and holds `extra`.
fn forge_with(home: &str, extra: &str) -> Arc<MockProvider> {
    let mock = Arc::new(MockProvider::new());
    let mut files = main_tree(home);
    files.insert("MANIFEST.md".into(), manifest_of(home, extra));
    let head = mock.add_commit(files);
    mock.set_branch("main", &head);
    mock
}

fn text(mock: &MockProvider, branch: &str, path: &str) -> String {
    let head = mock.branch_commit(branch).unwrap();
    String::from_utf8(mock.commit_file(&head, path).unwrap()).unwrap()
}

/// Merge the pull request from `branch` into `main`.
fn merge(mock: &MockProvider, number: u64, branch: &str) {
    let head = mock.branch_commit(branch).unwrap();
    mock.set_branch("main", &head);
    mock.set_proposal_state(number, ProposalState::Merged);
}

/// The one branch a takeover made that is on GitHub now.
fn takeover_branch(b: &Instance) -> String {
    record(b)["branch"].as_str().unwrap().to_string()
}

fn record_file(b: &Instance) -> PathBuf {
    b.state_dir().join("reflections-takeover.json")
}

fn record(b: &Instance) -> Value {
    serde_json::from_slice(&std::fs::read(record_file(b)).unwrap()).unwrap()
}

/// Write `pairs` into the record as a crash would have left them.
fn patch_record(b: &Instance, pairs: Value) {
    let mut now = record(b);
    for (key, value) in pairs.as_object().unwrap() {
        now[key] = value.clone();
    }
    std::fs::write(record_file(b), now.to_string()).unwrap();
}

fn marker(b: &Instance) -> PathBuf {
    b.state_dir().join("reflections-restore.pending")
}

/// The copy of the old folder the status names.
fn set_aside(status: &Value) -> Tree {
    let path = status["set_aside"]
        .as_str()
        .unwrap_or_else(|| panic!("{status}"));
    tree(&Path::new(path).join("reflections"))
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(7200)
}

impl Instance {
    fn folder(&self) -> PathBuf {
        self.root().join("reflections")
    }

    fn put(&self, inner: &str, text: &str) {
        let path = self.folder().join(inner);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn page(&self, inner: &str) -> String {
        std::fs::read_to_string(self.folder().join(inner)).unwrap()
    }

    fn local_manifest(&self) -> String {
        std::fs::read_to_string(self.root().join("MANIFEST.md")).unwrap()
    }

    async fn start(&self) -> Value {
        self.try_start().await.unwrap()
    }

    async fn try_start(&self) -> Result<Value, String> {
        self.eng
            .start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .map_err(|e| e.to_string())
    }

    async fn status(&self) -> Value {
        self.eng.reflection_takeover_status("eng").await.unwrap()
    }

    /// The daemon's restore pass, long after every wait.
    async fn pass(&self) -> Value {
        self.eng.reflection_restore_tick(later()).await;
        self.status().await
    }

    async fn pull(&self) {
        self.eng
            .origin_update(Some("eng"), &Scope::Unrestricted)
            .await
            .unwrap();
    }

    async fn resolve(&self, choice: BackupChoice) -> Value {
        self.eng
            .resolve_reflection_backup("eng", choice)
            .await
            .unwrap()
    }
}

/// The old home backed up, and a second server connected with an own page
/// and an old copy of `overview.md` in its folder.
async fn new_server(tmp: &Path, mock: &Arc<MockProvider>) -> Instance {
    first_home(tmp, mock).await;
    let b = instance(&tmp.join("b"), mock.clone(), OTHER).await;
    b.connect().await;
    b.put("own.md", OWN);
    b.put("overview.md", OLD_OVERVIEW);
    b.eng.sync(None).await.unwrap();
    b
}

/// The same server after its daemon was started again.
async fn restarted(b: Instance, mock: &Arc<MockProvider>) -> Instance {
    let dir = b.dir.clone();
    drop(b);
    instance(&dir, mock.clone(), OTHER).await
}

/// `b` serves exactly the backup, and its old folder is set aside.
async fn assert_taken_over(b: &Instance) -> Value {
    let status = b.status().await;
    assert_eq!(status["step"], "done", "{status}");
    assert_eq!(status["last_error"], Value::Null, "{status}");
    assert_eq!(b.state().await, "on");
    assert_eq!(visible(tree(&b.folder())), BACKED_UP);
    assert!(b.page("overview.md").contains("harbour"));
    assert!(!marker(b).exists());
    let copy = set_aside(&status);
    assert_eq!(copy["own.md"], OWN.as_bytes());
    assert_eq!(copy["overview.md"], OLD_OVERVIEW.as_bytes());
    status
}

#[tokio::test]
async fn a_direct_takeover_moves_the_home_and_brings_the_reflection_back() {
    let tmp = tempfile::tempdir().unwrap();
    let extra = format!("sharing: direct\nevolve_home: {HOME}\n");
    let mock = forge_with(HOME, &extra);
    let b = new_server(tmp.path(), &mock).await;
    let main = mock.branch_commit("main").unwrap();
    let backup = mock.branch_commit(BACKUP_BRANCH).unwrap();

    let offered = b.status().await;
    assert_eq!(offered["step"], "none", "{offered}");
    assert_eq!(offered["mode"], "take_over");
    assert_eq!(offered["refusal"], Value::Null);
    let preview = b.eng.reflection_takeover_preview("eng").await.unwrap();
    assert_eq!(preview["home"], HOME, "{preview}");
    assert_eq!(preview["new_home"], OTHER);
    assert_eq!(preview["evolve_moves"], true);
    assert_eq!(preview["evolve_home"], HOME);
    assert_eq!(preview["files"], 4);
    assert_eq!(preview["only_here"], json!(["own.md"]));
    assert_eq!(preview["differs"], json!(["overview.md"]));
    assert_eq!(preview["too_large"], json!([]));
    assert_eq!(preview["direct"], true);
    assert_eq!(mock.branch_commit("main").unwrap(), main, "nothing written");

    b.start().await;
    let status = assert_taken_over(&b).await;
    assert_eq!(status["old_home"], HOME, "{status}");
    assert_eq!(status["files"], 4);
    assert_eq!(status["mode"], "restore");
    assert!(status["finished_at"].is_string(), "{status}");

    // One commit with the MANIFEST alone, and no pull request.
    let head = mock.branch_commit("main").unwrap();
    assert_eq!(mock.commit_parents(&head), Some(vec![main.clone()]));
    let named = text(&mock, "main", "MANIFEST.md");
    assert!(
        named.contains(&format!("reflection_home: {OTHER}")),
        "{named}"
    );
    assert!(named.contains(&format!("evolve_home: {OTHER}")), "{named}");
    assert!(!named.contains(HOME), "{named}");
    assert_eq!(b.local_manifest(), named);
    assert_eq!(
        mock.commit_file(&head, "runbooks/deploy.md"),
        mock.commit_file(&main, "runbooks/deploy.md")
    );
    assert_eq!(mock.proposal_body(1), None);

    // Indexed, and the backup finds nothing to do.
    let read = b
        .eng
        .read_reflection("eng", "overview.md", &person())
        .await
        .unwrap();
    assert!(read.to_string().contains("harbour"), "{read}");
    let again = b.back_up().await;
    assert!(
        matches!(again.as_slice(), [(_, Ok(BackupOutcome::NothingToBackUp))]),
        "{again:?}"
    );
    assert_eq!(mock.branch_commit(BACKUP_BRANCH), Some(backup));
}

#[tokio::test]
async fn another_or_no_evolve_home_stays_as_it_is() {
    const THIRD: &str = "https://third.example.com";
    for (line, value) in [
        (format!("evolve_home: {THIRD}\n"), json!(THIRD)),
        (String::new(), Value::Null),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, &format!("sharing: direct\n{line}"));
        let b = new_server(tmp.path(), &mock).await;
        let preview = b.eng.reflection_takeover_preview("eng").await.unwrap();
        assert_eq!(preview["evolve_moves"], false, "{preview}");
        assert_eq!(preview["evolve_home"], value);
        b.start().await;
        assert_taken_over(&b).await;
        let named = text(&mock, "main", "MANIFEST.md");
        assert_eq!(named.contains("evolve_home"), !line.is_empty(), "{named}");
        assert!(named.contains(&line), "{named}");
    }
}

#[tokio::test]
async fn a_domain_that_shares_by_pull_request_restores_after_the_merge() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let before = tree(&b.folder());
    let status = b.start().await;
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(status["number"], 1);
    assert!(status["url"].is_string(), "{status}");
    assert!(status["next_try"].is_string(), "{status}");
    let body = mock.proposal_body(1).unwrap();
    assert!(body.contains(OTHER), "{body}");
    let branch = takeover_branch(&b);

    let waiting = b.pass().await;
    assert_eq!(waiting["step"], "waiting_merge", "{waiting}");
    assert_eq!(b.state().await, "elsewhere");
    assert_eq!(tree(&b.folder()), before, "nothing is replaced yet");
    assert!(!marker(&b).exists());

    // The ordinary pull sees the merge.
    merge(&mock, 1, &branch);
    b.pull().await;
    assert_taken_over(&b).await;
    b.eng
        .reflection_restore_tick(later() + Duration::from_secs(3600))
        .await;
    assert_eq!(mock.branch_commit(&branch), None, "our branch is tidied up");
}

#[tokio::test]
async fn the_pass_asks_about_the_pull_request_at_most_every_five_minutes() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    let started = Instant::now();
    mock.set_proposal_state(1, ProposalState::Declined);
    b.eng
        .reflection_restore_tick(started + Duration::from_secs(290))
        .await;
    assert_eq!(b.status().await["step"], "waiting_merge");
    b.eng
        .reflection_restore_tick(started + Duration::from_secs(301))
        .await;
    assert_eq!(b.status().await["step"], "declined");
}

#[tokio::test]
async fn a_closed_pull_request_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let (before, manifest) = (tree(&b.folder()), b.local_manifest());
    b.start().await;
    let branch = takeover_branch(&b);
    mock.set_proposal_state(1, ProposalState::Declined);
    let status = b.pass().await;
    assert_eq!(status["step"], "declined", "{status}");
    assert_eq!(status["mode"], "take_over", "it is offered again");
    assert_eq!(tree(&b.folder()), before);
    assert_eq!(b.local_manifest(), manifest);
    assert_eq!(b.state().await, "elsewhere");
    assert_eq!(mock.branch_commit(&branch), None);

    // A new start is a new pull request from a new branch.
    let again = b.start().await;
    assert_eq!(again["step"], "waiting_merge", "{again}");
    assert_ne!(takeover_branch(&b), branch);
}

#[tokio::test]
async fn a_waiting_takeover_can_be_cancelled_until_it_is_merged() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let cancel = async |b: &Instance| {
        b.eng
            .cancel_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .map_err(|e| e.to_string())
    };
    let refused = cancel(&b).await.unwrap_err();
    assert!(refused.contains("nothing to cancel"), "{refused}");

    assert_eq!(b.status().await["can_cancel"], false);

    let status = b.start().await;
    assert_eq!(status["can_cancel"], true, "{status}");
    let branch = takeover_branch(&b);
    let status = cancel(&b).await.unwrap();
    assert_eq!(status["step"], "declined", "{status}");
    assert_eq!(status["can_cancel"], false, "{status}");
    assert_eq!(mock.branch_commit(&branch), None);
    assert!(mock.calls().iter().any(|c| c.starts_with("close_proposal")));

    b.start().await;
    merge(&mock, 2, &takeover_branch(&b));
    let refused = cancel(&b).await.unwrap_err();
    assert!(refused.contains("on GitHub already"), "{refused}");
    assert!(
        refused.contains("crystalline reflect restore --skip eng"),
        "{refused}"
    );
    assert_eq!(b.pass().await["step"], "done");
}

#[tokio::test]
async fn a_takeover_that_could_not_reach_github_can_be_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    mock.set_offline_writes(true);
    let status = b.start().await;
    assert_eq!(status["step"], "changing_home");
    assert_eq!(status["can_cancel"], true, "{status}");
    mock.set_offline_writes(false);
    let status = b
        .eng
        .cancel_reflection_takeover("eng", ShareActor::Owner, "owner")
        .await
        .unwrap();
    assert_eq!(status["step"], "declined", "{status}");
    assert_eq!(status["last_error"], Value::Null);
    assert_eq!(b.pass().await["step"], "declined");
    assert_eq!(mock.proposal_body(1), None);
}

#[tokio::test]
async fn a_missing_or_empty_backup_is_refused() {
    for empty in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "sharing: direct\n");
        if empty {
            let other = mock.add_commit(BTreeMap::from([(
                "elsewhere/reflections/a.md".to_string(),
                b"# A\n".to_vec(),
            )]));
            mock.set_branch(BACKUP_BRANCH, &other);
        }
        let b = instance(&tmp.path().join("b"), mock.clone(), OTHER).await;
        b.connect().await;
        b.put("own.md", OWN);
        let main = mock.branch_commit("main");
        for refused in [
            b.try_start().await.unwrap_err(),
            b.eng
                .reflection_takeover_preview("eng")
                .await
                .unwrap_err()
                .to_string(),
        ] {
            assert!(refused.contains("holds no backup"), "{refused}");
        }
        assert_eq!(mock.branch_commit("main"), main);
        assert_eq!(b.page("own.md"), OWN);
        assert!(!record_file(&b).exists());
    }
}

#[tokio::test]
async fn an_unshared_manifest_edit_stays_here() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let edited = b
        .local_manifest()
        .replace("- Route here for eng questions", "- Route here at night");
    std::fs::write(b.root().join("MANIFEST.md"), &edited).unwrap();
    b.eng.sync(None).await.unwrap();
    b.start().await;
    assert_taken_over(&b).await;
    assert!(!text(&mock, "main", "MANIFEST.md").contains("at night"));
    let local = b.local_manifest();
    assert!(local.contains("- Route here at night"), "{local}");
    assert!(
        local.contains(&format!("reflection_home: {OTHER}")),
        "{local}"
    );
}

#[tokio::test]
async fn a_manifest_conflict_stops_the_takeover_before_the_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let before = tree(&b.folder());
    let edited = b.local_manifest().replace(HOME, "https://mine.example.com");
    std::fs::write(b.root().join("MANIFEST.md"), &edited).unwrap();
    let status = b.start().await;
    assert_eq!(status["step"], "changing_home", "{status}");
    let error = status["last_error"].as_str().unwrap();
    assert!(error.contains("sync conflict"), "{status}");
    assert_eq!(tree(&b.folder()), before);
    assert!(!marker(&b).exists());

    // Resolved with the text from GitHub, it goes on.
    b.eng
        .origin_resolve(
            "eng",
            "MANIFEST.md",
            Some("theirs"),
            None,
            ShareActor::Owner,
        )
        .await
        .unwrap();
    b.pass().await;
    b.pass().await;
    assert_taken_over(&b).await;
}

#[tokio::test]
async fn a_refused_direct_commit_becomes_a_pull_request_and_is_remembered() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    mock.protect_branch("main", "Changes must be made through a pull request.");
    let b = new_server(tmp.path(), &mock).await;
    assert_eq!(b.start().await["step"], "waiting_merge");
    let tries = |mock: &MockProvider| {
        let calls = mock.calls();
        let main = calls.iter().filter(|c| c.starts_with("update_branch:main"));
        main.count()
    };
    assert_eq!(tries(&mock), 1, "{:?}", mock.calls());
    mock.set_proposal_state(1, ProposalState::Declined);
    b.pass().await;
    let preview = b.eng.reflection_takeover_preview("eng").await.unwrap();
    assert_eq!(preview["direct"], false, "{preview}");
    assert_eq!(b.start().await["step"], "waiting_merge");
    assert_eq!(tries(&mock), 1, "main is not tried again");
}

/// Every reason of the design a test of one server can set up; the archived
/// repository is in the `origins` binary, the shared database below.
#[tokio::test]
async fn every_reason_against_a_takeover_is_a_sentence() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let main = mock.branch_commit("main");
    let config = b.dir.join("config.yaml");
    let whole = std::fs::read_to_string(&config).unwrap();
    let reopen = async |edit: &dyn Fn(&mut crystalline_core::config::GlobalConfig),
                        read_only: bool| {
        let mut cfg: crystalline_core::config::GlobalConfig =
            crystalline_core::config::load_yaml(&config).unwrap();
        edit(&mut cfg);
        let store = TursoStore::open_in_memory().await.unwrap();
        let eng = Engine::new(
            Arc::new(StoreLock::new(store)),
            cfg,
            None,
            Some(config.clone()),
        )
        .with_origin_provider(mock.clone())
        .with_origins_dir(b.dir.join("origins"))
        .with_state_dir(b.dir.clone());
        eng.sync(None).await.unwrap();
        let eng = if read_only {
            eng.with_read_only(true)
        } else {
            eng
        };
        Instance {
            eng: Arc::new(eng),
            dir: b.dir.clone(),
        }
    };
    let assert_refused = async |b: &Instance, says: &str| {
        let status = b.status().await;
        let refusal = status["refusal"].as_str().unwrap_or_default();
        assert!(refusal.contains(says), "{says}: {status}");
        assert_eq!(b.try_start().await.unwrap_err(), refusal);
        let preview = b.eng.reflection_takeover_preview("eng").await;
        assert_eq!(preview.unwrap_err().to_string(), refusal);
        assert!(!record_file(b).exists());
    };

    let off = reopen(
        &|cfg| cfg.github.as_mut().unwrap().enabled = Some(false),
        false,
    )
    .await;
    assert_refused(&off, "GitHub collaboration is not enabled").await;
    let nameless = reopen(
        &|cfg| cfg.service.as_mut().unwrap().public_url = None,
        false,
    )
    .await;
    assert_refused(&nameless, "service.public_url").await;
    let reader = reopen(&|_| {}, true).await;
    assert_refused(&reader, "read-only").await;
    let mut cfg: crystalline_core::config::GlobalConfig =
        crystalline_core::config::load_yaml(&config).unwrap();
    cfg.service.get_or_insert_with(Default::default);
    let unconnected = Instance {
        eng: Arc::new({
            let store = TursoStore::open_in_memory().await.unwrap();
            let eng = Engine::new(
                Arc::new(StoreLock::new(store)),
                cfg,
                None,
                Some(config.clone()),
            )
            .with_token_store_dir(tmp.path().join("tokens"))
            .with_origins_dir(b.dir.join("origins"))
            .with_state_dir(b.dir.clone());
            eng.sync(None).await.unwrap();
            eng
        }),
        dir: b.dir.clone(),
    };
    assert_refused(&unconnected, "Not connected to GitHub").await;
    std::fs::write(&config, whole).unwrap();

    // A read-only domain.
    let manifest = b.local_manifest();
    let set = |lines: &str| {
        let with = manifest.replacen("reflection: on\n", lines, 1);
        std::fs::write(b.root().join("MANIFEST.md"), with).unwrap();
    };
    set("reflection: on\nread_only: on\n");
    assert_refused(&b, "'eng' is read-only").await;

    // Switched off, neither is offered.
    set("reflection: off\n");
    let status = b.status().await;
    assert_eq!(status["mode"], Value::Null, "{status}");
    assert_eq!(status["refusal"], Value::Null, "{status}");
    assert!(b.try_start().await.unwrap_err().contains("not connected"));
    set("reflection: on\n");

    // Engrams that wait to move out, met by a new index.
    b.put("plan.md", &engram("Plan", "reflections/plan", "- [fact] x"));
    let holds = reopen(&|_| {}, false).await;
    assert_refused(&holds, "still holds engrams").await;
    std::fs::remove_file(b.folder().join("plan.md")).unwrap();

    // An open sync conflict.
    let head = mock.add_commit(BTreeMap::from([
        ("MANIFEST.md".to_string(), manifest.clone().into_bytes()),
        (
            "runbooks/deploy.md".to_string(),
            engram("Deploy", "runbooks/deploy", "- [fact] at noon").into_bytes(),
        ),
    ]));
    mock.set_branch("main", &head);
    std::fs::write(
        b.root().join("runbooks/deploy.md"),
        engram("Deploy", "runbooks/deploy", "- [fact] at dawn"),
    )
    .unwrap();
    b.pull().await;
    assert_refused(
        &b,
        "open sync conflicts; resolve them first: runbooks/deploy.md",
    )
    .await;

    // The folder is not there: nothing is asked of GitHub's side either.
    assert_ne!(main, mock.branch_commit("main"));
    assert_eq!(mock.proposal_body(1), None);
}

#[tokio::test]
async fn a_domain_that_is_renamed_right_now_is_refused() {
    use crystalline_service::RenameStep;
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let hold = b.eng.hold_rename_after(RenameStep::IndexRow);
    let eng = b.eng.clone();
    let rename = tokio::spawn(async move {
        eng.rename_domain("eng", "ops", true, &Scope::Unrestricted)
            .await
            .map(|_| ())
    });
    hold.reached().await;
    let status = b.status().await;
    let refusal = status["refusal"].as_str().unwrap_or_default();
    assert!(refusal.contains("being renamed"), "{status}");
    hold.release();
    rename.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_domain_without_github_or_with_a_missing_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let root = b.dir.join("notes");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("MANIFEST.md"), manifest("reflection: on\n")).unwrap();
    b.eng
        .domain_add_local(Some("notes"), Some(root.to_str().unwrap()))
        .await
        .unwrap();
    let status = b.eng.reflection_takeover_status("notes").await.unwrap();
    assert_eq!(status["mode"], Value::Null, "{status}");
    assert_eq!(status["step"], "none");
}

/// An empty mount point looks like a domain without a Reflection.
#[tokio::test]
async fn a_folder_that_is_not_mounted_is_never_replaced_or_put_back() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let backup = mock.branch_commit(BACKUP_BRANCH).unwrap();
    mock.fail_tarball_of(&backup, true);
    assert!(b.try_start().await.is_err(), "the backup cannot be read");
    mock.fail_tarball_of(&backup, false);
    let hold = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let run = tokio::spawn(async move {
        eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .unwrap()
    });
    hold.reached().await;
    run.abort();
    let _ = run.await;

    let away = b.dir.join("away");
    std::fs::rename(b.root(), &away).unwrap();
    std::fs::create_dir_all(b.root()).unwrap();
    // The MANIFEST in memory is gone too, so the pass leaves it alone, and a
    // stop by hand says why it cannot.
    b.eng.reflection_restore_tick(later()).await;
    let refused = b
        .eng
        .skip_reflection_restore("eng", true)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("MANIFEST.md"), "{refused}");
    assert!(tree(&b.root()).is_empty());
    std::fs::remove_dir_all(b.root()).unwrap();
    std::fs::rename(&away, b.root()).unwrap();
    b.eng.skip_reflection_restore("eng", true).await.unwrap();
    assert_eq!(b.page("own.md"), OWN);
}

/// The step before the crash is what a file of the state folder says; the
/// memory of the old process is gone with it.
#[tokio::test]
async fn a_restart_before_the_home_changed_goes_on() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    mock.set_offline_writes(true);
    let status = b.start().await;
    assert_eq!(status["step"], "changing_home", "{status}");
    assert!(status["last_error"].is_string(), "{status}");
    assert!(status["next_try"].is_string(), "{status}");
    let b = restarted(b, &mock).await;
    mock.set_offline_writes(false);
    b.pass().await;
    b.pass().await;
    assert_taken_over(&b).await;
}

#[tokio::test]
async fn a_restart_after_the_commit_and_before_the_pull_makes_no_second_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    mock.set_offline_writes(true);
    b.start().await;
    mock.set_offline_writes(false);
    let main = mock.branch_commit("main").unwrap();
    let mut files = main_tree(OTHER);
    files.insert(
        "MANIFEST.md".into(),
        manifest_of(OTHER, "sharing: direct\n"),
    );
    let landed = mock.add_commit_on(files, Some(&main));
    mock.set_branch("main", &landed);
    let b = restarted(b, &mock).await;
    b.pass().await;
    b.pass().await;
    assert_taken_over(&b).await;
    assert_eq!(mock.branch_commit("main"), Some(landed));
    assert_eq!(mock.proposal_body(1), None);
}

#[tokio::test]
async fn a_restart_after_the_pull_request_opened_finds_the_same_one() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    patch_record(&b, json!({"step": {"name": "changing_home"}}));
    let b = restarted(b, &mock).await;
    let status = b.pass().await;
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(status["number"], 1);
    assert_eq!(mock.proposal_body(2), None);

    let b = restarted(b, &mock).await;
    merge(&mock, 1, &takeover_branch(&b));
    b.pass().await;
    assert_taken_over(&b).await;
}

/// Start a takeover, stop it between the copy of the old folder and the first
/// change, and start the daemon again.
async fn stopped_in_the_swap(tmp: &Path, mock: &Arc<MockProvider>) -> Instance {
    let b = new_server(tmp, mock).await;
    let hold = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let run = tokio::spawn(async move {
        eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .unwrap()
    });
    hold.reached().await;
    run.abort();
    let _ = run.await;
    b
}

#[tokio::test]
async fn a_restart_in_the_restore_goes_on_with_the_same_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = stopped_in_the_swap(tmp.path(), &mock).await;
    let status = b.status().await;
    assert_eq!(status["step"], "restoring", "{status}");
    let first = status["set_aside"].clone();
    assert!(first.is_string(), "{status}");
    // Half of it was done. On a new index a page without a section id looks
    // like an engram, and the restore goes on all the same.
    std::fs::remove_file(b.folder().join("own.md")).unwrap();
    b.put("overview.md", OVERVIEW);

    let b = restarted(b, &mock).await;
    assert_ne!(b.state().await, "on", "the gate is closed at once");
    b.pass().await;
    let status = assert_taken_over(&b).await;
    assert_eq!(status["set_aside"], first);

    // The last step missing: it is repeated, and the copy stays the old one.
    std::fs::write(marker(&b), "{}").unwrap();
    let b = restarted(b, &mock).await;
    b.pass().await;
    let status = assert_taken_over(&b).await;
    assert_eq!(status["set_aside"], first);

    // Done stays done.
    let b = restarted(b, &mock).await;
    b.put("later.md", OWN);
    b.pass().await;
    assert_eq!(b.page("later.md"), OWN);
}

#[tokio::test]
async fn a_restart_between_the_record_and_the_marker_restores() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = stopped_in_the_swap(tmp.path(), &mock).await;
    std::fs::remove_file(marker(&b)).unwrap();
    let b = restarted(b, &mock).await;
    assert_eq!(b.state().await, "restoring");
    b.pass().await;
    assert_taken_over(&b).await;
}

#[tokio::test]
async fn a_download_that_fails_is_tried_again_by_the_pass() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let before = tree(&b.folder());
    b.start().await;
    let backup = mock.branch_commit(BACKUP_BRANCH).unwrap();
    mock.fail_tarball_of(&backup, true);
    merge(&mock, 1, &takeover_branch(&b));
    b.pull().await;
    let status = b.status().await;
    assert_eq!(status["step"], "restoring", "{status}");
    assert!(status["last_error"].is_string(), "{status}");
    assert!(status["next_try"].is_string(), "{status}");
    assert_eq!(tree(&b.folder()), before, "nothing changed yet");
    mock.fail_tarball_of(&backup, false);
    b.pass().await;
    assert_taken_over(&b).await;
}

#[tokio::test]
async fn a_write_while_the_folder_is_replaced_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = stopped_in_the_swap(tmp.path(), &mock).await;
    let refused = b
        .eng
        .write_reflection(&write("new.md", OVERVIEW), &agent())
        .await
        .unwrap_err();
    assert_eq!(refused.to_string(), REFUSED_RESTORING);
    assert!(
        b.eng
            .save_reflection_room(
                "eng",
                "own.md",
                OVERVIEW,
                "",
                &crystalline_service::SectionAuthors::default(),
                true
            )
            .await
            .is_err()
    );
    assert_eq!(b.page("own.md"), OWN);
}

pub(crate) async fn typed(joined: &Joined, line: &str) {
    use yrs::sync::{Message, SyncMessage};
    use yrs::updates::decoder::Decode;
    use yrs::updates::encoder::Encode;
    use yrs::{GetString, ReadTxn, Text, Transact};
    let doc = yrs::Doc::with_options(yrs::Options {
        offset_kind: yrs::OffsetKind::Utf16,
        ..yrs::Options::default()
    });
    let step1 = Message::Sync(SyncMessage::SyncStep1(doc.transact().state_vector()));
    let replies = joined
        .session
        .handle_frame(joined.conn, &step1.encode_v1())
        .await;
    let Message::Sync(SyncMessage::SyncStep2(update)) = Message::decode_v1(&replies[0]).unwrap()
    else {
        panic!("step1 is answered with step2");
    };
    doc.transact_mut()
        .apply_update(yrs::Update::decode_v1(&update).unwrap())
        .unwrap();
    let text = doc.get_or_insert_text("content");
    let update = {
        let mut txn = doc.transact_mut();
        let end = text.get_string(&txn).encode_utf16().count() as u32;
        text.insert(&mut txn, end, line);
        txn.encode_update_v1()
    };
    let frame = Message::Sync(SyncMessage::Update(update)).encode_v1();
    joined.session.handle_frame(joined.conn, &frame).await;
}

#[tokio::test]
async fn the_last_text_of_an_open_room_is_in_the_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    // The rooms are open on a home; here another server takes the backup
    // branch over meanwhile, and the admin restores.
    let b = home_with_other_pages(tmp.path(), &mock).await;
    let sessions = CollabSessions::new(b.eng.clone());
    b.eng.set_collab_sessions(&sessions);
    let joined = sessions
        .join_reflection("eng", "own.md", "ada")
        .await
        .unwrap();
    typed(&joined, "\nTyped at the last moment.\n").await;
    assert!(!b.page("own.md").contains("last moment"), "not saved yet");
    let status = b.start().await;
    assert_eq!(status["step"], "done", "{status}");
    let copy = set_aside(&status);
    let own = String::from_utf8(copy["own.md"].clone()).unwrap();
    assert!(own.contains("Typed at the last moment."), "{own}");
    assert_eq!(visible(tree(&b.folder())), BACKED_UP);
}

fn forge(home: &str) -> Arc<MockProvider> {
    forge_with(home, "")
}

/// A server that is the home, with a backup of another one on the branch and
/// other pages in its folder.
async fn home_with_other_pages(tmp: &Path, mock: &Arc<MockProvider>) -> Instance {
    first_home(tmp, mock).await;
    let b = instance(&tmp.join("b"), mock.clone(), HOME).await;
    b.put("own.md", OWN);
    b.put("overview.md", OLD_OVERVIEW);
    b.connect().await;
    b.eng.sync(None).await.unwrap();
    assert_eq!(b.state().await, "on");
    b
}

#[tokio::test]
async fn a_home_here_names_the_differing_pages_and_restores() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let b = home_with_other_pages(tmp.path(), &mock).await;
    let main = mock.branch_commit("main");
    let preview = b.eng.reflection_takeover_preview("eng").await.unwrap();
    assert_eq!(preview["mode"], "restore", "{preview}");
    assert_eq!(preview["evolve_moves"], false);
    assert_eq!(preview["only_here"], json!(["own.md"]));
    assert_eq!(preview["differs"], json!(["overview.md"]));
    b.start().await;
    assert_taken_over(&b).await;
    assert_eq!(mock.branch_commit("main"), main, "the home did not change");
}

/// Start what the admin read in a preview, as the page does.
async fn begin(b: &Instance, mode: TakeoverMode, home: Option<&str>) -> Result<Value, String> {
    let confirmed = ConfirmedTakeover {
        mode,
        home: home.map(str::to_string),
    };
    b.eng
        .begin_reflection_takeover("eng", &confirmed, ShareActor::Owner, "owner")
        .await
        .map_err(|e| e.to_string())
}

/// Between the preview and the start the MANIFEST on GitHub changes, and this
/// server has not pulled it.
#[tokio::test]
async fn a_start_is_refused_when_github_names_another_home_by_now() {
    let homeless = manifest("reflection: on\n").into_bytes();
    for (now, says) in [
        (manifest_of(THIRD, ""), format!("names {THIRD} as")),
        (homeless, "names no server as".to_string()),
        (manifest_of(OTHER, ""), format!("names {OTHER} as")),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "");
        let b = new_server(tmp.path(), &mock).await;
        let preview = b.eng.reflection_takeover_preview("eng").await.unwrap();
        assert_eq!(preview["home"], HOME, "{preview}");
        let main = put_manifest(&mock, now);
        let sentence = begin(&b, TakeoverMode::TakeOver, Some(HOME))
            .await
            .unwrap_err();
        assert!(sentence.contains(&says), "{sentence}");
        assert!(sentence.contains("preview again"), "{sentence}");
        assert!(!record_file(&b).exists(), "nothing is saved");
        assert_eq!(mock.branch_commit("main").unwrap(), main);
        assert_eq!(b.page("own.md"), OWN);
        assert_eq!(b.status().await["step"], "none");
    }
}

/// The pull brought the new home before the start came: the button would
/// replace the folder where the admin agreed to a takeover.
#[tokio::test]
async fn a_takeover_that_would_only_restore_by_now_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let b = home_with_other_pages(tmp.path(), &mock).await;
    for (mode, home) in [
        (TakeoverMode::TakeOver, Some(HOME)),
        (TakeoverMode::TakeOver, Some(OTHER)),
        (TakeoverMode::Restore, Some(OTHER)),
        (TakeoverMode::Restore, None),
    ] {
        let sentence = begin(&b, mode, home).await.unwrap_err();
        assert!(sentence.contains("preview again"), "{sentence}");
        assert!(!record_file(&b).exists());
        assert!(!marker(&b).exists());
        assert_eq!(b.page("own.md"), OWN);
    }
    let status = begin(&b, TakeoverMode::Restore, Some(HOME)).await.unwrap();
    assert_eq!(status["step"], "restoring", "{status}");
}

/// What a second admin confirmed does not matter to the one that runs.
#[tokio::test]
async fn a_second_start_answers_the_running_step_whatever_was_confirmed() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    assert_eq!(b.start().await["step"], "waiting_merge");
    let second = begin(&b, TakeoverMode::Restore, Some(THIRD)).await.unwrap();
    assert_eq!(second["step"], "waiting_merge", "{second}");
}

/// The backup never had them, so a restore here must not take them away.
#[tokio::test]
async fn a_home_here_keeps_the_pages_its_source_rules_hold_back() {
    for home_here in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = if home_here {
            forge(HOME)
        } else {
            forge_with(HOME, "sharing: direct\n")
        };
        let b = if home_here {
            home_with_other_pages(tmp.path(), &mock).await
        } else {
            new_server(tmp.path(), &mock).await
        };
        let notes = b.dir.join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(
            notes.join("MANIFEST.md"),
            crystalline_core::manifest_template("notes", "2026-01-01"),
        )
        .unwrap();
        std::fs::write(notes.join("a.md"), engram("A", "a", "- [fact] here only")).unwrap();
        b.eng
            .domain_add_local(Some("notes"), Some(notes.to_str().unwrap()))
            .await
            .unwrap();
        let path = b.dir.join("config.yaml");
        let mut cfg: crystalline_core::config::GlobalConfig =
            crystalline_core::config::load_yaml(&path).unwrap();
        cfg.reflection = Some(ReflectionConfig {
            backup_sources: Some(BackupSources::HoldBack),
            ..Default::default()
        });
        crystalline_core::config::save_yaml(&path, &cfg).unwrap();
        let cites = "---\nreflection:\n  cccc3333:\n    sources:\n    - domain: notes\n      engram: a\n---\n\n# Held\n\n## Part\n<!-- r:cccc3333 -->\n\nHeld.\n";
        b.put("held.md", cites);
        let dir = b.dir.clone();
        drop(b);
        let url = if home_here { HOME } else { OTHER };
        let b = instance(&dir, mock.clone(), url).await;
        let note =
            |login: &str, n: u64| json!([{"who": {"kind": "account", "name": login}, "n": n}]);
        let pages = json!({"held.md": note("anna-login", 0), "own.md": note("bo-login", 1)});
        std::fs::write(
            b.state_dir().join("reflections-editors.json"),
            json!({"v": 1, "next": 2, "pages": pages}).to_string(),
        )
        .unwrap();
        b.start().await;
        let status = b.status().await;
        assert_eq!(status["step"], "done", "{status}");
        assert_eq!(b.folder().join("held.md").exists(), home_here);
        // Who edited a page that stays is named once it goes out.
        assert_eq!(noted(&b).contains("anna-login"), home_here);
        assert!(!noted(&b).contains("bo-login"), "{}", noted(&b));
        assert_eq!(set_aside(&status)["held.md"], cites.as_bytes());
        assert!(!b.folder().join("own.md").exists());
    }
}

#[tokio::test]
async fn a_stop_gives_the_old_folder_back_and_holds_the_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = stopped_in_the_swap(tmp.path(), &mock).await;
    let backup = mock.branch_commit(BACKUP_BRANCH);
    let old = BTreeMap::from([
        ("own.md".to_string(), OWN.as_bytes().to_vec()),
        ("overview.md".to_string(), OLD_OVERVIEW.as_bytes().to_vec()),
    ]);
    // Half replaced.
    std::fs::remove_file(b.folder().join("own.md")).unwrap();
    b.put("overview.md", OVERVIEW);
    b.put("PACT.md", "# From the backup\n");

    b.eng.skip_reflection_restore("eng", true).await.unwrap();
    let status = b.status().await;
    assert_eq!(status["step"], "backup_held", "{status}");
    assert_eq!(b.state().await, "on");
    assert_eq!(tree(&b.folder()), old);
    assert!(b.back_up().await.is_empty(), "the backup is held");
    let b = restarted(b, &mock).await;
    assert!(b.back_up().await.is_empty(), "also after a restart");
    assert_eq!(mock.branch_commit(BACKUP_BRANCH), backup);

    // Keep here: this server's files go over the head as it is now.
    let status = b.resolve(BackupChoice::KeepHere).await;
    assert_eq!(status["step"], "done", "{status}");
    let done = b.back_up().await;
    assert!(
        matches!(done.as_slice(), [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{done:?}"
    );
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    assert_eq!(mock.commit_parents(&head), Some(vec![backup.unwrap()]));
    assert!(text(&mock, BACKUP_BRANCH, "reflections/overview.md").contains("An old copy."));
    assert!(mock.commit_file(&head, "reflections/PACT.md").is_none());

    let refused = b
        .eng
        .resolve_reflection_backup("eng", BackupChoice::KeepHere)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("not held"), "{refused}");
}

#[tokio::test]
async fn a_held_backup_can_be_restored_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = stopped_in_the_swap(tmp.path(), &mock).await;
    let first = b.status().await["set_aside"].clone();
    b.eng.skip_reflection_restore("eng", true).await.unwrap();
    b.put("new.md", OWN);
    let status = b.resolve(BackupChoice::RestoreAgain).await;
    assert_ne!(status["set_aside"], first, "a copy of its own");
    assert_taken_over(&b).await;
    assert_eq!(set_aside(&status)["new.md"], OWN.as_bytes());
    assert!(Path::new(first.as_str().unwrap()).exists(), "never deleted");
}

/// The stop was recorded, and the process ended before the folder was back.
#[tokio::test]
async fn a_restart_while_the_old_folder_goes_back_finishes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = stopped_in_the_swap(tmp.path(), &mock).await;
    std::fs::remove_file(b.folder().join("own.md")).unwrap();
    patch_record(&b, json!({"step": {"name": "backup_held", "head": ""}}));
    let b = restarted(b, &mock).await;
    assert_eq!(b.state().await, "restoring");
    let status = b.pass().await;
    assert_eq!(status["step"], "backup_held", "{status}");
    assert_eq!(b.page("own.md"), OWN);
    assert_eq!(b.state().await, "on");
}

/// The old server is still the home in its own copy of the MANIFEST and
/// backs up once more; later it pulls. No file of either side is lost.
#[tokio::test]
async fn a_late_backup_of_the_old_server_holds_ours() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let a = instance(&tmp.path().join("a"), mock.clone(), HOME).await;
    b.start().await;
    assert_taken_over(&b).await;

    a.eng
        .write_reflection(&write("late.md", "# Late\n\nLate.\n"), &agent())
        .await
        .unwrap();
    let late = a.back_up().await;
    assert!(
        matches!(late.as_slice(), [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{late:?}"
    );
    let head = mock.branch_commit(BACKUP_BRANCH);

    b.eng
        .write_reflection(&write("ours.md", "# Ours\n\nOurs.\n"), &agent())
        .await
        .unwrap();
    let met = b.back_up().await;
    assert!(
        matches!(met.as_slice(), [(_, Ok(BackupOutcome::HeadMoved { .. }))]),
        "{met:?}"
    );
    assert_eq!(b.status().await["step"], "backup_held");
    assert!(noted(&b).contains("ours.md"), "no commit named its editor");
    assert!(b.back_up().await.is_empty());
    assert_eq!(
        mock.branch_commit(BACKUP_BRANCH),
        head,
        "nothing written over"
    );

    a.pull().await;
    assert_eq!(a.state().await, "elsewhere");
    assert!(a.folder().join("late.md").exists());
    assert!(a.back_up().await.is_empty());

    // Restoring again brings the late page here and sets ours aside.
    let status = b.resolve(BackupChoice::RestoreAgain).await;
    assert_eq!(status["step"], "done", "{status}");
    assert!(b.folder().join("late.md").exists());
    assert!(set_aside(&status).contains_key("ours.md"));
}

/// The domain keeps its mark: once an admin chose, the backup goes out
/// without another edit.
#[tokio::test]
async fn a_held_backup_goes_out_after_the_choice_without_a_new_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    let mut files = Tree::from([("reflections/x.md".to_string(), b"# X\n".to_vec())]);
    let parent = mock.branch_commit(BACKUP_BRANCH).unwrap();
    let moved = mock.add_commit_on(files.clone(), Some(&parent));
    mock.set_branch(BACKUP_BRANCH, &moved);
    files.clear();
    b.eng
        .write_reflection(&write("ours.md", "# Ours\n\nOurs.\n"), &agent())
        .await
        .unwrap();
    b.back_up().await;
    let mut now = record(&b);
    assert!(now["step"]["head"] == json!(moved), "{now}");
    // Another way out of the hold, without the mark a choice sets.
    now["step"] = json!({"name": "done"});
    patch_record(&b, now);
    let next = b.eng.reflection_backup_tick(later()).await;
    assert!(
        matches!(next.as_slice(), [(_, Ok(BackupOutcome::HeadMoved { .. }))]),
        "it was still marked: {next:?}"
    );
    b.resolve(BackupChoice::KeepHere).await;
    let done = b.eng.reflection_backup_tick(later()).await;
    assert!(
        matches!(done.as_slice(), [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{done:?}"
    );
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    assert_eq!(mock.commit_parents(&head), Some(vec![moved]));
}

/// A record that cannot be read is not the same as none.
#[tokio::test]
async fn an_unreadable_record_keeps_the_guard_and_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    std::fs::write(record_file(&b), "not json").unwrap();
    let status = b.status().await;
    assert_eq!(status["step"], Value::Null, "{status}");
    let error = status["last_error"].as_str().unwrap();
    assert!(error.contains("cannot be read"), "{error}");

    let parent = mock.branch_commit(BACKUP_BRANCH).unwrap();
    let files = Tree::from([("reflections/x.md".to_string(), b"# X\n".to_vec())]);
    let moved = mock.add_commit_on(files, Some(&parent));
    mock.set_branch(BACKUP_BRANCH, &moved);
    b.eng
        .write_reflection(&write("ours.md", "# Ours\n\nOurs.\n"), &agent())
        .await
        .unwrap();
    let met = b.back_up().await;
    assert!(matches!(met.as_slice(), [(_, Err(_))]), "{met:?}");
    assert_eq!(mock.branch_commit(BACKUP_BRANCH), Some(moved));

    // In the middle of a restore neither the pass nor a skip guesses.
    std::fs::write(marker(&b), "{}").unwrap();
    let before = tree(&b.folder());
    b.pass().await;
    assert!(b.eng.skip_reflection_restore("eng", true).await.is_err());
    assert_eq!(tree(&b.folder()), before);
    assert!(marker(&b).exists());
    // A new start is the way out.
    let status = b.start().await;
    assert_eq!(status["step"], "done", "{status}");
    assert!(b.folder().join("x.md").exists());
}

/// The card says that the file stays on GitHub.
#[tokio::test]
async fn a_file_too_large_to_restore_stays_on_the_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let parent = mock.branch_commit(BACKUP_BRANCH).unwrap();
    let mut files: Tree = mock
        .commit_paths(&parent)
        .into_iter()
        .map(|p| (p.clone(), mock.commit_file(&parent, &p).unwrap()))
        .collect();
    files.insert("reflections/assets/big.pdf".into(), vec![7; FIVE_MIB + 1]);
    let big = mock.add_commit_on(files, Some(&parent));
    mock.set_branch(BACKUP_BRANCH, &big);
    let preview = b.eng.reflection_takeover_preview("eng").await.unwrap();
    assert_eq!(
        preview["too_large"],
        json!([{"path": "assets/big.pdf", "bytes": FIVE_MIB + 1}]),
        "{preview}"
    );
    b.start().await;
    assert_taken_over(&b).await;
    b.eng
        .write_reflection(&write("ours.md", "# Ours\n\nOurs.\n"), &agent())
        .await
        .unwrap();
    b.back_up().await;
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    assert_ne!(head, big);
    assert!(mock.commit_file(&head, "reflections/ours.md").is_some());
    assert!(
        mock.commit_file(&head, "reflections/assets/big.pdf")
            .is_some()
    );
}

#[tokio::test]
async fn the_settings_page_asks_github_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    let asked = |mock: &MockProvider| {
        (
            mock.calls().len(),
            mock.branch_head_calls(),
            mock.tarball_calls(),
            mock.read_file_calls().len(),
        )
    };
    let before = asked(&mock);
    b.status().await;
    assert_eq!(asked(&mock), before);
}

/// Review focus 1: an index pass in the middle of the swap would see a page
/// that is missing for a moment, and drop its row with what hangs on it.
#[tokio::test]
async fn an_index_pass_during_the_swap_drops_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let store = b.eng.store();
    let id = store.lock().await.domain_id("eng").await.unwrap().unwrap();
    store
        .lock()
        .await
        .set_reflection_disclosures(id, "overview.md", Some("[]"))
        .await
        .unwrap();
    let hold = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let run = tokio::spawn(async move {
        eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .unwrap()
    });
    hold.reached().await;
    let page = b.folder().join("overview.md");
    std::fs::remove_file(&page).unwrap();
    let synced = b.eng.sync(None).await.unwrap();
    assert!(synced.to_string().contains("restoring"), "{synced}");
    b.eng
        .sync_paths("eng", vec!["reflections/overview.md".into()])
        .await
        .unwrap();
    b.eng.reindex(false).await.unwrap();
    std::fs::write(&page, OLD_OVERVIEW).unwrap();
    hold.release();
    run.await.unwrap();
    assert_taken_over(&b).await;
    let kept = store.lock().await.reflection_disclosures(id).await.unwrap();
    assert_eq!(kept, vec![("overview.md".to_string(), "[]".to_string())]);
    // The page's threads came with the backup and are read.
    let read = b
        .eng
        .read_reflection("eng", "overview.md", &person())
        .await
        .unwrap();
    assert!(read.to_string().contains("Still true in winter?"), "{read}");
}

/// Review focus 2: the pull request is not a share of this domain.
#[tokio::test]
async fn the_share_code_leaves_the_pull_request_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    let branch = takeover_branch(&b);
    let commit = mock.branch_commit(&branch);
    assert!(commit.is_some());
    // A pull adopts open pull requests and cleans up branches; a share looks
    // for one to add to.
    b.pull().await;
    b.pull().await;
    let listed = b
        .eng
        .origin_status(None, true, false, &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(!listed.to_string().contains(&branch), "{listed}");
    std::fs::write(
        b.root().join("runbooks/new.md"),
        engram("New", "runbooks/new", "- [fact] new"),
    )
    .unwrap();
    b.eng.sync(None).await.unwrap();
    b.eng
        .origin_share("eng", None, None, None, None, ShareActor::Owner)
        .await
        .unwrap();
    b.pull().await;
    assert_eq!(mock.branch_commit(&branch), commit, "untouched");
    assert!(mock.proposal_body(2).is_some(), "the share has its own");
    assert_eq!(b.status().await["step"], "waiting_merge");
}

/// Review focus 3, first half.
#[tokio::test]
async fn a_rename_carries_a_waiting_takeover_and_the_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let copies = b.state_dir().join("reflections-set-aside/older");
    std::fs::create_dir_all(&copies).unwrap();
    std::fs::write(copies.join("keep.md"), OWN).unwrap();
    b.start().await;
    let branch = takeover_branch(&b);
    b.eng
        .rename_domain("eng", "ops", true, &Scope::Unrestricted)
        .await
        .unwrap();
    let status = b.eng.reflection_takeover_status("ops").await.unwrap();
    assert_eq!(status["step"], "waiting_merge", "{status}");
    let moved = b
        .dir
        .join("origins/ops/reflections-set-aside/older/keep.md");
    assert_eq!(std::fs::read_to_string(moved).unwrap(), OWN);
    merge(&mock, 1, &branch);
    b.eng.reflection_restore_tick(later()).await;
    let status = b.eng.reflection_takeover_status("ops").await.unwrap();
    assert_eq!(status["step"], "done", "{status}");
    assert_eq!(set_aside(&status)["own.md"], OWN.as_bytes());
}

/// Review focus 3, second half.
#[tokio::test]
async fn unregistering_drops_the_record_and_keeps_the_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    let status = assert_taken_over(&b).await;
    b.eng
        .unregister_domain("eng", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert!(!record_file(&b).exists());
    assert_eq!(set_aside(&status)["own.md"], OWN.as_bytes());
}

/// Review focus 4.
#[tokio::test]
async fn two_admins_at_once_make_one_pull_request() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let (one, two) = tokio::join!(b.start(), b.start());
    for status in [&one, &two, &b.start().await] {
        assert_eq!(status["step"], "waiting_merge", "{status}");
        assert_eq!(status["number"], 1);
    }
    assert!(mock.proposal_body(1).is_some());
    assert_eq!(mock.proposal_body(2), None);
}

/// Review focus 5.
#[tokio::test]
async fn only_this_domains_files_count_in_a_repository_with_two() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let tree_of = |home: &str| {
        let mut files = Tree::new();
        for sub in ["one", "two"] {
            for (path, bytes) in main_tree(home) {
                files.insert(format!("{sub}/{path}"), bytes);
            }
            let named = manifest_of(home, "sharing: direct\n");
            files.insert(format!("{sub}/MANIFEST.md"), named);
        }
        files
    };
    mock.set_branch("main", &mock.add_commit(tree_of(HOME)));
    let two = Tree::from([("two/reflections/b.md".to_string(), b"# B\n".to_vec())]);
    mock.set_branch(BACKUP_BRANCH, &mock.add_commit(two.clone()));
    let b = instance(&tmp.path().join("b"), mock.clone(), OTHER).await;
    b.eng
        .origin_add(REPO, Some("eng"), Some("one"), None, None, None)
        .await
        .unwrap();
    b.put("own.md", OWN);
    let refused = b.try_start().await.unwrap_err();
    assert!(refused.contains("holds no backup"), "{refused}");

    let mut both = two;
    both.insert(
        "one/reflections/a.md".into(),
        b"# A\n\nFrom one.\n".to_vec(),
    );
    mock.set_branch(BACKUP_BRANCH, &mock.add_commit(both.clone()));
    let status = b.start().await;
    assert_eq!(status["step"], "done", "{status}");
    assert_eq!(status["files"], 1);
    assert_eq!(visible(tree(&b.folder())), ["a.md"]);
    let main = mock.branch_commit("main").unwrap();
    let other = mock.commit_file(&main, "two/MANIFEST.md").unwrap();
    assert_eq!(other, manifest_of(HOME, "sharing: direct\n"));

    // The neighbour's backup moves the head and holds nothing up here.
    both.insert("two/reflections/b.md".into(), b"# B\n\nNew.\n".to_vec());
    let parent = mock.branch_commit(BACKUP_BRANCH).unwrap();
    let moved = mock.add_commit_on(both, Some(&parent));
    mock.set_branch(BACKUP_BRANCH, &moved);
    b.eng
        .write_reflection(&write("ours.md", "# Ours\n\nOurs.\n"), &agent())
        .await
        .unwrap();
    let done = b.back_up().await;
    assert!(
        matches!(done.as_slice(), [(_, Ok(BackupOutcome::Committed { .. }))]),
        "{done:?}"
    );
    let head = mock.branch_commit(BACKUP_BRANCH).unwrap();
    assert_eq!(
        mock.commit_file(&head, "two/reflections/b.md").unwrap(),
        b"# B\n\nNew.\n"
    );
}

/// On a shared database the instance that holds the domain does it.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn an_instance_that_does_not_hold_the_domain_is_refused_on_postgres() {
    let Some(scratch) = crate::fixture::scratch_schema() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let mut both = Vec::new();
    for id in ["alpha", "beta"] {
        let store = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
            .await
            .unwrap();
        let store: Arc<StoreLock<dyn crystalline_index::Store>> = Arc::new(StoreLock::new(store));
        let cfg = crystalline_core::config::load_yaml(&b.dir.join("config.yaml")).unwrap();
        let eng = Engine::new(store, cfg, None, Some(b.dir.join("config.yaml")))
            .with_origin_provider(mock.clone())
            .with_origins_dir(b.dir.join("origins"))
            .with_state_dir(b.dir.clone())
            .with_instance_id(id.to_string());
        eng.sync(None).await.unwrap();
        both.push(eng);
    }
    let free = both[0].reflection_takeover_status("eng").await.unwrap();
    assert_eq!(free["refusal"], Value::Null, "{free}");
    // The host took the domain over from another machine, and files of that
    // machine are still missing.
    {
        let store = both[0].store();
        let store = store.lock().await;
        let id = store.domain_id("eng").await.unwrap().unwrap();
        let moved = crystalline_index::HostMove {
            at: "2026-12-21T12:00:00Z".into(),
            claimant: Some("alpha".into()),
            walked: false,
            only_elsewhere: Default::default(),
        };
        store.set_host_move(id, Some(&moved)).await.unwrap();
    }
    let moved = both[0].reflection_takeover_status("eng").await.unwrap();
    let refusal = moved["refusal"].as_str().unwrap_or_default();
    assert!(refusal.contains("are still missing here"), "{moved}");
    let refused = both[0]
        .start_reflection_takeover("eng", ShareActor::Owner, "owner")
        .await
        .unwrap_err();
    assert_eq!(refused.to_string(), refusal);
    let status = both[1].reflection_takeover_status("eng").await.unwrap();
    let refusal = status["refusal"].as_str().unwrap_or_default();
    assert!(refusal.contains("is served by alpha"), "{status}");
    assert!(
        both[1]
            .start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .is_err()
    );
}

fn guest(name: &str) -> ShareActor {
    ShareActor::Account(name.to_string())
}

/// Put `text` as the MANIFEST on `main`, on top of what is there.
fn put_manifest(mock: &MockProvider, text: Vec<u8>) -> String {
    let head = mock.branch_commit("main").unwrap();
    let mut files: Tree = mock
        .commit_paths(&head)
        .into_iter()
        .map(|p| (p.clone(), mock.commit_file(&head, &p).unwrap()))
        .collect();
    files.insert("MANIFEST.md".into(), text);
    let next = mock.add_commit_on(files, Some(&head));
    mock.set_branch("main", &next);
    next
}

impl Instance {
    async fn cancel(&self, by: &str) -> Result<Value, String> {
        self.eng
            .cancel_reflection_takeover("eng", guest(by), by)
            .await
            .map_err(|e| e.to_string())
    }
}

const THIRD: &str = "https://third.example.com";

/// A takeover whose direct commit is on `main` while the MANIFEST here has a
/// conflict.
async fn landed_with_a_conflict(tmp: &Path, mock: &Arc<MockProvider>) -> Instance {
    let b = new_server(tmp, mock).await;
    let edited = b.local_manifest().replace(HOME, "https://mine.example.com");
    std::fs::write(b.root().join("MANIFEST.md"), &edited).unwrap();
    let status = b.start().await;
    assert_eq!(status["step"], "changing_home", "{status}");
    assert_eq!(status["can_cancel"], false, "{status}");
    assert!(text(mock, "main", "MANIFEST.md").contains(OTHER));
    b
}

#[tokio::test]
async fn a_merge_that_names_another_home_ends_the_takeover() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let before = tree(&b.folder());
    b.start().await;
    put_manifest(&mock, manifest_of(THIRD, ""));
    mock.set_proposal_state(1, ProposalState::Merged);
    let status = b.pass().await;
    assert_eq!(status["step"], "declined", "{status}");
    let said = status["last_error"].as_str().unwrap_or_default();
    assert!(said.contains(THIRD), "{status}");
    assert!(said.contains("nothing was replaced"), "{status}");
    assert_eq!(tree(&b.folder()), before);
    // The reason is still there after a restart.
    let b = restarted(b, &mock).await;
    assert_eq!(b.status().await["last_error"], said);

    // Named as the home much later, no old takeover starts.
    put_manifest(&mock, manifest_of(OTHER, ""));
    b.pull().await;
    b.pass().await;
    assert_eq!(b.page("own.md"), OWN);
    assert_eq!(b.status().await["step"], "declined");
}

#[tokio::test]
async fn a_merge_that_names_another_home_can_be_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    put_manifest(&mock, manifest_of(THIRD, ""));
    mock.set_proposal_state(1, ProposalState::Merged);
    let status = b.cancel("ada").await.unwrap();
    assert_eq!(status["step"], "declined", "{status}");
}

/// Somebody merges while the cancel talks to GitHub, before the call named.
#[tokio::test]
async fn a_merge_during_a_cancel_is_never_called_cancelled() {
    for (step, call, close_fails) in [
        ("waiting_merge", "proposal_state", false),
        ("waiting_merge", "close_proposal", false),
        ("waiting_merge", "close_proposal", true),
        ("sending_home", "list_open_proposals", false),
        ("sending_home", "close_proposal", true),
    ] {
        let at = format!("{step}, {call}, close fails: {close_fails}");
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "");
        let b = new_server(tmp.path(), &mock).await;
        b.start().await;
        let branch = takeover_branch(&b);
        if step == "sending_home" {
            patch_record(&b, json!({"step": {"name": step}}));
        }
        if close_fails {
            mock.fail_close_proposal(1);
        }
        mock.before_next(call, move |mock| merge(mock, 1, &branch));
        let answer = b.cancel("ada").await;
        let refused = answer.expect_err(&at);
        assert!(refused.contains("on GitHub already"), "{at}: {refused}");
        b.pass().await;
        assert_taken_over(&b).await;
    }
}

/// The commit landed, and only the look at our branch after it failed.
#[tokio::test]
async fn a_commit_that_landed_is_saved_before_anything_else_is_asked() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    mock.before_next("update_branch:main", |mock| {
        mock.rate_limit_branch_ref(Some(crystalline_core::time::now()));
    });
    let b = landed_with_a_conflict(tmp.path(), &mock).await;
    mock.rate_limit_branch_ref(None);
    let moved = put_manifest(&mock, manifest_of(HOME, "sharing: direct\n"));
    let status = b.pass().await;
    assert_eq!(mock.branch_commit("main"), Some(moved), "no second commit");
    assert_eq!(status["step"], "declined", "{status}");
}

/// The answer to our pull request was lost, and a third server is the home by
/// now.
#[tokio::test]
async fn a_pull_request_nobody_knows_of_is_closed_or_named_at_the_end() {
    for (step, close_fails) in [
        ("sending_home", false),
        ("sending_home", true),
        ("home_landed", false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "");
        let b = new_server(tmp.path(), &mock).await;
        b.start().await;
        patch_record(&b, json!({"step": {"name": step}}));
        put_manifest(&mock, manifest_of(THIRD, ""));
        if close_fails {
            mock.fail_close_proposal(1);
        }
        let status = b.pass().await;
        assert_eq!(status["step"], "declined", "{status}");
        assert!(
            mock.calls().contains(&"close_proposal:1".to_string()),
            "{step}"
        );
        let b = restarted(b, &mock).await;
        let status = b.status().await;
        let said = status["last_error"].as_str().unwrap_or_default();
        assert!(said.contains(THIRD), "{status}");
        assert_eq!(said.contains("pull request #1"), close_fails, "{status}");
    }
}

/// A maintainer writes the change to `main` by hand and closes the pull
/// request.
#[tokio::test]
async fn a_change_made_by_hand_counts_although_the_pull_request_was_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    put_manifest(&mock, manifest_of(OTHER, ""));
    mock.set_proposal_state(1, ProposalState::Declined);
    // GitHub cannot say what the MANIFEST holds, so nothing ends yet.
    mock.fail_branch_head_offline("main");
    let status = b.pass().await;
    assert_eq!(status["step"], "waiting_merge", "{status}");
    mock.clear_branch_head_offline("main");
    b.eng
        .reflection_restore_tick(later() + Duration::from_secs(7200))
        .await;
    assert_taken_over(&b).await;
}

/// The cancel closed the pull request, and its last look at GitHub failed.
#[tokio::test]
async fn a_cancel_that_stops_half_way_opens_no_second_pull_request() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    patch_record(&b, json!({"step": {"name": "sending_home"}}));
    mock.before_next("close_proposal", |mock| {
        mock.fail_branch_head_offline("main");
    });
    let refused = b.cancel("ada").await.unwrap_err();
    assert!(refused.contains("cannot say right now"), "{refused}");
    let status = b.status().await;
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(status["number"], 1, "{status}");
    mock.clear_branch_head_offline("main");
    assert_eq!(b.pass().await["step"], "declined");
    assert_eq!(mock.proposal_body(2), None, "no second pull request");
}

/// The credential may write files and not list pull requests.
#[tokio::test]
async fn without_a_branch_of_ours_no_pull_request_is_looked_for() {
    for cancel in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "sharing: direct\n");
        let b = new_server(tmp.path(), &mock).await;
        mock.fail_open_proposals();
        mock.set_offline_writes(true);
        b.start().await;
        mock.set_offline_writes(false);
        assert_eq!(record(&b)["step"]["name"], "sending_home");
        put_manifest(&mock, manifest_of(THIRD, "sharing: direct\n"));
        let status = if cancel {
            b.cancel("ada").await.unwrap()
        } else {
            b.pass().await
        };
        assert_eq!(status["step"], "declined", "{status}");
    }
}

#[tokio::test]
async fn a_home_that_moved_on_after_our_commit_is_not_taken_back() {
    for (home, cancel) in [(THIRD, false), (HOME, false), (THIRD, true), (HOME, true)] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "sharing: direct\n");
        let b = landed_with_a_conflict(tmp.path(), &mock).await;
        let refused = b.cancel("ada").await.unwrap_err();
        assert!(refused.contains("on GitHub already"), "{refused}");
        let before = tree(&b.folder());
        let moved = put_manifest(&mock, manifest_of(home, "sharing: direct\n"));
        let status = if cancel {
            b.cancel("ada").await.unwrap()
        } else {
            b.pass().await
        };
        assert_eq!(mock.branch_commit("main"), Some(moved), "no second commit");
        assert_eq!(status["step"], "declined", "{status}");
        if !cancel {
            let said = status["last_error"].as_str().unwrap_or_default();
            assert!(said.contains(home), "{status}");
        }
        assert_eq!(tree(&b.folder()), before);
        assert_eq!(mock.proposal_body(1), None);
    }
}

/// The change was never sent, and meanwhile the home went to a third server.
#[tokio::test]
async fn a_home_somebody_else_took_first_is_not_taken_from_them() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    mock.set_offline_writes(true);
    b.start().await;
    mock.set_offline_writes(false);
    let moved = put_manifest(&mock, manifest_of(THIRD, "sharing: direct\n"));
    let status = b.pass().await;
    assert_eq!(mock.branch_commit("main"), Some(moved));
    assert_eq!(status["step"], "declined", "{status}");
    assert!(status["last_error"].to_string().contains(THIRD), "{status}");
}

#[tokio::test]
async fn a_start_without_a_usable_credential_saves_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let main = mock.branch_commit("main");
    b.eng.refuse_next_personal_credential();
    b.try_start().await.unwrap_err();
    assert!(!record_file(&b).exists());
    assert_eq!(mock.branch_commit("main"), main);
    b.start().await;
    assert_taken_over(&b).await;
}

#[tokio::test]
async fn another_admin_cancels_with_the_credential_that_works() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    // Neither the account that started nor the one that cancels has one.
    b.eng.refuse_next_personal_credential();
    let status = b.cancel("ada").await.unwrap();
    assert_eq!(status["step"], "declined", "{status}");
    assert!(mock.calls().contains(&"close_proposal:1".to_string()));
}

#[tokio::test]
async fn a_change_that_was_never_sent_is_cancelled_without_github() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    mock.set_offline_writes(true);
    b.start().await;
    // It may have landed, and GitHub cannot say.
    mock.fail_branch_head_offline("main");
    let refused = b.cancel("ada").await.unwrap_err();
    assert!(refused.contains("may be on GitHub"), "{refused}");
    assert_eq!(b.status().await["step"], "changing_home");
    // Stopped before the first call.
    patch_record(&b, json!({"step": {"name": "changing_home"}}));
    let b = restarted(b, &mock).await;
    let status = b.cancel("ada").await.unwrap();
    assert_eq!(status["step"], "declined", "{status}");
}

#[tokio::test]
async fn a_start_by_another_admin_takes_a_failed_change_over() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    mock.set_offline_writes(true);
    b.start().await;
    let branch = takeover_branch(&b);
    mock.set_offline_writes(false);
    let status = b
        .eng
        .start_reflection_takeover("eng", guest("ada"), "ada")
        .await
        .unwrap();
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(record(&b)["by"], "ada");
    assert_eq!(takeover_branch(&b), branch);
}

/// The same server with its engine read-only.
async fn read_only(b: Instance, mock: &Arc<MockProvider>) -> Instance {
    let Instance { eng, dir } = restarted(b, mock).await;
    let eng = Arc::try_unwrap(eng).ok().unwrap().with_read_only(true);
    Instance {
        eng: Arc::new(eng),
        dir,
    }
}

#[tokio::test]
async fn a_read_only_restart_waits_with_the_home_and_with_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    mock.set_offline_writes(true);
    b.start().await;
    mock.set_offline_writes(false);
    let b = read_only(b, &mock).await;
    let (calls, main) = (mock.calls(), mock.branch_commit("main"));
    let status = b.pass().await;
    assert_eq!(mock.calls(), calls, "no write call");
    assert_eq!(mock.branch_commit("main"), main);
    assert_eq!(status["step"], "changing_home", "{status}");
    assert_eq!(status["can_cancel"], false, "{status}");
    let said = status["last_error"].as_str().unwrap_or_default();
    assert!(said.contains("read-only"), "{status}");

    // The home is here, and the folder waits half replaced.
    let b = restarted(b, &mock).await;
    let hold = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let run = tokio::spawn(async move { eng.reflection_restore_tick(later()).await });
    hold.reached().await;
    run.abort();
    let _ = run.await;
    std::fs::remove_file(b.folder().join("own.md")).unwrap();
    let before = tree(&b.folder());
    let b = read_only(b, &mock).await;
    let status = b.pass().await;
    assert_eq!(tree(&b.folder()), before);
    assert_eq!(status["step"], "restoring", "{status}");
    let said = status["last_error"].as_str().unwrap_or_default();
    assert!(said.contains("read-only"), "{status}");
    assert_eq!(b.state().await, "restoring");

    let b = restarted(b, &mock).await;
    b.pass().await;
    assert_taken_over(&b).await;
}

#[tokio::test]
async fn a_domain_made_read_only_or_switched_off_waits() {
    for (line, says) in [("read_only: on\n", "read-only"), ("", "switched off")] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "");
        let b = new_server(tmp.path(), &mock).await;
        mock.set_offline_writes(true);
        b.start().await;
        mock.set_offline_writes(false);
        let whole = b.local_manifest();
        let changed = if line.is_empty() {
            whole.replace("reflection: on\n", "reflection: off\n")
        } else {
            whole.replace("reflection: on\n", &format!("reflection: on\n{line}"))
        };
        std::fs::write(b.root().join("MANIFEST.md"), changed).unwrap();
        let calls = mock.calls();
        let status = b.pass().await;
        assert_eq!(mock.calls(), calls, "no write call: {line}");
        let said = status["last_error"].as_str().unwrap_or_default();
        assert!(said.contains(says), "{status}");
        assert_eq!(status["step"], "changing_home");
        assert_eq!(status["can_cancel"], line.is_empty(), "{status}");

        std::fs::write(b.root().join("MANIFEST.md"), &whole).unwrap();
        let status = b.pass().await;
        assert_eq!(status["step"], "waiting_merge", "{status}");

        // With the home here, the folder waits the same way.
        merge(&mock, 1, &takeover_branch(&b));
        let hold = b.eng.hold_next_reflection_swap();
        let eng = b.eng.clone();
        let run =
            tokio::spawn(async move { eng.origin_update(Some("eng"), &Scope::Unrestricted).await });
        hold.reached().await;
        run.abort();
        let _ = run.await;
        let whole = b.local_manifest();
        let changed = if line.is_empty() {
            whole.replace("reflection: on\n", "reflection: off\n")
        } else {
            whole.replace("reflection: on\n", &format!("reflection: on\n{line}"))
        };
        std::fs::write(b.root().join("MANIFEST.md"), changed).unwrap();
        let before = tree(&b.folder());
        let status = b.pass().await;
        assert_eq!(tree(&b.folder()), before);
        assert_eq!(status["step"], "restoring", "{status}");
        let said = status["last_error"].as_str().unwrap_or_default();
        assert!(said.contains(says), "{status}");
        std::fs::write(b.root().join("MANIFEST.md"), &whole).unwrap();
        b.pass().await;
        assert_taken_over(&b).await;
    }
}

#[tokio::test]
async fn only_an_instance_admin_stops_a_takeover() {
    use crate::rest::{Session, serve_fx};
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = stopped_in_the_swap(tmp.path(), &mock).await;
    let served = serve_fx(
        crate::fixture::Fx {
            tmp: tempfile::tempdir().unwrap(),
            engine: b.eng.clone(),
            root: b.root(),
        },
        true,
    )
    .await;
    served
        .auth
        .add_user(
            "boss",
            "boss",
            None,
            crystalline_service::rest::Role::Admin,
            "pw12345678",
        )
        .await
        .unwrap();
    let path = "/api/v1/domains/eng/reflection/restore/skip";
    let manager = Session::login(served.addr, "keeper").await;
    let (status, body) = manager.send(reqwest::Method::POST, path, None).await;
    assert_eq!(status, 403, "{body}");
    assert!(body.to_string().contains("instance admin"), "{body}");
    assert_eq!(b.status().await["step"], "restoring");
    let admin = Session::login(served.addr, "boss").await;
    let (status, body) = admin.send(reqwest::Method::POST, path, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(b.status().await["step"], "backup_held");
}

/// A restore that is no takeover stays a manager's to end.
#[tokio::test]
async fn a_manager_still_ends_an_ordinary_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let head = first_home(tmp.path(), &mock).await;
    mock.fail_tarball_of(&head, true);
    let b = instance(&tmp.path().join("b"), mock.clone(), HOME).await;
    b.connect().await;
    b.eng.skip_reflection_restore("eng", false).await.unwrap();
    assert_eq!(b.state().await, "on");
}

#[tokio::test]
async fn a_swap_waits_for_the_index_and_goes_on_with_the_next_try() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let before = tree(&b.folder());
    let pass = b.eng.hold_index_pass("eng", Duration::from_millis(20));
    let status = b.start().await;
    assert_eq!(status["step"], "restoring", "{status}");
    let said = status["last_error"].as_str().unwrap_or_default();
    assert!(said.contains("is being updated"), "{status}");
    assert_eq!(tree(&b.folder()), before);
    drop(pass);
    b.pass().await;
    assert_taken_over(&b).await;
}

/// The registration goes away while the backup is downloaded.
#[tokio::test]
async fn a_start_leaves_nothing_under_a_name_that_went_away() {
    for home in [OTHER, HOME] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "sharing: direct\n");
        let b = if home == OTHER {
            new_server(tmp.path(), &mock).await
        } else {
            home_with_other_pages(tmp.path(), &mock).await
        };
        let downloads = mock.tarball_calls();
        let gate = mock.block_tarball();
        let eng = b.eng.clone();
        let run = tokio::spawn(async move {
            eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
                .await
        });
        while mock.tarball_calls() == downloads {
            tokio::task::yield_now().await;
        }
        let main = mock.branch_commit("main");
        b.eng
            .unregister_domain("eng", &Scope::Unrestricted, false, &[])
            .await
            .unwrap();
        gate.send(true).unwrap();
        assert!(run.await.unwrap().is_err());
        assert!(!record_file(&b).exists());
        assert!(!marker(&b).exists());
        assert_eq!(mock.branch_commit("main"), main);
        assert_eq!(b.page("own.md"), OWN);
    }
}

/// The second start waited for one that was refused, so it says the reason
/// too and not that nothing runs.
#[tokio::test]
async fn a_start_that_waited_for_a_refused_one_is_refused_itself() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    let empty = mock.add_commit(BTreeMap::new());
    mock.set_branch(BACKUP_BRANCH, &empty);
    let downloads = mock.tarball_calls();
    let gate = mock.block_tarball();
    let open = async {
        while mock.tarball_calls() == downloads {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.send(true).unwrap();
    };
    let (one, two, ()) = tokio::join!(b.try_start(), b.try_start(), open);
    for refused in [one.unwrap_err(), two.unwrap_err()] {
        assert!(refused.contains("holds no backup"), "{refused}");
    }
}

#[tokio::test]
async fn unregistering_in_the_middle_of_a_replace_gives_the_old_folder_back() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = stopped_in_the_swap(tmp.path(), &mock).await;
    std::fs::remove_file(b.folder().join("own.md")).unwrap();
    b.put("PACT.md", "# From the backup\n");
    b.eng
        .unregister_domain("eng", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert_eq!(b.page("own.md"), OWN);
    assert!(!b.folder().join("PACT.md").exists());
    assert!(!record_file(&b).exists());
    assert!(!marker(&b).exists());
}

/// The same with a rename, which takes the state folder along.
#[tokio::test]
async fn a_start_leaves_nothing_under_either_name_of_a_rename() {
    for home in [OTHER, HOME] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "sharing: direct\n");
        let b = if home == OTHER {
            new_server(tmp.path(), &mock).await
        } else {
            home_with_other_pages(tmp.path(), &mock).await
        };
        let downloads = mock.tarball_calls();
        let gate = mock.block_tarball();
        let eng = b.eng.clone();
        let run = tokio::spawn(async move {
            eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
                .await
        });
        while mock.tarball_calls() == downloads {
            tokio::task::yield_now().await;
        }
        let main = mock.branch_commit("main");
        b.eng
            .rename_domain("eng", "vault", true, &Scope::Unrestricted)
            .await
            .unwrap();
        gate.send(true).unwrap();
        let said = run.await.unwrap().unwrap_err().to_string();
        assert!(said.contains("was renamed"), "{said}");
        let renamed = b.state_dir().with_file_name("vault");
        for dir in [b.state_dir(), renamed] {
            assert!(!dir.join("reflections-takeover.json").exists());
            assert!(!dir.join("reflections-restore.pending").exists());
        }
        assert_eq!(mock.branch_commit("main"), main);
        assert_eq!(b.page("own.md"), OWN);
    }
}

/// Nobody is told about the folder any more, so the log names the copy.
#[tokio::test]
async fn an_old_folder_that_cannot_go_back_is_named_in_the_log() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = stopped_in_the_swap(tmp.path(), &mock).await;
    let copy = b.status().await["set_aside"].as_str().unwrap().to_string();
    std::fs::write(Path::new(&copy).join("reflections/own.md"), "damaged").unwrap();
    let (logs, _guard) = crate::support::capture_logs();
    b.eng
        .unregister_domain("eng", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert!(
        logs.lines()
            .iter()
            .any(|l| l.starts_with("WARN") && l.contains(&format!("its copy is in {copy}"))),
        "{:?}",
        logs.lines()
    );
    assert!(Path::new(&copy).is_dir());
}

/// The watcher tells of a file once. When the swap fails, nothing else would
/// look at it.
#[tokio::test]
async fn a_failed_swap_still_indexes_what_changed_meanwhile() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let hold = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let run = tokio::spawn(async move {
        eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .unwrap()
    });
    hold.reached().await;
    let copy = b.status().await["set_aside"].as_str().unwrap().to_string();
    std::fs::remove_file(Path::new(&copy).join("complete.json")).unwrap();
    std::fs::write(
        b.root().join("runbooks/new.md"),
        engram("New", "runbooks/new", "- [fact] the walrus"),
    )
    .unwrap();
    b.eng
        .sync_paths("eng", vec!["runbooks/new.md".into()])
        .await
        .unwrap();
    // A reindex says that it left the domain out.
    let reindexed = b.eng.reindex(false).await.unwrap();
    assert_eq!(
        reindexed["skipped"],
        json!([{"domain": "eng", "restoring": true}])
    );
    hold.release();
    let status = run.await.unwrap();
    assert!(status["last_error"].is_string(), "{status}");
    let rows = b.eng.store();
    let id = rows.lock().await.domain_id("eng").await.unwrap().unwrap();
    let wanted = ["runbooks/new.md".to_string()];
    let indexed = rows.lock().await.base_paths(id, &wanted).await.unwrap();
    assert_eq!(indexed.len(), 1);
}

/// The wait for the gate turns index passes away too, and then gives up.
#[tokio::test]
async fn a_swap_that_never_began_still_indexes_what_changed_meanwhile() {
    for stop in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, "sharing: direct\n");
        let b = if stop {
            stopped_in_the_swap(tmp.path(), &mock).await
        } else {
            new_server(tmp.path(), &mock).await
        };
        let _pass = b.eng.hold_index_pass("eng", Duration::from_secs(2));
        let eng = b.eng.clone();
        let run = tokio::spawn(async move {
            if stop {
                eng.skip_reflection_restore("eng", true).await.map(drop)
            } else {
                eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
                    .await
                    .map(drop)
            }
        });
        // Until the swap waits, an index pass still gets in.
        while b.eng.reindex(false).await.unwrap()["skipped"] == json!([]) {
            tokio::task::yield_now().await;
        }
        let new = b.root().join("runbooks/new.md");
        std::fs::write(new, engram("New", "runbooks/new", "- [fact] the walrus")).unwrap();
        let wanted = ["runbooks/new.md".to_string()];
        b.eng.sync_paths("eng", wanted.to_vec()).await.unwrap();
        let rows = b.eng.store();
        let id = rows.lock().await.domain_id("eng").await.unwrap().unwrap();
        let indexed = rows.lock().await.base_paths(id, &wanted).await.unwrap();
        assert_eq!(indexed.len(), 0, "the swap waits, stop: {stop}");
        assert_eq!(run.await.unwrap().is_err(), stop);
        let indexed = rows.lock().await.base_paths(id, &wanted).await.unwrap();
        assert_eq!(indexed.len(), 1, "stop: {stop}");
    }
}

#[tokio::test]
async fn a_stop_during_the_download_works_before_a_file_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let b = home_with_other_pages(tmp.path(), &mock).await;
    let backup = mock.branch_commit(BACKUP_BRANCH).unwrap();
    mock.fail_tarball_of(&backup, true);
    assert!(b.try_start().await.is_err());
    mock.fail_tarball_of(&backup, false);
    let before = tree(&b.folder());
    // A restore whose first download failed, so the pass downloads again.
    let hold = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let run = tokio::spawn(async move {
        eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
    });
    hold.reached().await;
    run.abort();
    let _ = run.await;
    std::fs::remove_dir_all(b.state_dir().join("reflections-set-aside")).unwrap();
    let downloads = mock.tarball_calls();
    let gate = mock.block_tarball();
    let eng = b.eng.clone();
    let run = tokio::spawn(async move { eng.reflection_restore_tick(later()).await });
    while mock.tarball_calls() == downloads {
        tokio::task::yield_now().await;
    }
    let eng = b.eng.clone();
    let stop = tokio::spawn(async move { eng.skip_reflection_restore("eng", true).await });
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    gate.send(true).unwrap();
    run.await.unwrap();
    stop.await.unwrap().unwrap();
    assert_eq!(b.status().await["step"], "backup_held");
    assert_eq!(tree(&b.folder()), before);
    assert!(
        !b.state_dir().join("reflections-set-aside").exists(),
        "no copy was needed"
    );
}

#[tokio::test]
async fn a_stop_during_the_replace_waits_and_gives_the_old_folder_back() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let before = tree(&b.folder());
    let hold = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let run = tokio::spawn(async move {
        eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .unwrap()
    });
    hold.reached().await;
    let eng = b.eng.clone();
    let stop = tokio::spawn(async move { eng.skip_reflection_restore("eng", true).await });
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    hold.release();
    run.await.unwrap();
    stop.await.unwrap().unwrap();
    let status = b.status().await;
    assert_eq!(status["step"], "backup_held", "{status}");
    assert_eq!(tree(&b.folder()), before);
    assert_eq!(b.state().await, "on");
}

#[tokio::test]
async fn the_preview_tells_no_time_of_another_domains_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "sharing: direct\n");
    let b = new_server(tmp.path(), &mock).await;
    let parent = mock.branch_commit(BACKUP_BRANCH).unwrap();
    let mut files: Tree = mock
        .commit_paths(&parent)
        .into_iter()
        .map(|p| (p.clone(), mock.commit_file(&parent, &p).unwrap()))
        .collect();
    mock.set_commit_time(Some(1_700_000_000));
    let alone = b.eng.reflection_takeover_preview("eng").await.unwrap();
    assert_eq!(alone["backup_at"], "2023-11-14T22:13:20Z", "{alone}");
    files.insert("two/reflections/b.md".into(), b"# B\n".to_vec());
    let both = mock.add_commit_on(files, Some(&parent));
    mock.set_branch(BACKUP_BRANCH, &both);
    let shared = b.eng.reflection_takeover_preview("eng").await.unwrap();
    assert_eq!(shared["backup_at"], Value::Null, "{shared}");
}

#[tokio::test]
async fn the_preview_wants_the_folder_too() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, "");
    let b = new_server(tmp.path(), &mock).await;
    std::fs::rename(b.root(), b.dir.join("away")).unwrap();
    std::fs::create_dir_all(b.root()).unwrap();
    let shown = b.eng.reflection_takeover_preview("eng").await.unwrap_err();
    let started = b.try_start().await.unwrap_err();
    assert_eq!(shown.to_string(), started);
    assert!(started.contains("holds no MANIFEST.md"), "{started}");
}

/// The notes of who edited which page since the last backup.
fn noted(b: &Instance) -> String {
    std::fs::read_to_string(b.state_dir().join("reflections-editors.json")).unwrap_or_default()
}

/// The notes speak of the folder that was replaced: they go when the backup
/// is in its place, and not before, because a stop gives the old folder back.
#[tokio::test]
async fn the_names_for_the_next_backup_go_with_the_replaced_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge(HOME);
    let b = home_with_other_pages(tmp.path(), &mock).await;
    let edit = |path: &str| write(path, "# Page\n\nText.\n");
    let by = |name: &str| crystalline_service::ReflectionCaller::person(Scope::Unrestricted, name);
    b.eng
        .write_reflection(&edit("noted.md"), &by("anna-login"))
        .await
        .unwrap();
    assert!(noted(&b).contains("anna-login"));

    let hold = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let run = tokio::spawn(async move {
        eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .unwrap()
    });
    hold.reached().await;
    run.abort();
    let _ = run.await;
    assert!(noted(&b).contains("anna-login"), "not finished yet");
    let b = restarted_as(b, &mock, HOME).await;
    b.eng.skip_reflection_restore("eng", true).await.unwrap();
    assert!(b.folder().join("noted.md").exists());
    assert!(noted(&b).contains("anna-login"), "the old folder is back");

    let status = b.resolve(BackupChoice::RestoreAgain).await;
    assert_eq!(status["step"], "done", "{status}");
    assert!(!b.folder().join("noted.md").exists());
    assert!(!noted(&b).contains("anna-login"), "{}", noted(&b));

    // A stop at the very end: the edits of the restored folder go with it.
    b.eng
        .write_reflection(&edit("later.md"), &by("jordi-login"))
        .await
        .unwrap();
    assert!(noted(&b).contains("jordi-login"));
    std::fs::write(marker(&b), "{}").unwrap();
    let b = restarted_as(b, &mock, HOME).await;
    b.eng.skip_reflection_restore("eng", true).await.unwrap();
    assert!(!b.folder().join("later.md").exists());
    assert!(!noted(&b).contains("jordi-login"), "{}", noted(&b));
}

async fn restarted_as(b: Instance, mock: &Arc<MockProvider>, url: &str) -> Instance {
    let dir = b.dir.clone();
    drop(b);
    instance(&dir, mock.clone(), url).await
}
