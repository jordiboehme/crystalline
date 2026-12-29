//! The MANIFEST commit of a takeover, against the in-memory forge.

use std::collections::BTreeMap;

use crystalline_remote::RemoteError;
use crystalline_remote::provider::{OriginSpec, ProposalState};
use crystalline_remote::reflections_takeover::{
    HomeChange, HomeKey, change_home, note_branch, retire_branches,
};

use crate::mock::MockProvider;

const BRANCH: &str = "crystalline/takeover-eng-0a1b2c3d";
const OLD: &str = "reflection_home: https://old.example.com";
const NEW: &str = "reflection_home: https://new.example.com";

fn spec(subpath: Option<&str>) -> OriginSpec {
    OriginSpec {
        repo: "team/knowledge".to_string(),
        subpath: subpath.map(str::to_string),
        branch: "main".to_string(),
    }
}

fn manifest(home: &str, body: &str) -> Vec<u8> {
    format!("---\ntype: manifest\n{home}\n---\n{body}\n").into_bytes()
}

fn files(pairs: &[(&str, Vec<u8>)]) -> BTreeMap<String, Vec<u8>> {
    pairs
        .iter()
        .map(|(path, bytes)| (path.to_string(), bytes.clone()))
        .collect()
}

/// `main` with a MANIFEST that names the old home, and one engram.
fn forge() -> (MockProvider, String) {
    let mock = MockProvider::new();
    let head = mock.add_commit(
        files(&[
            ("MANIFEST.md", manifest(OLD, "# Eng")),
            ("notes/a.md", b"# A\n".to_vec()),
        ]),
        None,
    );
    mock.set_branch("main", &head);
    (mock, head)
}

fn edit(text: &str) -> Result<String, RemoteError> {
    Ok(text.replace(OLD, NEW))
}

async fn change(mock: &MockProvider, direct: bool) -> Result<HomeChange, RemoteError> {
    change_home(
        mock,
        &spec(None),
        HomeKey::Reflection,
        "eng",
        BRANCH,
        direct,
        &edit,
    )
    .await
}

fn count(mock: &MockProvider, call: &str) -> usize {
    mock.calls().iter().filter(|c| c.starts_with(call)).count()
}

/// The paths `commit` changed against `parent`, with nothing removed.
fn changed(mock: &MockProvider, parent: &str, commit: &str) -> Vec<String> {
    let before = mock.commit_tree(parent).unwrap();
    let after = mock.commit_tree(commit).unwrap();
    assert!(before.keys().all(|path| after.contains_key(path)));
    after
        .into_iter()
        .filter(|(path, bytes)| before.get(path) != Some(bytes))
        .map(|(path, _)| path)
        .collect()
}

#[tokio::test]
async fn a_direct_change_commits_only_the_manifest() {
    let (mock, head) = forge();
    let HomeChange::Committed { sha } = change(&mock, true).await.unwrap() else {
        panic!("expected a commit");
    };
    assert_eq!(mock.branch_commit("main"), Some(sha.clone()));
    assert_eq!(mock.commit_parents(&sha), Some(vec![head.clone()]));
    assert_eq!(changed(&mock, &head, &sha), ["MANIFEST.md"]);
    assert_eq!(
        mock.commit_tree(&sha).unwrap()["MANIFEST.md"],
        manifest(NEW, "# Eng")
    );
    assert_eq!(
        mock.commit_message(&sha).unwrap(),
        "Move the Reflection of eng to this server"
    );
    assert_eq!(mock.branch_commit(BRANCH), None);
    assert_eq!(count(&mock, "create_proposal"), 0);
}

#[tokio::test]
async fn a_domain_that_shares_by_pull_request_gets_one_of_its_own() {
    let (mock, head) = forge();
    let change = change(&mock, false).await.unwrap();
    assert_eq!(
        change,
        HomeChange::Proposed {
            number: 1,
            url: "https://github.test/pulls/1".to_string(),
            branch: BRANCH.to_string(),
        }
    );
    assert_eq!(mock.branch_commit("main"), Some(head.clone()));
    assert_eq!(count(&mock, "update_branch"), 0, "main is never tried");
    let commit = mock.branch_commit(BRANCH).unwrap();
    assert_eq!(changed(&mock, &head, &commit), ["MANIFEST.md"]);
    let request = mock.proposal_request(1).unwrap();
    assert_eq!(request.title, "Move the Reflection of eng to this server");
    assert_eq!(
        request.body,
        "This changes only the MANIFEST of the domain eng: the server https://new.example.com becomes the home of its Reflection. After the merge that server restores the Reflection from the branch `crystalline/reflections`."
    );
    assert_eq!(request.branch, BRANCH);
    assert_eq!(request.base_branch, "main");
}

#[tokio::test]
async fn an_evolve_move_changes_only_its_line_and_says_so() {
    const OLD_EVOLVE: &str = "evolve_home: https://old.example.com";
    const NEW_EVOLVE: &str = "evolve_home: https://new.example.com";
    const EVOLVE_BRANCH: &str = "crystalline/evolve-home-eng-0a1b2c3d";
    let mock = MockProvider::new();
    let both = |evolve: &str| manifest(&format!("{OLD}\n{evolve}"), "# Eng");
    let head = mock.add_commit(
        files(&[
            ("MANIFEST.md", both(OLD_EVOLVE)),
            ("notes/a.md", b"# A\n".to_vec()),
        ]),
        None,
    );
    mock.set_branch("main", &head);
    let edit = |text: &str| Ok(text.replace(OLD_EVOLVE, NEW_EVOLVE));
    let change = change_home(
        &mock,
        &spec(None),
        HomeKey::Evolve,
        "eng",
        EVOLVE_BRANCH,
        false,
        &edit,
    )
    .await
    .unwrap();
    assert!(matches!(change, HomeChange::Proposed { number: 1, .. }));
    let commit = mock.branch_commit(EVOLVE_BRANCH).unwrap();
    assert_eq!(changed(&mock, &head, &commit), ["MANIFEST.md"]);
    assert_eq!(
        mock.commit_tree(&commit).unwrap()["MANIFEST.md"],
        both(NEW_EVOLVE)
    );
    let title = "Move the evolve home of eng to this server";
    assert_eq!(mock.commit_message(&commit).unwrap(), title);
    let request = mock.proposal_request(1).unwrap();
    assert_eq!(request.title, title);
    assert_eq!(
        request.body,
        "This changes only the MANIFEST of the domain eng: the server https://new.example.com becomes the home of its scheduled evolve runs. After the merge the old home refuses scheduled evolve runs of this domain."
    );
}

#[tokio::test]
async fn a_refused_direct_commit_opens_a_pull_request() {
    let (mock, head) = forge();
    mock.protect_branch("main", "Changes must be made through a pull request.");
    assert!(matches!(
        change(&mock, true).await.unwrap(),
        HomeChange::Proposed { number: 1, .. }
    ));
    assert_eq!(mock.branch_commit("main"), Some(head.clone()));
    let commit = mock.branch_commit(BRANCH).unwrap();
    assert_eq!(changed(&mock, &head, &commit), ["MANIFEST.md"]);
    assert_eq!(
        count(&mock, "create_commit"),
        1,
        "the refused commit is used"
    );
}

#[tokio::test]
async fn a_branch_that_moved_once_is_retried_once() {
    let (mock, head) = forge();
    let theirs = mock.add_commit(
        files(&[
            ("MANIFEST.md", manifest(OLD, "# Eng, new words")),
            ("notes/a.md", b"# A\n".to_vec()),
            ("notes/b.md", b"# B\n".to_vec()),
        ]),
        Some(&head),
    );
    mock.move_branch_after_probe("main", &theirs, 1);
    let HomeChange::Committed { sha } = change(&mock, true).await.unwrap() else {
        panic!("expected a commit");
    };
    assert_eq!(mock.commit_parents(&sha), Some(vec![theirs.clone()]));
    assert_eq!(changed(&mock, &theirs, &sha), ["MANIFEST.md"]);
    assert_eq!(
        mock.commit_tree(&sha).unwrap()["MANIFEST.md"],
        manifest(NEW, "# Eng, new words"),
        "built from the MANIFEST at the new head"
    );
}

#[tokio::test]
async fn a_branch_that_moved_twice_is_an_error() {
    let (mock, head) = forge();
    let tree = mock.commit_tree(&head).unwrap();
    let second = mock.add_commit(tree.clone(), Some(&head));
    let third = mock.add_commit(tree, Some(&second));
    mock.move_branch_after_probe("main", &second, 1);
    mock.move_branch_after_probe("main", &third, 2);
    assert!(matches!(
        change(&mock, true).await,
        Err(RemoteError::NotFastForward { .. })
    ));
    assert_eq!(mock.branch_commit("main"), Some(third));
    assert_eq!(count(&mock, "update_branch"), 2);
}

#[tokio::test]
async fn an_unchanged_manifest_is_already_home() {
    let (mock, _) = forge();
    let same = |text: &str| Ok(text.to_string());
    for direct in [true, false] {
        assert_eq!(
            change_home(
                &mock,
                &spec(None),
                HomeKey::Reflection,
                "eng",
                BRANCH,
                direct,
                &same
            )
            .await
            .unwrap(),
            HomeChange::AlreadyHome
        );
    }
    assert!(mock.calls().iter().all(|c| !c.starts_with("create_")));
}

#[tokio::test]
async fn a_subpath_is_kept_in_the_path() {
    let mock = MockProvider::new();
    let head = mock.add_commit(
        files(&[
            ("MANIFEST.md", manifest(OLD, "# Another domain")),
            ("kb/eng/MANIFEST.md", manifest(OLD, "# Eng")),
        ]),
        None,
    );
    mock.set_branch("main", &head);
    for subpath in ["kb/eng", "/kb/eng/"] {
        mock.set_branch("main", &head);
        let HomeChange::Committed { sha } = change_home(
            &mock,
            &spec(Some(subpath)),
            HomeKey::Reflection,
            "eng",
            BRANCH,
            true,
            &edit,
        )
        .await
        .unwrap() else {
            panic!("expected a commit");
        };
        assert_eq!(changed(&mock, &head, &sha), ["kb/eng/MANIFEST.md"]);
    }
}

#[tokio::test]
async fn a_missing_manifest_and_a_refused_edit_change_nothing() {
    let (mock, head) = forge();
    let err = change_home(
        &mock,
        &spec(Some("kb")),
        HomeKey::Reflection,
        "eng",
        BRANCH,
        true,
        &edit,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RemoteError::NotADomain { .. }), "{err}");
    let refuse = |_: &str| Err(RemoteError::Refused("no".to_string()));
    let err = change_home(
        &mock,
        &spec(None),
        HomeKey::Reflection,
        "eng",
        BRANCH,
        true,
        &refuse,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RemoteError::Refused(_)), "{err}");
    assert_eq!(mock.branch_commit("main"), Some(head));
    assert!(mock.calls().iter().all(|c| !c.starts_with("create_")));
}

#[tokio::test]
async fn a_restart_finds_the_pull_request_it_opened() {
    let (mock, _) = forge();
    mock.protect_branch("main", "Changes must be made through a pull request.");
    let first = change(&mock, true).await.unwrap();
    assert!(matches!(first, HomeChange::Proposed { .. }));
    assert_eq!(change(&mock, true).await.unwrap(), first);
    assert_eq!(change(&mock, false).await.unwrap(), first);
    assert_eq!(count(&mock, "create_proposal"), 1);
    assert_eq!(count(&mock, "create_commit"), 1);
    assert_eq!(count(&mock, "update_branch"), 1, "main is not tried again");
}

#[tokio::test]
async fn a_restart_opens_the_pull_request_for_a_branch_that_has_none() {
    let (mock, head) = forge();
    let ours = mock.add_commit(
        files(&[
            ("MANIFEST.md", manifest(NEW, "# Eng")),
            ("notes/a.md", b"# A\n".to_vec()),
        ]),
        Some(&head),
    );
    mock.set_branch(BRANCH, &ours);
    // A pull request from a fork's branch of the same name, and one of ours
    // into another branch, are not this takeover's.
    mock.open_pull_request(3, BRANCH, Some("someone/knowledge"), "main");
    mock.open_pull_request(4, BRANCH, Some("team/knowledge"), "release");
    assert!(matches!(
        change(&mock, true).await.unwrap(),
        HomeChange::Proposed { number: 5, .. }
    ));
    assert_eq!(mock.branch_commit(BRANCH), Some(ours));
    assert_eq!(count(&mock, "create_branch"), 0);
    assert_eq!(count(&mock, "create_commit"), 0);
}

#[tokio::test]
async fn a_direct_commit_whose_answer_was_lost_is_already_home() {
    let (mock, _) = forge();
    let HomeChange::Committed { sha } = change(&mock, true).await.unwrap() else {
        panic!("expected a commit");
    };
    assert_eq!(change(&mock, true).await.unwrap(), HomeChange::AlreadyHome);
    assert_eq!(mock.branch_commit("main"), Some(sha));
    assert_eq!(count(&mock, "create_commit"), 1);
}

#[tokio::test]
async fn the_pull_request_names_the_new_home() {
    let (mock, _) = forge();
    change(&mock, false).await.unwrap();
    let body = mock.proposal_request(1).unwrap().body;
    assert!(body.contains("https://new.example.com"), "{body}");
}

/// A pull request is open from [`BRANCH`], and the state folder knows it.
async fn proposed(dir: &std::path::Path) -> MockProvider {
    let (mock, _) = forge();
    change(&mock, false).await.unwrap();
    note_branch(&mock, &spec(None), dir, BRANCH).await.unwrap();
    mock
}

#[tokio::test]
async fn our_branch_goes_once_its_pull_request_is_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = proposed(tmp.path()).await;
    assert!(
        !retire_branches(&mock, &spec(None), tmp.path())
            .await
            .unwrap(),
        "the pull request is open still"
    );
    assert!(mock.branch_commit(BRANCH).is_some());
    mock.set_proposal_state(1, ProposalState::Declined);
    assert!(
        retire_branches(&mock, &spec(None), tmp.path())
            .await
            .unwrap()
    );
    assert_eq!(mock.branch_commit(BRANCH), None);
    let calls = mock.calls().len();
    assert!(
        retire_branches(&mock, &spec(None), tmp.path())
            .await
            .unwrap()
    );
    assert_eq!(mock.calls().len(), calls, "nothing left, nothing asked");
}

#[tokio::test]
async fn a_branch_somebody_pushed_to_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = proposed(tmp.path()).await;
    mock.set_proposal_state(1, ProposalState::Declined);
    let ours = mock.branch_commit(BRANCH).unwrap();
    let theirs = mock.add_commit(mock.commit_tree(&ours).unwrap(), Some(&ours));
    mock.set_branch(BRANCH, &theirs);
    assert!(
        retire_branches(&mock, &spec(None), tmp.path())
            .await
            .unwrap()
    );
    assert_eq!(mock.branch_commit(BRANCH), Some(theirs));
}

#[tokio::test]
async fn a_failed_delete_is_tried_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = proposed(tmp.path()).await;
    mock.set_proposal_state(1, ProposalState::Declined);
    mock.fail_delete_branch(BRANCH, 502, "bad gateway");
    assert!(
        retire_branches(&mock, &spec(None), tmp.path())
            .await
            .is_err()
    );
    mock.heal_delete_branch(BRANCH);
    assert!(
        retire_branches(&mock, &spec(None), tmp.path())
            .await
            .unwrap()
    );
    assert_eq!(mock.branch_commit(BRANCH), None);
}
