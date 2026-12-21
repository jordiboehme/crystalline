//! The guard of the backup: a branch head another server moved is not
//! written over, against the in-memory forge.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crystalline_remote::RemoteError;
use crystalline_remote::provider::OriginSpec;
use crystalline_remote::reflections_backup::{
    BACKUP_BRANCH, BackupOutcome, BackupState, backup_collected, collect_backup,
};

use crate::mock::MockProvider;

/// One server with a Reflection of one page, backed up once.
struct Server {
    tmp: tempfile::TempDir,
    mock: MockProvider,
    spec: OriginSpec,
}

impl Server {
    async fn new(subpath: Option<&str>) -> Server {
        let server = Server {
            tmp: tempfile::tempdir().unwrap(),
            mock: MockProvider::new(),
            spec: OriginSpec {
                repo: "team/knowledge".to_string(),
                subpath: subpath.map(str::to_string),
                branch: "main".to_string(),
            },
        };
        server.write("a.md", "# A\n");
        assert!(matches!(
            server.back_up(true).await.unwrap(),
            BackupOutcome::Committed { .. }
        ));
        server
    }

    fn root(&self) -> PathBuf {
        self.tmp.path().join("domain")
    }

    fn state_dir(&self) -> PathBuf {
        self.tmp.path().join("state")
    }

    fn write(&self, inner: &str, text: &str) {
        let path = self.root().join("reflections").join(inner);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn state_file(&self) -> PathBuf {
        self.state_dir().join("reflections-backup.json")
    }

    fn state(&self) -> BackupState {
        serde_json::from_slice(&std::fs::read(self.state_file()).unwrap()).unwrap()
    }

    async fn back_up(&self, guard: bool) -> Result<BackupOutcome, RemoteError> {
        let files = collect_backup(&self.spec, &self.root()).unwrap();
        backup_collected(
            &self.mock,
            &self.spec,
            &self.state_dir(),
            "Back up",
            files,
            &BTreeSet::new(),
            guard,
        )
        .await
    }

    fn head(&self) -> String {
        self.mock.branch_commit(BACKUP_BRANCH).unwrap()
    }

    /// Another server commits `path` on the head of the backup branch.
    fn foreign_commit(&self, path: &str, text: &str) -> String {
        let head = self.head();
        let mut files = self.mock.commit_tree(&head).unwrap();
        files.insert(path.to_string(), text.as_bytes().to_vec());
        let commit = self.mock.add_commit(files, Some(&head));
        self.mock.set_branch(BACKUP_BRANCH, &commit);
        commit
    }

    /// What of the forge a refused backup must leave alone.
    fn forge_state(&self) -> (String, Vec<String>, Vec<u8>) {
        (
            self.head(),
            self.mock
                .calls()
                .into_iter()
                .filter(|call| !call.starts_with("branch_ref:"))
                .collect(),
            std::fs::read(self.state_file()).unwrap(),
        )
    }
}

#[tokio::test]
async fn a_foreign_head_is_not_written_over() {
    let server = Server::new(None).await;
    let foreign = server.foreign_commit("reflections/late.md", "# Late\n");
    server.write("a.md", "# A, changed\n");
    let before = server.forge_state();
    assert_eq!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::HeadMoved {
            head: foreign.clone()
        }
    );
    assert_eq!(server.forge_state(), before, "nothing was written");

    // Without the guard the backup writes over it, as it always did.
    assert!(matches!(
        server.back_up(false).await.unwrap(),
        BackupOutcome::Committed { .. }
    ));
    let tree = server.mock.commit_tree(&server.head()).unwrap();
    assert_eq!(tree.keys().collect::<Vec<_>>(), ["reflections/a.md"]);
}

#[tokio::test]
async fn a_foreign_head_is_reported_with_nothing_new_here_too() {
    let server = Server::new(None).await;
    let head = server.foreign_commit("reflections/a.md", "# Theirs\n");
    assert_eq!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::HeadMoved { head }
    );
}

#[tokio::test]
async fn a_crash_after_the_branch_moved_is_no_foreign_head() {
    let server = Server::new(None).await;
    let first = server.head();
    server.write("a.md", "# A, changed\n");
    server.mock.protect_branch(BACKUP_BRANCH, "no");
    server.back_up(true).await.unwrap_err();
    server.mock.unprotect_branch(BACKUP_BRANCH);
    let state = server.state();
    assert_eq!(state.head.as_deref(), Some(first.as_str()));
    let pending = state.pending_head.expect("saved before the branch moves");

    // The branch did move, and the answer never arrived.
    server.mock.set_branch(BACKUP_BRANCH, &pending);
    server.write("b.md", "# B\n");
    assert!(matches!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::Committed { .. }
    ));
    let tree = server.mock.commit_tree(&server.head()).unwrap();
    assert_eq!(tree.len(), 2);
    let state = server.state();
    assert_eq!(state.head, Some(server.head()));
    assert_eq!(state.pending_head, None);
}

#[tokio::test]
async fn a_move_that_never_happened_does_not_hide_a_foreign_head() {
    let server = Server::new(None).await;
    server.write("a.md", "# A, changed\n");
    server.mock.protect_branch(BACKUP_BRANCH, "no");
    server.back_up(true).await.unwrap_err();
    server.mock.unprotect_branch(BACKUP_BRANCH);
    let head = server.foreign_commit("reflections/late.md", "# Late\n");
    assert_eq!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::HeadMoved { head }
    );
}

#[tokio::test]
async fn another_subpaths_commit_is_no_foreign_head() {
    let server = Server::new(Some("kb/eng")).await;
    server.foreign_commit("kb/ops/reflections/a.md", "# Ops\n");
    server.write("a.md", "# A, changed\n");
    assert!(matches!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::Committed { files: 1, .. }
    ));
    let tree = server.mock.commit_tree(&server.head()).unwrap();
    assert_eq!(tree["kb/ops/reflections/a.md"], b"# Ops\n");
    assert_eq!(tree["kb/eng/reflections/a.md"], b"# A, changed\n");

    // The same after a crash: the other domain committed on our own commit.
    server.write("a.md", "# A, again\n");
    server.mock.protect_branch(BACKUP_BRANCH, "no");
    server.back_up(true).await.unwrap_err();
    server.mock.unprotect_branch(BACKUP_BRANCH);
    let pending = server.state().pending_head.unwrap();
    server.mock.set_branch(BACKUP_BRANCH, &pending);
    server.foreign_commit("kb/ops/reflections/a.md", "# Ops 2\n");
    assert!(!matches!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::HeadMoved { .. }
    ));
}

/// A server that never backed up knows no head at all. A branch that holds
/// this domain's files belongs to another one, a branch without any does not.
#[tokio::test]
async fn without_a_saved_head_the_files_on_the_branch_decide() {
    let server = Server::new(Some("kb/eng")).await;
    let head = server.head();
    std::fs::remove_file(server.state_file()).unwrap();
    assert_eq!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::HeadMoved { head }
    );

    let ops = server.mock.add_commit(
        BTreeMap::from([("kb/ops/reflections/a.md".to_string(), b"# Ops\n".to_vec())]),
        None,
    );
    server.mock.set_branch(BACKUP_BRANCH, &ops);
    assert!(matches!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::Committed { .. }
    ));
}

/// A comparison that cannot be made says nothing, so the guard holds.
#[tokio::test]
async fn a_comparison_cut_short_counts_as_a_foreign_head() {
    let server = Server::new(Some("kb/eng")).await;
    let head = server.foreign_commit("kb/ops/reflections/a.md", "# Ops\n");
    server.mock.set_truncate(true);
    assert_eq!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::HeadMoved { head: head.clone() }
    );
    server.mock.set_truncate(false);
    server.mock.gc_commit(&server.state().head.unwrap());
    assert_eq!(
        server.back_up(true).await.unwrap(),
        BackupOutcome::HeadMoved { head }
    );
}

#[test]
fn a_state_file_from_before_the_pending_head_loads() {
    let state: BackupState =
        serde_json::from_str(r#"{"v":1,"head":"abc","files":{"reflections/a.md":"00"}}"#).unwrap();
    assert_eq!(state.head.as_deref(), Some("abc"));
    assert_eq!(state.pending_head, None);
}
