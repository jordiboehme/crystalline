//! End-to-end lifecycle tests for the pull-side and share-side orchestration
//! in `crystalline_remote::ops` (`subscribe`, `pull`, `status`, `propose`,
//! `withdraw`, `resolve`), driven by an in-memory forge
//! ([`mock::MockProvider`]) rather than a live GitHub. Each test is a
//! scenario over throwaway tempdirs: subscribe a domain, move the mock forge
//! or edit the working tree, run the operation under test and assert what
//! landed on disk, in the origin state and (for `propose`) in the calls the
//! mock recorded.
//!
//! The mock is a faithful stand-in for a forge, read and write sides both: a
//! fake commit graph with parent links, per-branch ETags that bump on every
//! branch move, a compare computed from two commit snapshots, blobs
//! addressed by content hash, tarballs wrapped in the single top-level
//! directory GitHub uses, a settable proposal registry and a working
//! create-blob/tree/commit/branch/proposal path that produces genuine new
//! commits a later `pull` can merge in. It never reaches the network and
//! never panics on an injected fault (a garbage-collected base commit, a
//! forced truncation).

use std::collections::BTreeMap;
use std::path::Path;

use crystalline_core::Sharing;
use crystalline_remote::RemoteError;
use crystalline_remote::error::{PREVIEW_FALLS_BACK, preview_proposal_open_note};
use crystalline_remote::merge::ConflictKind;
use crystalline_remote::ops::{
    CommitReport, DIRECT_NO_AMEND, OriginStatusReport, PlannedAction, ProposeOutcome, PullReport,
    Resolution, ShareOptions, SubscribeReport, declared_reflection_mode, propose, propose_preview,
    pull, resolve, status, status_of_state, subscribe, tip_stamps, unshared_base, unshared_sources,
    withdraw,
};
use crystalline_remote::provider::{
    Feedback, OriginSpec, ProposalRequest, ProposalState, Provider,
};
use crystalline_remote::state::{
    BaseStamp, BranchKept, Conflict, FeedbackItem, FeedbackKind, KeptKind, OriginState, Proposal,
    ProposalStatus, ProposedChange, ProposedFile, QueuedBranch, RetireWhy, new_conflict_id,
    read_base_file, read_conflict_files,
};

use crystalline_remote::git_blob_sha;

use crate::mock::{MockProvider, sha256_hex};

/// The origin every scenario tracks: one repository, the whole repository as
/// the domain (no subpath) and a `main` branch.
fn spec() -> OriginSpec {
    OriginSpec {
        repo: "team/knowledge".to_string(),
        subpath: None,
        branch: "main".to_string(),
    }
}

/// Builds a repo-relative path -> content map from string/bytes pairs.
fn commit_files(pairs: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
    pairs
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_vec()))
        .collect()
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

fn write(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

/// Subscribes a fresh domain at `commit`, returning the working-tree root, the
/// state directory (both kept alive by the returned tempdirs) and the report.
struct Subscribed {
    _work: tempfile::TempDir,
    _state: tempfile::TempDir,
    domain_root: std::path::PathBuf,
    state_dir: std::path::PathBuf,
}

async fn subscribe_at(mock: &MockProvider, commit: &str) -> (Subscribed, SubscribeReport) {
    mock.set_branch("main", commit);
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let domain_root = work.path().join("domain");
    let state_dir = state.path().join("origin");
    let report = subscribe(
        mock,
        &spec(),
        &domain_root,
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .expect("subscribe should succeed");
    (
        Subscribed {
            _work: work,
            _state: state,
            domain_root,
            state_dir,
        },
        report,
    )
}

fn load_state(state_dir: &Path) -> OriginState {
    OriginState::load(state_dir).unwrap().unwrap()
}

/// Whether a recorded mock call mutated the forge: the creating and updating
/// calls plus the two cleanup calls a supersede performs. Every read-only
/// operation (a probe, a compare, a blob or tarball fetch, a state or feedback
/// read, an open-proposal listing) is excluded, so a filter over this counts
/// exactly the writes a preview must never make.
fn is_write_call(call: &str) -> bool {
    call.starts_with("create_")
        || call.starts_with("update_")
        || call.starts_with("delete_branch")
        || call.starts_with("close_proposal")
}

/// Subscribes a fresh domain at `commit` against `spec`, with the working
/// tree rooted at a directory named `domain_name` (rather than the fixed
/// `"domain"` name [`subscribe_at`] uses), for share-side tests that need a
/// distinctively named working tree or a subpath spec. The domain's display
/// name for `propose`'s branch slug and generated title and body is a
/// separate argument passed straight to `propose`, not derived from this
/// basename.
async fn subscribe_named(
    mock: &MockProvider,
    spec: &OriginSpec,
    commit: &str,
    domain_name: &str,
) -> Subscribed {
    mock.set_branch(&spec.branch, commit);
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let domain_root = work.path().join(domain_name);
    let state_dir = state.path().join("origin");
    subscribe(
        mock,
        spec,
        &domain_root,
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .expect("subscribe should succeed");
    Subscribed {
        _work: work,
        _state: state,
        domain_root,
        state_dir,
    }
}

/// Subscribe a fresh single-file domain, make one local edit and share it,
/// returning the subscription and the created proposal's report. The starting
/// point for every living-proposal scenario: one open proposal, one commit on
/// its branch, one recorded head.
async fn shared_once(mock: &MockProvider) -> (Subscribed, crystalline_remote::ops::ProposeReport) {
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(mock, &c1).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let outcome = propose(
        mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };
    (sub, report)
}

/// Writes a recorded author onto saved proposals, standing in for shares that
/// went out on other people's credentials before this test's own call.
fn set_authors(state_dir: &Path, authors: &[(u64, &str)]) {
    let mut st = load_state(state_dir);
    for (number, login) in authors {
        let record = st
            .proposals
            .iter_mut()
            .find(|p| p.number == *number)
            .expect("the proposal to attribute is recorded");
        record.author_login = Some((*login).to_string());
    }
    st.save(state_dir).unwrap();
}

/// Overwrites the saved base commit, the corruption scenario 11 needs to force
/// the compare-404 re-baseline path.
fn set_base_commit(state_dir: &Path, commit: &str) {
    let mut st = load_state(state_dir);
    st.base_commit = commit.to_string();
    st.save(state_dir).unwrap();
}

/// Seeds an open, single-file proposal into the saved state so a later pull can
/// reconcile it once the mock marks the pull request merged or declined.
fn seed_proposal(state_dir: &Path, number: u64, path: &str, sha256: Option<String>) {
    let mut st = load_state(state_dir);
    st.proposals.push(Proposal {
        number,
        url: format!("https://example.test/pull/{number}"),
        branch: format!("crystalline/share-{number}"),
        title: format!("Share proposal {number}"),
        created_at: crystalline_core::time::now(),
        status: ProposalStatus::Open,
        files: vec![ProposedFile {
            path: path.to_string(),
            change: ProposedChange::Added,
            sha256,
            blob_sha: None,
            size: None,
        }],
        head_commit: None,
        pending_head_commit: None,
        base_commit: None,
        review_state: None,
        feedback: Vec::new(),
        updated_at: None,
        author_login: None,
    });
    st.save(state_dir).unwrap();
}

// Scenario 1: subscribe lays down the working tree, the base snapshot and the
// origin state; a missing MANIFEST is refused without touching the target; a
// non-empty target is adopted in place, keeping every local file.

#[tokio::test]
async fn scenario_01_subscribe_writes_tree_base_and_state() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha"),
            ("assets/logo.png", b"PNGDATA"),
        ]),
        None,
    );
    let (sub, report) = subscribe_at(&mock, &c1).await;

    assert_eq!(report.base_commit, c1);
    assert_eq!(report.files_written, 3);
    assert_eq!(report.engrams, 2, "two .md files, the png is not an engram");
    assert!(report.skipped_large.is_empty());

    // Working tree.
    assert_eq!(read(&sub.domain_root.join("MANIFEST.md")), b"# Manifest");
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha");
    assert_eq!(read(&sub.domain_root.join("assets/logo.png")), b"PNGDATA");

    // Base snapshot mirrors the working tree.
    assert_eq!(
        crystalline_remote::state::read_base_file(&sub.state_dir, "notes/a.md").unwrap(),
        Some(b"alpha".to_vec())
    );

    // Origin state.
    let st = OriginState::load(&sub.state_dir).unwrap().unwrap();
    assert_eq!(st.base_commit, c1);
    assert_eq!(st.repo, "team/knowledge");
    assert_eq!(st.branch, "main");
    assert_eq!(st.files.len(), 3);
    assert_eq!(
        st.files.get("notes/a.md"),
        Some(&BaseStamp {
            sha256: sha256_hex(b"alpha"),
            size: 5
        })
    );
    assert!(st.ref_etag.is_some());
}

/// A repository that holds CRLF markdown subscribes as LF on disk, keeps the
/// origin's bytes in the base, and reports no local change for it; a real
/// edit afterwards is still a local change.
#[tokio::test]
async fn subscribing_a_crlf_repository_writes_lf_and_reports_no_local_change() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            (
                "MANIFEST.md",
                b"---\r\ntype: manifest\r\n---\r\n\r\n# Manifest\r\n",
            ),
            ("notes/a.md", b"alpha\r\nbeta\r\n"),
            ("assets/data.csv", b"a,b\r\n1,2\r\n"),
        ]),
        None,
    );
    let (sub, report) = subscribe_at(&mock, &c1).await;
    assert_eq!(report.files_written, 3);
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha\nbeta\n");
    assert_eq!(
        read(&sub.domain_root.join("assets/data.csv")),
        b"a,b\r\n1,2\r\n",
        "an attachment is bytes and is never converted"
    );
    assert_eq!(
        crystalline_remote::state::read_base_file(&sub.state_dir, "notes/a.md").unwrap(),
        Some(b"alpha\r\nbeta\r\n".to_vec()),
        "the base keeps the origin's bytes"
    );

    let st = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(st.local_changes, 0, "line endings alone are not a change");

    write(&sub.domain_root.join("notes/a.md"), b"alpha\nedited\n");
    let st = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(st.local_changes, 1, "a real edit still is");
}

#[tokio::test]
async fn scenario_01_subscribe_without_manifest_is_not_a_domain_and_writes_nothing() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(commit_files(&[("notes/a.md", b"alpha")]), None);
    mock.set_branch("main", &c1);

    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let domain_root = work.path().join("domain");
    let state_dir = state.path().join("origin");

    let err = subscribe(
        &mock,
        &spec(),
        &domain_root,
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, crystalline_remote::RemoteError::NotADomain { .. }),
        "{err:?}"
    );
    // Nothing to suggest either: today's wording is the whole message,
    // proving it stays true and complete rather than gaining a dangling
    // "found nothing" clause.
    assert_eq!(
        err.to_string(),
        "team/knowledge does not look like a knowledge domain: no MANIFEST.md was found at the repository root"
    );
    assert!(!domain_root.exists(), "target must be untouched");
    assert!(OriginState::load(&state_dir).unwrap().is_none());
}

/// A repository whose only MANIFEST.md sits one folder down: the refusal
/// names it, and names it as the exact subpath a retry passes, so the caller
/// copies a fact it already held rather than guessing one and re-learning it
/// as folklore.
#[tokio::test]
async fn scenario_01_subscribe_names_a_manifest_found_one_folder_down() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("memory/MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha"),
        ]),
        None,
    );
    mock.set_branch("main", &c1);

    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let domain_root = work.path().join("domain");
    let state_dir = state.path().join("origin");

    let err = subscribe(
        &mock,
        &spec(),
        &domain_root,
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("memory/MANIFEST.md"), "{msg}");
    // Named as what it is passed as: the subpath is the `path` parameter, and
    // "pass memory" on its own reads like an instruction about something else.
    assert!(msg.contains("pass memory as the path"), "{msg}");
    assert!(!domain_root.exists(), "target must be untouched");
}

/// Two MANIFEST.md files at different depths: both are named, shallowest
/// first, so the caller sees the more likely candidate first without having
/// to compare paths itself.
#[tokio::test]
async fn scenario_01_subscribe_lists_manifests_at_two_depths_shallowest_first() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("archive/notes/MANIFEST.md", b"# Old manifest"),
            ("memory/MANIFEST.md", b"# Manifest"),
        ]),
        None,
    );
    mock.set_branch("main", &c1);

    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let domain_root = work.path().join("domain");
    let state_dir = state.path().join("origin");

    let err = subscribe(
        &mock,
        &spec(),
        &domain_root,
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    let memory_at = msg.find("memory/MANIFEST.md").expect(&msg);
    let archive_at = msg.find("archive/notes/MANIFEST.md").expect(&msg);
    assert!(
        memory_at < archive_at,
        "shallowest should be named first: {msg}"
    );
    assert!(
        msg.contains("pass memory or archive/notes as the path"),
        "{msg}"
    );
}

/// Asked for at a subpath that itself has no manifest, while one exists
/// nested under that same subpath: the candidate names the OTHER path,
/// repository-relative (the requested subpath folded back in), which is
/// exactly what a retry has to pass.
#[tokio::test]
async fn scenario_01_subscribe_at_a_subpath_names_a_manifest_found_elsewhere_under_it() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("wrong/memory/MANIFEST.md", b"# Manifest"),
            ("wrong/notes/a.md", b"alpha"),
        ]),
        None,
    );
    mock.set_branch("main", &c1);

    let requested = OriginSpec {
        repo: "team/knowledge".to_string(),
        subpath: Some("wrong".to_string()),
        branch: "main".to_string(),
    };

    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let domain_root = work.path().join("domain");
    let state_dir = state.path().join("origin");

    let err = subscribe(
        &mock,
        &requested,
        &domain_root,
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("no MANIFEST.md was found at wrong"), "{msg}");
    assert!(msg.contains("wrong/memory/MANIFEST.md"), "{msg}");
    assert!(msg.contains("pass wrong/memory as the path"), "{msg}");
}

#[tokio::test]
async fn scenario_01_subscribe_into_a_non_empty_directory_adopts_in_place() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha"),
            ("notes/team.md", b"team version"),
        ]),
        None,
    );
    mock.set_branch("main", &c1);

    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let domain_root = work.path().join("domain");
    // Pre-existing local knowledge: one file identical upstream, one whose
    // content differs and one upstream does not know about.
    write(&domain_root.join("MANIFEST.md"), b"# Manifest");
    write(&domain_root.join("notes/team.md"), b"local version");
    write(&domain_root.join("notes/local-only.md"), b"mine");
    let state_dir = state.path().join("origin");

    let report = subscribe(
        &mock,
        &spec(),
        &domain_root,
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .expect("a non-empty target is connected in place");

    assert!(report.adopted);
    assert_eq!(report.base_commit, c1);
    assert_eq!(
        report.files_written, 1,
        "only the upstream file with no local counterpart is materialized"
    );
    assert_eq!(
        report.local_changes, 2,
        "the differing file and the local-only file"
    );

    // Local content is never overwritten; the missing upstream file arrives.
    assert_eq!(read(&domain_root.join("notes/team.md")), b"local version");
    assert_eq!(read(&domain_root.join("notes/local-only.md")), b"mine");
    assert_eq!(read(&domain_root.join("notes/a.md")), b"alpha");

    // The base snapshot records upstream's side, so the kept local file is an
    // ordinary Modified change and the local-only file an Added one, exactly
    // what status, share and pull already understand.
    assert_eq!(
        crystalline_remote::state::read_base_file(&state_dir, "notes/team.md").unwrap(),
        Some(b"team version".to_vec())
    );
    let st = OriginState::load(&state_dir).unwrap().unwrap();
    assert_eq!(st.base_commit, c1);
    assert_eq!(st.files.len(), 3, "the base manifest is upstream's tree");
    let local = crystalline_remote::changes::detect_local_changes(&domain_root, &st.files).unwrap();
    let mut classified: Vec<(&str, &str)> = local
        .changes
        .iter()
        .map(|c| {
            let kind = match c {
                crystalline_remote::changes::LocalChange::Added { .. } => "added",
                crystalline_remote::changes::LocalChange::Modified { .. } => "modified",
                crystalline_remote::changes::LocalChange::Deleted { .. } => "deleted",
            };
            (kind, c.path())
        })
        .collect();
    classified.sort();
    assert_eq!(
        classified,
        vec![
            ("added", "notes/local-only.md"),
            ("modified", "notes/team.md"),
        ]
    );
}

// Scenario 2: a pull with no upstream movement reports up to date and writes
// nothing.

#[tokio::test]
async fn scenario_02_pull_with_no_movement_is_up_to_date() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert_eq!(
        report,
        PullReport {
            up_to_date: true,
            applied: vec![],
            merged: vec![],
            conflicts: vec![],
            proposals: vec![],
            skipped_large: vec![],
            re_baselined: false,
        }
    );
    // Working tree unchanged.
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha");
}

// Scenario 2b (0.19.2 item 8): an unchanged probe still moves last_checked.
//
// `settle_up_to_date` used to stamp and save `last_checked` only when a
// proposal transitioned or the etag moved, so a domain a poller checked every
// five minutes with nothing new upstream left its card frozen on whatever it
// last showed - 17 hours, once, on the real poller, while it kept running
// underneath the whole time. "Last checked" has to mean last checked, not
// last changed.

#[tokio::test]
async fn scenario_02b_an_unchanged_pull_still_moves_last_checked() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // `subscribe` already stamped `last_checked` once; back it off by a
    // day so a later "did it move forward" comparison cannot pass merely
    // because two `time::now()` calls landed in the same instant.
    let mut state = load_state(&sub.state_dir);
    let backdated = crystalline_core::time::now() - crystalline_core::time::hours(17);
    state.last_checked = Some(backdated);
    state.save(&sub.state_dir).unwrap();

    // The mock's branch has not moved since subscribe, so this pull reaches
    // `branch_head` with the etag `subscribe` recorded, which the mock
    // answers `HeadProbe::Unchanged` - exactly the branch under test.
    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(report.up_to_date, "the mock branch never moved: {report:?}");

    let after = load_state(&sub.state_dir);
    assert!(
        after.last_checked.is_some_and(|t| t > backdated),
        "an unchanged probe still stamps last_checked forward: before {backdated:?}, after {:?}",
        after.last_checked
    );
}

// Scenario 3: upstream edits a file the working tree never touched. The edit
// applies cleanly, the working tree matches upstream and the base advances.

#[tokio::test]
async fn scenario_03_upstream_edit_of_untouched_file_applies() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha revised upstream\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(!report.up_to_date);
    assert_eq!(report.applied, vec!["notes/a.md".to_string()]);
    assert!(report.merged.is_empty(), "a plain take is not a merge");
    assert!(report.conflicts.is_empty());

    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"alpha revised upstream\n"
    );

    let st = OriginState::load(&sub.state_dir).unwrap().unwrap();
    assert_eq!(st.base_commit, c2);
    assert_eq!(
        crystalline_remote::state::read_base_file(&sub.state_dir, "notes/a.md").unwrap(),
        Some(b"alpha revised upstream\n".to_vec())
    );
}

/// A markdown file the origin holds as CRLF is LF on disk. Untouched, it takes
/// an upstream change as a plain apply, not as a three-way merge.
#[tokio::test]
async fn an_untouched_lf_file_over_a_crlf_base_takes_upstream_without_a_merge() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha\r\nbeta\r\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha\nbeta\n");
    assert!(
        load_state(&sub.state_dir)
            .lf_digests
            .contains_key("notes/a.md"),
        "the LF digest is recorded beside the stamp"
    );

    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha\r\nrevised\r\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert_eq!(report.applied, vec!["notes/a.md".to_string()]);
    assert!(report.merged.is_empty(), "{:?}", report.merged);
    assert!(report.conflicts.is_empty());
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"alpha\nrevised\n"
    );
}

// Scenario 4: disjoint edits merge cleanly. A file only the working tree
// touched is left alone, a file only upstream touched is taken plainly and a
// file both sides touched in different regions is three-way merged; only the
// last counts as "merged".

#[tokio::test]
async fn scenario_04_disjoint_edits_merge_cleanly() {
    let base_c = b"# C\n\nSection A: base\n\nSection B: base\n";
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"A base\n"),
            ("notes/b.md", b"B base\n"),
            ("notes/c.md", base_c),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // Local edits: file A (upstream leaves it alone) and file C section A.
    write(&sub.domain_root.join("notes/a.md"), b"A local\n");
    let local_c = b"# C\n\nSection A: LOCAL\n\nSection B: base\n";
    write(&sub.domain_root.join("notes/c.md"), local_c);

    // Upstream edits: file B and file C section B; file A unchanged upstream.
    let upstream_c = b"# C\n\nSection A: base\n\nSection B: UPSTREAM\n";
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"A base\n"),
            ("notes/b.md", b"B upstream\n"),
            ("notes/c.md", upstream_c),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(!report.up_to_date);
    assert_eq!(
        report.applied,
        vec!["notes/b.md".to_string(), "notes/c.md".to_string()]
    );
    assert_eq!(report.merged, vec!["notes/c.md".to_string()]);
    assert!(report.conflicts.is_empty());

    // File A keeps the local edit, B takes upstream, C carries both edits.
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"A local\n");
    assert_eq!(read(&sub.domain_root.join("notes/b.md")), b"B upstream\n");
    assert_eq!(
        read(&sub.domain_root.join("notes/c.md")),
        b"# C\n\nSection A: LOCAL\n\nSection B: UPSTREAM\n"
    );
}

// Scenario 5: a same-line conflict leaves the local file byte-identical,
// records the conflict with readable copies, still advances the base to head
// and does not duplicate the conflict on a second, movement-free pull.

#[tokio::test]
async fn scenario_05_same_line_conflict_records_and_advances_base() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    write(&sub.domain_root.join("notes/a.md"), b"line one LOCAL\n");

    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one UPSTREAM\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(report.applied.is_empty());
    assert_eq!(report.conflicts.len(), 1);
    let conflict = &report.conflicts[0];
    assert_eq!(conflict.path, "notes/a.md");
    assert_eq!(
        conflict.kind,
        crystalline_remote::merge::ConflictKind::EditEdit
    );
    assert_eq!(conflict.base_commit, c1);
    assert_eq!(conflict.upstream_commit, c2);

    // Local file untouched.
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"line one LOCAL\n"
    );

    // Conflict copies readable, both sides preserved.
    let (base_copy, upstream_copy) = read_conflict_files(&sub.state_dir, &conflict.id).unwrap();
    assert_eq!(base_copy, Some(b"line one\n".to_vec()));
    assert_eq!(upstream_copy, Some(b"line one UPSTREAM\n".to_vec()));

    // Base still advanced to head, conflicted path included.
    let st = load_state(&sub.state_dir);
    assert_eq!(st.base_commit, c2);
    assert_eq!(
        crystalline_remote::state::read_base_file(&sub.state_dir, "notes/a.md").unwrap(),
        Some(b"line one UPSTREAM\n".to_vec())
    );

    // A second pull with no upstream movement records no duplicate conflict.
    let report2 = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(report2.up_to_date);
    assert!(report2.conflicts.is_empty());
    assert_eq!(load_state(&sub.state_dir).conflicts.len(), 1);
}

// Scenario 6: upstream deletes a file the working tree edited. The result is an
// edit/delete conflict with the local file left intact.

#[tokio::test]
async fn scenario_06_upstream_delete_of_locally_edited_file_conflicts() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"content\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    write(&sub.domain_root.join("notes/a.md"), b"locally edited\n");

    let c2 = mock.add_commit(commit_files(&[("MANIFEST.md", b"# Manifest")]), Some(&c1));
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(
        report.conflicts[0].kind,
        crystalline_remote::merge::ConflictKind::EditDelete
    );
    // Local file intact.
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"locally edited\n"
    );

    // Base advanced: the path is gone from the base snapshot.
    let st = load_state(&sub.state_dir);
    assert_eq!(st.base_commit, c2);
    assert!(!st.files.contains_key("notes/a.md"));
    let (base_copy, upstream_copy) =
        read_conflict_files(&sub.state_dir, &report.conflicts[0].id).unwrap();
    assert_eq!(base_copy, Some(b"content\n".to_vec()));
    assert_eq!(upstream_copy, None);
}

// Scenario 7: a proposal merged verbatim. The local file already equals both
// the proposed hash and the merged upstream content, so the pull consumes the
// proposal without conflict, moves it to history and attempts a branch delete.

#[tokio::test]
async fn scenario_07_proposal_merged_verbatim_is_consumed() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/e.md", b"existing\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // The shared content already lives in the working tree as a local addition.
    let shared = b"shared content\n";
    write(&sub.domain_root.join("notes/new.md"), shared);
    seed_proposal(&sub.state_dir, 1, "notes/new.md", Some(sha256_hex(shared)));

    // The merged pull request lands exactly the proposed content upstream.
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/e.md", b"existing\n"),
            ("notes/new.md", shared),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    mock.set_proposal_state(1, ProposalState::Merged);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(report.conflicts.is_empty());
    assert_eq!(report.proposals, vec![(1, ProposalStatus::Merged)]);

    let st = load_state(&sub.state_dir);
    assert!(st.proposals.is_empty(), "consumed out of the open list");
    assert_eq!(st.history.len(), 1);
    assert_eq!(st.history[0].number, 1);
    assert_eq!(st.history[0].status, ProposalStatus::Merged);

    assert!(
        mock.calls()
            .contains(&"delete_branch:crystalline/share-1".to_string()),
        "{:?}",
        mock.calls()
    );
    assert_eq!(read(&sub.domain_root.join("notes/new.md")), shared);
}

// Scenario 8: a reviewer amended the proposal before merging. The local file
// still equals the proposed hash, so the amended upstream content wins silently
// with no conflict.

#[tokio::test]
async fn scenario_08_reviewer_amended_proposal_takes_upstream() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    let (sub, _) = subscribe_at(&mock, &c1).await;

    let proposed = b"proposed content\n";
    write(&sub.domain_root.join("notes/new.md"), proposed);
    seed_proposal(
        &sub.state_dir,
        1,
        "notes/new.md",
        Some(sha256_hex(proposed)),
    );

    // Upstream landed a reviewer-amended version, different from the proposal.
    let amended = b"amended by the reviewer\n";
    let c2 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/new.md", amended)]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    mock.set_proposal_state(1, ProposalState::Merged);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(report.conflicts.is_empty(), "amendment wins silently");
    assert_eq!(report.applied, vec!["notes/new.md".to_string()]);
    assert_eq!(read(&sub.domain_root.join("notes/new.md")), amended);

    let st = load_state(&sub.state_dir);
    assert!(st.proposals.is_empty());
    assert_eq!(st.history[0].status, ProposalStatus::Merged);
}

// Scenario 9: the user edited the shared file after opening the proposal. The
// local file no longer equals the proposed hash and upstream differs too, so
// the override does not fire and the merge conflicts.

#[tokio::test]
async fn scenario_09_edited_after_share_falls_through_to_conflict() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // The proposal recorded one hash, but the working tree has since diverged.
    let local_after_share = b"user edited after sharing\n";
    write(&sub.domain_root.join("notes/new.md"), local_after_share);
    seed_proposal(
        &sub.state_dir,
        1,
        "notes/new.md",
        Some(sha256_hex(b"originally proposed\n")),
    );

    let upstream = b"reviewer merged version\n";
    let c2 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/new.md", upstream)]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    mock.set_proposal_state(1, ProposalState::Merged);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(
        report.conflicts[0].kind,
        crystalline_remote::merge::ConflictKind::AddAdd
    );
    // Local file untouched by the conflict.
    assert_eq!(
        read(&sub.domain_root.join("notes/new.md")),
        local_after_share
    );
    // The proposal still merged upstream, so it is consumed to history.
    let st = load_state(&sub.state_dir);
    assert!(st.proposals.is_empty());
    assert_eq!(st.history[0].status, ProposalStatus::Merged);
}

// Scenario 10: a proposal is declined without the branch moving. The pull stays
// up to date, records the declined transition and keeps the proposal in the
// open list marked declined.

#[tokio::test]
async fn scenario_10_declined_proposal_without_movement() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    write(&sub.domain_root.join("notes/new.md"), b"was proposed\n");
    seed_proposal(
        &sub.state_dir,
        7,
        "notes/new.md",
        Some(sha256_hex(b"was proposed\n")),
    );
    mock.set_proposal_state(7, ProposalState::Declined);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(report.up_to_date);
    assert_eq!(report.proposals, vec![(7, ProposalStatus::Declined)]);

    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1, "declined stays in the open list");
    assert_eq!(st.proposals[0].status, ProposalStatus::Declined);
    assert!(st.history.is_empty());

    // Status surfaces it as a declined proposal.
    let status_report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(status_report.declined_proposals.len(), 1);
    assert!(status_report.open_proposals.is_empty());
}

// Scenario 11: the base commit is gone upstream (history rewritten). The pull
// re-baselines onto head: upstream-only files materialize, a locally differing
// file is left untouched and later shows as a local change.

/// A re-baseline does not materialize a second copy of a file the domain
/// already holds under another spelling of the same name.
///
/// The head tree's paths are the origin's spellings; the working tree's are
/// this machine's. On a case-sensitive filesystem a re-cased file is invisible
/// to an existence test at the origin's spelling, so the head's copy lands
/// beside it. The outgoing base snapshot is what maps one spelling to the
/// other, and it is still in hand at that moment.
///
/// Passes either way on a case-insensitive filesystem, where the two spellings
/// are one file; demonstrated on a case-sensitive APFS image.
#[tokio::test]
async fn a_re_baseline_writes_no_duplicate_at_a_recased_path() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"a v1\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // The one local change is a re-case, which the folding detector treats as
    // the same file rather than a delete and an add.
    std::fs::remove_file(sub.domain_root.join("notes/a.md")).unwrap();
    write(&sub.domain_root.join("notes/A.md"), b"a v1\n");

    // Head moves, still carrying the origin's spelling, and the recorded base
    // commit is gone so the pull re-baselines.
    let c2 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"a v2\n")]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    set_base_commit(&sub.state_dir, "ghost-commit");
    mock.gc_commit("ghost-commit");

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(report.re_baselined);
    assert!(
        !report.applied.contains(&"notes/a.md".to_string()),
        "the file is already here under the other spelling: {:?}",
        report.applied
    );

    let names: Vec<String> = std::fs::read_dir(sub.domain_root.join("notes"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.eq_ignore_ascii_case("a.md"))
        .collect();
    assert_eq!(
        names,
        vec!["A.md".to_string()],
        "exactly one copy of the engram, at the spelling on disk"
    );
    assert_eq!(read(&sub.domain_root.join("notes/A.md")), b"a v1\n");
}

#[tokio::test]
async fn scenario_11_missing_base_commit_re_baselines() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"a v1\n"),
            ("notes/b.md", b"b v1\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // The working tree has a local edit to a.md.
    write(&sub.domain_root.join("notes/a.md"), b"a LOCAL\n");

    // Head moves and carries an extra upstream-only file.
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"a v1\n"),
            ("notes/b.md", b"b v1\n"),
            ("notes/extra.md", b"extra upstream\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    // The recorded base commit is now an unknown id the mock 404s on compare.
    set_base_commit(&sub.state_dir, "ghost-commit");
    mock.gc_commit("ghost-commit");

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(report.re_baselined);
    assert_eq!(report.applied, vec!["notes/extra.md".to_string()]);

    // Upstream-only file materialized, locally differing file untouched.
    assert_eq!(
        read(&sub.domain_root.join("notes/extra.md")),
        b"extra upstream\n"
    );
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"a LOCAL\n");

    let st = load_state(&sub.state_dir);
    assert_eq!(st.base_commit, c2);
    assert_eq!(
        crystalline_remote::state::read_base_file(&sub.state_dir, "notes/a.md").unwrap(),
        Some(b"a v1\n".to_vec()),
        "base re-baselined to the head content"
    );

    // Subsequent status reports a.md as a local change against the new base.
    let status_report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(status_report.local_changes, 1);
}

/// A re-baselining pull consumes the merged layer it finds, like every other
/// arm of `pull`.
///
/// This was the one arm that did not, and the gap had teeth: a merged record
/// still sitting in the chain blocks every repair around it, and that
/// refusal's way out is "pull this domain first". A domain whose base commit
/// is gone upstream takes THIS arm on every pull it will ever make, so the
/// advice named an operation that could not clear the record - the chain
/// stayed wedged for good.
#[tokio::test]
async fn a_re_baselining_pull_consumes_the_merge_it_finds() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;

    // The middle layer merged upstream while the trunk this domain records
    // was rewritten out of existence.
    mock.set_proposal_state(layers[1].number, ProposalState::Merged);
    let mut state = load_state(&sub.state_dir);
    state.base_commit = "ghost-commit".to_string();
    state.save(&sub.state_dir).unwrap();
    mock.gc_commit("ghost-commit");
    let moved = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    mock.set_branch("main", &moved);

    let before = mock.calls().len();
    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    let delta = mock.calls().split_off(before);

    assert!(report.re_baselined, "{report:?}");
    assert!(
        report
            .proposals
            .contains(&(layers[1].number, ProposalStatus::Merged)),
        "the pull reports where it reports every other consumption: {report:?}"
    );
    assert!(
        report.merged.is_empty(),
        "and says nothing in the three-way-merge field, which a re-baseline \
         never fills: {report:?}"
    );

    let state = load_state(&sub.state_dir);
    assert!(
        !state.proposals.iter().any(|p| p.number == layers[1].number),
        "the merged layer left the chain: {:?}",
        state.proposals
    );
    assert!(
        state
            .history
            .iter()
            .any(|p| p.number == layers[1].number && p.status == ProposalStatus::Merged),
        "and landed in history: {:?}",
        state.history
    );
    assert!(
        delta.contains(&format!("delete_branch:{}", layers[1].branch)),
        "its branch is cleaned up after the state is durable: {delta:?}"
    );
    assert_eq!(state.base_commit, moved, "on the new trunk");
}

// Scenario 12: an oversized upstream file is skipped with a warning, never
// written and never recorded in the base manifest.

#[tokio::test]
async fn scenario_12_oversized_upstream_file_is_skipped() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    let oversized = vec![b'x'; (crystalline_remote::changes::MAX_SHARED_FILE_BYTES + 1) as usize];
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha"),
            ("notes/huge.md", &oversized),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert_eq!(
        report.skipped_large,
        vec![("notes/huge.md".to_string(), oversized.len() as u64)]
    );
    assert!(report.applied.is_empty());
    assert!(!sub.domain_root.join("notes/huge.md").exists());

    let st = load_state(&sub.state_dir);
    assert!(!st.files.contains_key("notes/huge.md"));
    assert_eq!(st.base_commit, c2);
}

// Scenario 13: status works offline (behind is None) and, with a provider,
// reports whether the branch has moved ahead of the base.

#[tokio::test]
async fn scenario_13_status_offline_and_online() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // Offline: no probe, behind is unknown.
    let offline = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(offline.behind, None);
    assert_eq!(offline.repo, "team/knowledge");
    assert_eq!(offline.branch, "main");
    assert_eq!(offline.base_commit, c1);

    // Online, branch unmoved: not behind.
    let online_unmoved = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(online_unmoved.behind, Some(false));

    // Move the branch, then probe again: now behind.
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha revised\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let online_moved = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(online_moved.behind, Some(true));

    // A status probe that found the branch moved must not poison the stored
    // etag marker: a following pull still integrates the upstream change
    // rather than seeing a stale "unchanged" and skipping it.
    let after = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(!after.up_to_date);
    assert_eq!(after.applied, vec!["notes/a.md".to_string()]);
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"alpha revised\n"
    );
}

// Scenario 14: when compare reports truncation, the pull falls back to a
// whole-tree tarball diff and produces the same add/modify/remove change set.

#[tokio::test]
async fn scenario_14_truncated_compare_falls_back_to_tarball_diff() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"a1\n"),
            ("notes/b.md", b"b1\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // Upstream modifies a.md, adds c.md and removes b.md.
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"a2\n"),
            ("notes/c.md", b"c new\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    // Force the tarball-diff fallback path.
    mock.set_truncate(true);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(!report.up_to_date);
    let mut applied = report.applied.clone();
    applied.sort();
    assert_eq!(
        applied,
        vec![
            "notes/a.md".to_string(),
            "notes/b.md".to_string(),
            "notes/c.md".to_string()
        ]
    );
    assert!(report.merged.is_empty());

    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"a2\n");
    assert_eq!(read(&sub.domain_root.join("notes/c.md")), b"c new\n");
    assert!(!sub.domain_root.join("notes/b.md").exists());

    let st = load_state(&sub.state_dir);
    assert_eq!(st.base_commit, c2);
    assert!(!st.files.contains_key("notes/b.md"));
    assert_eq!(
        st.files.get("notes/a.md").unwrap().sha256,
        sha256_hex(b"a2\n")
    );
}

// --- share-side: propose, withdraw, resolve -----------------------------------

/// The origin every share-side scenario tracks, rooted at a `knowledge/`
/// subpath so tree writes exercise contract 3's repo-relative prefixing.
fn share_spec() -> OriginSpec {
    OriginSpec {
        repo: "team/knowledge".to_string(),
        subpath: Some("knowledge".to_string()),
        branch: "main".to_string(),
    }
}

fn sub_commit_files(pairs: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
    pairs
        .iter()
        .map(|(p, c)| (format!("knowledge/{p}"), c.to_vec()))
        .collect()
}

// Scenario 15 (a): propose happy path. Edit, add and delete locally, then
// propose: two blobs uploaded, a tree with three writes at repo-relative
// paths (the "knowledge/" subpath prefixed back on), the deletion carried as
// a `blob_sha: None` write, the commit parented on the base commit, the
// branch name matching the slug contract for a domain name needing
// sanitization, the PR opened against the tracked branch, the Proposal
// recorded with domain-relative paths and hashes, and the local files left
// exactly as they are.

#[tokio::test]
async fn scenario_15_propose_happy_path_creates_pr_and_records_proposal() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/keep.md", b"keep\n"),
            ("notes/edit.md", b"before\n"),
            ("notes/gone.md", b"bye\n"),
        ]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "Brand Team").await;

    write(&sub.domain_root.join("notes/edit.md"), b"after\n");
    write(&sub.domain_root.join("notes/added.md"), b"brand new\n");
    std::fs::remove_file(sub.domain_root.join("notes/gone.md")).unwrap();

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };

    // Branch slug: "Brand Team" lowercased, the space replaced with '-'.
    assert!(
        report.branch.starts_with("crystalline/share-brand-team-"),
        "{}",
        report.branch
    );
    assert_eq!(report.number, 1);
    assert_eq!(report.url, "https://github.test/pulls/1");
    assert_eq!(report.added, vec!["notes/added.md".to_string()]);
    assert_eq!(report.updated, vec!["notes/edit.md".to_string()]);
    assert_eq!(report.deleted, vec!["notes/gone.md".to_string()]);
    assert!(report.skipped_large.is_empty());

    // No blob uploaded: the edited and the added file's text went inline
    // in the one tree write, under the blob sha git gives that text.
    assert_text_went_inline(&mock, &[b"after\n", b"brand new\n"]);

    // The PR request targets the tracked branch and carries the created
    // branch name.
    let req = mock.proposal_request(1).unwrap();
    assert_eq!(req.branch, report.branch);
    assert_eq!(req.base_branch, "main");

    // The tree carries repo-relative paths: the "knowledge/" subpath is
    // prefixed back onto every write, the deletion is gone and an untouched
    // file carried over unchanged from the parent tree (proving the tree was
    // built on top of the base commit, not from scratch).
    let branch_commit = mock.branch_commit(&report.branch).unwrap();
    let tree = mock.commit_tree(&branch_commit).unwrap();
    assert_eq!(
        tree.get("knowledge/notes/edit.md"),
        Some(&b"after\n".to_vec())
    );
    assert_eq!(
        tree.get("knowledge/notes/added.md"),
        Some(&b"brand new\n".to_vec())
    );
    assert!(!tree.contains_key("knowledge/notes/gone.md"));
    assert_eq!(
        tree.get("knowledge/notes/keep.md"),
        Some(&b"keep\n".to_vec()),
        "an untouched file must carry over from the base commit's tree"
    );

    // State records the Proposal with domain-relative paths and hashes.
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1);
    let recorded = &st.proposals[0];
    assert_eq!(recorded.number, 1);
    assert_eq!(recorded.status, ProposalStatus::Open);
    let mut files = recorded.files.clone();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(
        files,
        vec![
            ProposedFile {
                path: "notes/added.md".to_string(),
                change: ProposedChange::Added,
                sha256: Some(sha256_hex(b"brand new\n")),
                // The mock provider hands back the content's own sha256 as
                // its blob sha, so the two match here by construction.
                blob_sha: Some(git_blob_sha(b"brand new\n")),
                size: Some(b"brand new\n".len() as u64),
            },
            ProposedFile {
                path: "notes/edit.md".to_string(),
                change: ProposedChange::Modified,
                sha256: Some(sha256_hex(b"after\n")),
                blob_sha: Some(git_blob_sha(b"after\n")),
                size: Some(b"after\n".len() as u64),
            },
            ProposedFile {
                path: "notes/gone.md".to_string(),
                change: ProposedChange::Deleted,
                sha256: None,
                blob_sha: None,
                size: None,
            },
        ]
    );

    // Local files are left exactly as they are.
    assert_eq!(read(&sub.domain_root.join("notes/edit.md")), b"after\n");
    assert_eq!(
        read(&sub.domain_root.join("notes/added.md")),
        b"brand new\n"
    );
    assert!(!sub.domain_root.join("notes/gone.md").exists());
}

// Scenario 16 (b): conflicts pending refuses the share outright, before any
// provider write call.

#[tokio::test]
async fn scenario_16_propose_with_conflicts_pending_refuses_without_provider_writes() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one\n"),
        ]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    // A same-line conflict from a previous pull.
    write(&sub.domain_root.join("notes/a.md"), b"line one LOCAL\n");
    let c2 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one UPSTREAM\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    pull(&mock, &spec, &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert_eq!(load_state(&sub.state_dir).conflicts.len(), 1);

    // Share another, unrelated local change; the outstanding conflict alone
    // must refuse the share.
    write(&sub.domain_root.join("notes/new.md"), b"brand new\n");

    let err = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap_err();
    match err {
        crystalline_remote::RemoteError::ConflictsPending { count } => assert_eq!(count, 1),
        other => panic!("expected ConflictsPending, got {other:?}"),
    }

    // No write call was ever logged: the refusal happens before any blob,
    // tree, commit, branch or proposal is created.
    let calls = mock.calls();
    assert!(!calls.iter().any(|c| c.starts_with("create_")), "{calls:?}");
}

// Scenario 18 (d): nothing to share when the working tree already matches
// the base exactly.

#[tokio::test]
async fn scenario_18_propose_with_no_local_changes_is_nothing_to_share() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    match outcome {
        ProposeOutcome::NothingToShare { skipped_large } => assert!(skipped_large.is_empty()),
        other => panic!("expected NothingToShare, got {other:?}"),
    }

    let calls = mock.calls();
    assert!(!calls.iter().any(|c| c.starts_with("create_")), "{calls:?}");
    assert!(load_state(&sub.state_dir).proposals.is_empty());
}

// Scenario 17 (c): freshness. Upstream moved with a mergeable edit; propose
// pulls it in first, then builds its commit on the new base.

#[tokio::test]
async fn scenario_17_propose_freshness_pulls_first_then_proposes_on_new_base() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"a v1\n")]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    // A local addition to share.
    write(&sub.domain_root.join("notes/local.md"), b"brand new\n");

    // Upstream moves with a plain, mergeable edit to a file the working tree
    // never touched.
    let c2 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"a v2 upstream\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };

    // The inline pull applied the upstream edit before proposing.
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"a v2 upstream\n"
    );
    assert_eq!(load_state(&sub.state_dir).base_commit, c2);

    // The commit is parented on the new base c2, not the stale c1: its tree
    // carries both the upstream edit to a.md and the newly proposed file.
    let branch_commit = mock.branch_commit(&report.branch).unwrap();
    let tree = mock.commit_tree(&branch_commit).unwrap();
    assert_eq!(
        tree.get("knowledge/notes/a.md"),
        Some(&b"a v2 upstream\n".to_vec())
    );
    assert_eq!(
        tree.get("knowledge/notes/local.md"),
        Some(&b"brand new\n".to_vec())
    );
}

// --- Direct sharing: `sharing: direct` commits straight onto the branch ------
//
// The policy is the engine's to read (`crystalline_core::sharing_at`, off the
// real folder) and this crate's to obey: every scenario hands it down in
// `ShareOptions.sharing`. The fixture MANIFEST declares it too, so the tree a
// direct commit carries is the tree such a domain really has.

const DIRECT_MANIFEST: &[u8] = b"---\ntype: manifest\ntitle: Brand\npermalink: manifest\nsharing: direct\n---\n\n## Scope\n\n- brand\n\n## When to Use\n\n- brand\n";

fn direct() -> ShareOptions<'static> {
    ShareOptions {
        sharing: Sharing::Direct,
        ..ShareOptions::default()
    }
}

/// A direct domain with an edit, an addition and a deletion waiting.
async fn direct_domain(mock: &MockProvider) -> (Subscribed, String) {
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", DIRECT_MANIFEST),
            ("notes/keep.md", b"keep\n"),
            ("notes/edit.md", b"before\n"),
            ("notes/gone.md", b"bye\n"),
        ]),
        None,
    );
    let sub = subscribe_named(mock, &spec, &c1, "Brand Team").await;
    write(&sub.domain_root.join("notes/edit.md"), b"after\n");
    write(&sub.domain_root.join("notes/added.md"), b"brand new\n");
    std::fs::remove_file(sub.domain_root.join("notes/gone.md")).unwrap();
    (sub, c1)
}

async fn share_direct(
    mock: &MockProvider,
    sub: &Subscribed,
    options: ShareOptions<'_>,
) -> ProposeOutcome {
    propose(
        mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        options,
    )
    .await
    .unwrap()
}

fn committed(outcome: ProposeOutcome) -> CommitReport {
    match outcome {
        ProposeOutcome::Committed(report) => report,
        other => panic!("expected Committed, got {other:?}"),
    }
}

/// No blob was uploaded, and each of `texts` went inline in a tree write
/// under the blob sha git gives it.
fn assert_text_went_inline(mock: &MockProvider, texts: &[&[u8]]) {
    let calls = mock.calls();
    assert!(
        !calls.iter().any(|c| c.starts_with("create_blob:")),
        "{calls:?}"
    );
    let sent: Vec<(String, Option<String>)> = calls
        .iter()
        .filter_map(|c| c.strip_prefix("create_tree:"))
        .flat_map(|tree| mock.tree_writes(tree).unwrap())
        .collect();
    for text in texts {
        let sha = git_blob_sha(text);
        assert!(
            sent.iter().any(|(_, s)| s.as_deref() == Some(sha.as_str())),
            "{} not in {sent:?}",
            String::from_utf8_lossy(text)
        );
    }
}

#[tokio::test]
async fn a_binary_or_non_utf8_file_still_goes_as_a_blob() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    let latin1: &[u8] = b"Gr\xfc\xdfe\n";
    write(&sub.domain_root.join("notes/picture.png"), png);
    write(&sub.domain_root.join("notes/latin1.md"), latin1);

    let report = committed(share_direct(&mock, &sub, direct()).await);

    let blobs: Vec<String> = mock
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("create_blob:"))
        .collect();
    assert_eq!(
        blobs,
        vec![
            format!("create_blob:{}", git_blob_sha(latin1)),
            format!("create_blob:{}", git_blob_sha(png)),
        ],
        "one blob call for each file that is not text, and none for the text"
    );
    let st = load_state(&sub.state_dir);
    let recorded = |path: &str| {
        st.direct_shares[0]
            .files
            .iter()
            .find(|f| f.path == path)
            .and_then(|f| f.blob_sha.clone())
    };
    assert_eq!(recorded("notes/picture.png"), Some(git_blob_sha(png)));
    assert_eq!(recorded("notes/latin1.md"), Some(git_blob_sha(latin1)));
    let tree = mock.commit_tree(&report.sha).unwrap();
    assert_eq!(tree.get("knowledge/notes/picture.png"), Some(&png.to_vec()));
    assert_eq!(
        tree.get("knowledge/notes/latin1.md"),
        Some(&latin1.to_vec())
    );
}

#[tokio::test]
async fn a_text_with_a_nul_goes_as_a_blob() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let nul: &[u8] = b"valid UTF-8\0with a NUL\n";
    assert!(std::str::from_utf8(nul).is_ok());
    write(&sub.domain_root.join("notes/nul.md"), nul);

    let report = committed(share_direct(&mock, &sub, direct()).await);

    let blobs: Vec<String> = mock
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("create_blob:"))
        .collect();
    assert_eq!(blobs, vec![format!("create_blob:{}", git_blob_sha(nul))]);
    let st = load_state(&sub.state_dir);
    let recorded = st.direct_shares[0]
        .files
        .iter()
        .find(|f| f.path == "notes/nul.md")
        .and_then(|f| f.blob_sha.clone());
    assert_eq!(
        recorded,
        Some(git_blob_sha(nul)),
        "the sha GitHub gave the blob"
    );
    let tree = mock.commit_tree(&report.sha).unwrap();
    assert_eq!(tree.get("knowledge/notes/nul.md"), Some(&nul.to_vec()));
}

#[tokio::test]
async fn the_recorded_blob_sha_of_an_inline_file_is_the_one_github_computes() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;

    committed(share_direct(&mock, &sub, direct()).await);

    // The forge works the sha of inline text out from the text it got; the
    // share recorded its own before the tree was written. They agree.
    let tree = mock
        .calls()
        .iter()
        .find_map(|c| c.strip_prefix("create_tree:").map(str::to_string))
        .expect("one tree write");
    let forge: BTreeMap<String, Option<String>> =
        mock.tree_writes(&tree).unwrap().into_iter().collect();
    let st = load_state(&sub.state_dir);
    let files = &st.direct_shares[0].files;
    assert_eq!(files.len(), 3);
    for file in files {
        let path = format!("knowledge/{}", file.path);
        assert_eq!(forge.get(&path), Some(&file.blob_sha), "{path}");
    }
    let added = files.iter().find(|f| f.path == "notes/added.md").unwrap();
    assert_eq!(added.blob_sha, Some(git_blob_sha(b"brand new\n")));
}

#[tokio::test]
async fn a_direct_share_commits_onto_the_branch_and_opens_no_proposal() {
    let mock = MockProvider::new();
    let (sub, c1) = direct_domain(&mock).await;

    let report = committed(share_direct(&mock, &sub, direct()).await);
    assert_eq!(report.branch, "main");
    assert_eq!(report.added, vec!["notes/added.md".to_string()]);
    assert_eq!(report.updated, vec!["notes/edit.md".to_string()]);
    assert_eq!(report.deleted, vec!["notes/gone.md".to_string()]);
    assert_eq!(
        report.url.as_deref(),
        Some(format!("https://forge.test/team/knowledge/commit/{}", report.sha).as_str())
    );
    assert!(
        report.summary.starts_with("Shares 1 new engram"),
        "{}",
        report.summary
    );

    // Text inline in one tree on the base, one commit with one parent, the
    // branch moved without force - and no branch of its own, no proposal.
    let calls = mock.calls();
    assert_text_went_inline(&mock, &[b"after\n", b"brand new\n"]);
    assert!(
        calls
            .iter()
            .any(|c| c == &format!("update_branch:main:{}:force=false", report.sha)),
        "{calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("create_branch:") || c.starts_with("create_proposal:")),
        "{calls:?}"
    );
    assert_eq!(mock.commit_parents(&report.sha).unwrap(), vec![c1.clone()]);
    assert_eq!(mock.branch_commit("main").unwrap(), report.sha);
    let tree = mock.commit_tree(&report.sha).unwrap();
    assert_eq!(
        tree.get("knowledge/notes/edit.md"),
        Some(&b"after\n".to_vec())
    );
    assert_eq!(
        tree.get("knowledge/notes/added.md"),
        Some(&b"brand new\n".to_vec())
    );
    assert!(!tree.contains_key("knowledge/notes/gone.md"));
    assert_eq!(
        tree.get("knowledge/notes/keep.md"),
        Some(&b"keep\n".to_vec())
    );

    // The base advanced to our commit: copies, stamps, no ETag, and the
    // record of what went straight to the branch. No proposal exists.
    let st = load_state(&sub.state_dir);
    assert_eq!(st.base_commit, report.sha);
    assert_eq!(
        read_base_file(&sub.state_dir, "notes/edit.md").unwrap(),
        Some(b"after\n".to_vec())
    );
    assert_eq!(
        read_base_file(&sub.state_dir, "notes/added.md").unwrap(),
        Some(b"brand new\n".to_vec())
    );
    assert_eq!(
        read_base_file(&sub.state_dir, "notes/gone.md").unwrap(),
        None
    );
    assert_eq!(
        st.files.get("notes/added.md").map(|s| s.sha256.clone()),
        Some(sha256_hex(b"brand new\n"))
    );
    assert!(!st.files.contains_key("notes/gone.md"));
    assert!(st.ref_etag.is_none());
    assert!(st.proposals.is_empty());
    assert_eq!(st.direct_shares.len(), 1);
    assert_eq!(st.direct_shares[0].sha, report.sha);
    assert_eq!(st.direct_shares[0].files.len(), 3);

    // Nothing is left to share and the next pull is up to date.
    assert!(matches!(
        share_direct(&mock, &sub, direct()).await,
        ProposeOutcome::NothingToShare { .. }
    ));
    let pulled = pull(&mock, &share_spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(pulled.up_to_date, "{pulled:?}");
}

#[tokio::test]
async fn a_scoped_direct_share_leaves_the_unselected_file_a_local_change() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let files = ["notes/edit.md".to_string()];
    let report = committed(
        share_direct(
            &mock,
            &sub,
            ShareOptions {
                files: Some(&files),
                ..direct()
            },
        )
        .await,
    );
    assert_eq!(report.updated, vec!["notes/edit.md".to_string()]);
    assert!(report.added.is_empty() && report.deleted.is_empty());
    let st = load_state(&sub.state_dir);
    assert!(!st.files.contains_key("notes/added.md"), "still unshared");
    assert!(
        st.files.contains_key("notes/gone.md"),
        "the deletion is still unshared"
    );
    let again = committed(share_direct(&mock, &sub, direct()).await);
    assert_eq!(again.added, vec!["notes/added.md".to_string()]);
    assert_eq!(again.deleted, vec!["notes/gone.md".to_string()]);
}

#[tokio::test]
async fn the_commit_message_is_the_title_alone_or_title_blank_line_description() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let first = committed(
        share_direct(
            &mock,
            &sub,
            ShareOptions {
                title: Some("Sharpen the brand rules"),
                ..direct()
            },
        )
        .await,
    );
    assert_eq!(
        mock.commit_message(&first.sha).as_deref(),
        Some("Sharpen the brand rules")
    );
    write(&sub.domain_root.join("notes/more.md"), b"more\n");
    let second = committed(
        share_direct(
            &mock,
            &sub,
            ShareOptions {
                title: Some("More"),
                description: Some("Why it matters."),
                ..direct()
            },
        )
        .await,
    );
    assert_eq!(
        mock.commit_message(&second.sha).as_deref(),
        Some("More\n\nWhy it matters.")
    );
    write(&sub.domain_root.join("notes/third.md"), b"third\n");
    let third = committed(share_direct(&mock, &sub, direct()).await);
    assert_eq!(
        mock.commit_message(&third.sha).as_deref(),
        Some("Share 1 new engram from Brand Team")
    );
}

/// A note the caller adds ends the commit message, after the description or
/// on its own after the title.
#[tokio::test]
async fn a_note_ends_the_commit_message() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let first = committed(
        share_direct(
            &mock,
            &sub,
            ShareOptions {
                title: Some("More"),
                description: Some("Why it matters."),
                note: Some("A note."),
                ..direct()
            },
        )
        .await,
    );
    assert_eq!(
        mock.commit_message(&first.sha).as_deref(),
        Some("More\n\nWhy it matters.\n\nA note.")
    );
    write(&sub.domain_root.join("notes/more.md"), b"more\n");
    let second = committed(
        share_direct(
            &mock,
            &sub,
            ShareOptions {
                title: Some("Again"),
                note: Some("A note."),
                ..direct()
            },
        )
        .await,
    );
    assert_eq!(
        mock.commit_message(&second.sha).as_deref(),
        Some("Again\n\nA note.")
    );
}

#[tokio::test]
async fn an_open_proposal_refuses_a_direct_share_and_writes_nothing() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    seed_proposal(&sub.state_dir, 7, "notes/other.md", None);
    mock.set_proposal_state(7, ProposalState::Open);
    let before = mock.calls().len();
    match share_direct(&mock, &sub, direct()).await {
        ProposeOutcome::ProposalOpen {
            number,
            url,
            title,
            own,
        } => {
            assert!(own, "an unattributed proposal counts as every login's own");
            assert_eq!(number, 7);
            assert_eq!(url, "https://example.test/pull/7");
            assert_eq!(title, "Share proposal 7");
        }
        other => panic!("expected ProposalOpen, got {other:?}"),
    }
    assert!(
        !mock.calls()[before..].iter().any(|c| is_write_call(c)),
        "{:?}",
        mock.calls()
    );
    assert_eq!(
        load_state(&sub.state_dir).proposals.len(),
        1,
        "the record stands"
    );
}

#[tokio::test]
async fn a_declined_proposal_is_settled_and_the_direct_share_goes_through() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    seed_proposal(&sub.state_dir, 3, "notes/other.md", None);
    let mut st = load_state(&sub.state_dir);
    st.proposals[0].status = ProposalStatus::Declined;
    st.save(&sub.state_dir).unwrap();
    let report = committed(share_direct(&mock, &sub, direct()).await);
    let st = load_state(&sub.state_dir);
    assert!(st.proposals.is_empty());
    assert_eq!(st.history[0].number, 3);
    assert_eq!(st.history[0].status, ProposalStatus::Declined);
    assert!(
        mock.calls()
            .contains(&"delete_branch:crystalline/share-3".to_string())
    );
    assert_eq!(st.base_commit, report.sha);
}

#[tokio::test]
async fn naming_a_proposal_on_a_direct_domain_is_refused_before_any_write() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let before = mock.calls().len();
    let err = propose(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        ShareOptions {
            proposal: Some(4),
            ..direct()
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&err, RemoteError::Refused(text) if text == DIRECT_NO_AMEND),
        "{err}"
    );
    assert!(!mock.calls()[before..].iter().any(|c| is_write_call(c)));
    let err = propose_preview(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        ShareOptions {
            proposal: Some(4),
            ..direct()
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&err, RemoteError::Refused(text) if text == DIRECT_NO_AMEND),
        "{err}"
    );
}

#[tokio::test]
async fn a_direct_share_with_conflicts_pending_refuses_as_today() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", DIRECT_MANIFEST), ("notes/a.md", b"a v1\n")]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;
    write(&sub.domain_root.join("notes/a.md"), b"a mine\n");
    let c2 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", DIRECT_MANIFEST),
            ("notes/a.md", b"a theirs\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    let err = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        direct(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, RemoteError::ConflictsPending { count: 1 }),
        "{err}"
    );
    let plan = propose_preview(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        direct(),
    )
    .await
    .unwrap();
    assert_eq!(plan.action, PlannedAction::ConflictsPending { count: 1 });
    assert_eq!(plan.sharing, Sharing::Direct);
}

/// The preview answers the conflicts before the amend refusal, as the share
/// does: a named proposal on a direct domain with a conflict recorded.
#[tokio::test]
async fn a_direct_preview_with_a_proposal_reports_conflicts_before_the_amend_refusal() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", DIRECT_MANIFEST), ("notes/a.md", b"a v1\n")]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;
    write(&sub.domain_root.join("notes/a.md"), b"a mine\n");
    let c2 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", DIRECT_MANIFEST),
            ("notes/a.md", b"a theirs\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    let options = ShareOptions {
        proposal: Some(4),
        ..direct()
    };
    let err = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        options,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, RemoteError::ConflictsPending { count: 1 }),
        "{err}"
    );
    let plan = propose_preview(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        options,
    )
    .await
    .unwrap();
    assert_eq!(plan.action, PlannedAction::ConflictsPending { count: 1 });
}

#[tokio::test]
async fn a_branch_that_moved_once_is_pulled_and_the_share_lands_on_the_new_head() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", DIRECT_MANIFEST), ("notes/a.md", b"a v1\n")]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;
    write(&sub.domain_root.join("notes/local.md"), b"brand new\n");
    // Upstream moves AFTER the share's own pull: armed on the mock to happen
    // right after the first `branch_head` probe that follows, so the pull
    // sees c1 and the update finds c2.
    let c2 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", DIRECT_MANIFEST),
            ("notes/a.md", b"a v2 upstream\n"),
        ]),
        Some(&c1),
    );
    mock.move_branch_after_probe("main", &c2, 1);

    let report = committed(
        propose(
            &mock,
            &spec,
            &sub.domain_root,
            "brand",
            &sub.state_dir,
            direct(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(mock.commit_parents(&report.sha).unwrap(), vec![c2.clone()]);
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"a v2 upstream\n"
    );
    let tree = mock.commit_tree(&report.sha).unwrap();
    assert_eq!(
        tree.get("knowledge/notes/a.md"),
        Some(&b"a v2 upstream\n".to_vec())
    );
    assert_eq!(
        tree.get("knowledge/notes/local.md"),
        Some(&b"brand new\n".to_vec())
    );
    let calls = mock.calls();
    let updates: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("update_branch:main:"))
        .collect();
    assert_eq!(updates.len(), 2, "one refused, one landed: {updates:?}");
    assert_eq!(load_state(&sub.state_dir).base_commit, report.sha);
}

#[tokio::test]
async fn a_branch_that_moved_twice_answers_branch_moved_and_nothing_more_is_tried() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", DIRECT_MANIFEST), ("notes/a.md", b"a v1\n")]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;
    write(&sub.domain_root.join("notes/local.md"), b"brand new\n");
    let c2 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", DIRECT_MANIFEST), ("notes/a.md", b"a v2\n")]),
        Some(&c1),
    );
    let c3 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", DIRECT_MANIFEST), ("notes/a.md", b"a v3\n")]),
        Some(&c2),
    );
    mock.move_branch_after_probe("main", &c2, 1);
    mock.move_branch_after_probe("main", &c3, 2);

    match propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        direct(),
    )
    .await
    .unwrap()
    {
        ProposeOutcome::BranchMoved { branch } => assert_eq!(branch, "main"),
        other => panic!("expected BranchMoved, got {other:?}"),
    }
    let updates = mock
        .calls()
        .iter()
        .filter(|c| c.starts_with("update_branch:main:"))
        .count();
    assert_eq!(updates, 2, "exactly one retry");
    let st = load_state(&sub.state_dir);
    // The retry's pull applied c2 and the second refusal returned at once: the
    // move to c3 lands after that pull's probe, so nothing here ever saw it.
    assert_eq!(st.base_commit, c2, "the retry's pull applied, and no more");
    assert_ne!(st.base_commit, c3);
    assert!(st.direct_shares.is_empty());
    assert_eq!(
        read(&sub.domain_root.join("notes/local.md")),
        b"brand new\n"
    );
}

#[tokio::test]
async fn a_protected_branch_answers_branch_protected_with_the_forges_sentence() {
    let mock = MockProvider::new();
    let (sub, c1) = direct_domain(&mock).await;
    mock.protect_branch("main", "Required status check \"ci\" is expected.");
    match share_direct(&mock, &sub, direct()).await {
        ProposeOutcome::BranchProtected {
            branch, message, ..
        } => {
            assert_eq!(branch, "main");
            assert_eq!(message, "Required status check \"ci\" is expected.");
        }
        other => panic!("expected BranchProtected, got {other:?}"),
    }
    assert_eq!(
        mock.calls()
            .iter()
            .filter(|c| c.starts_with("update_branch:main:"))
            .count(),
        1,
        "nothing is retried"
    );
    let st = load_state(&sub.state_dir);
    assert_eq!(st.base_commit, c1);
    assert!(st.direct_shares.is_empty());
}

#[tokio::test]
async fn a_refused_direct_share_records_the_refusal_and_opens_nothing() {
    let mock = MockProvider::new();
    let (sub, c1) = direct_domain(&mock).await;
    mock.protect_branch("main", "Changes must be made through a pull request.");
    match share_direct(&mock, &sub, direct()).await {
        ProposeOutcome::BranchProtected {
            branch,
            offers_proposal,
            ..
        } => {
            assert_eq!(branch, "main");
            assert!(offers_proposal, "nothing is open, so a proposal is offered");
        }
        other => panic!("expected BranchProtected, got {other:?}"),
    }
    let st = load_state(&sub.state_dir);
    let refusal = st
        .direct_refusal_for(None)
        .expect("the refusal is recorded");
    assert_eq!(st.direct_refused.len(), 1);
    assert_eq!(refusal.branch, "main");
    assert_eq!(
        refusal.message,
        "Changes must be made through a pull request."
    );
    assert_eq!(st.base_commit, c1);
    assert!(st.proposals.is_empty(), "nothing is opened on its own");
    assert!(
        !mock
            .calls()
            .iter()
            .any(|c| c.starts_with("create_proposal"))
    );
}

/// T9-b: a refusal that cannot be remembered is still answered. The state
/// save fails after the branch refused the commit, and the share answers
/// BranchProtected instead of an error. Nothing is recorded, so the next
/// share tries the direct commit again.
#[tokio::test]
async fn a_refusal_that_cannot_be_saved_still_answers_branch_protected() {
    let mock = MockProvider::new();
    let (sub, c1) = direct_domain(&mock).await;
    mock.protect_branch("main", "Changes must be made through a pull request.");
    let blocker = sub
        .state_dir
        .join(format!("state.json.tmp.{}", std::process::id()));
    mock.make_dir_when_refused(&blocker);
    let outcome = propose(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        direct(),
    )
    .await;
    match outcome {
        Ok(ProposeOutcome::BranchProtected {
            branch,
            message,
            offers_proposal,
        }) => {
            assert_eq!(branch, "main");
            assert_eq!(message, "Changes must be made through a pull request.");
            assert!(offers_proposal);
        }
        other => panic!("expected BranchProtected, got {other:?}"),
    }
    assert!(blocker.is_dir(), "the save really was blocked");
    std::fs::remove_dir(&blocker).unwrap();
    let st = load_state(&sub.state_dir);
    assert!(st.direct_refused.is_empty(), "the refusal was not saved");
    assert_eq!(st.base_commit, c1);
}

fn choosing(as_proposal: Option<bool>) -> ShareOptions<'static> {
    ShareOptions {
        as_proposal,
        ..direct()
    }
}

fn count(mock: &MockProvider, prefix: &str) -> usize {
    mock.calls()
        .iter()
        .filter(|c| c.starts_with(prefix))
        .count()
}

async fn preview_direct_share(
    mock: &MockProvider,
    sub: &Subscribed,
    options: ShareOptions<'_>,
) -> crystalline_remote::ops::SharePlan {
    propose_preview(
        mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        options,
    )
    .await
    .unwrap()
}

/// With a refusal recorded, a refused share opens a proposal from the very
/// commit it built, and the share after it goes into that proposal without
/// trying the branch again.
#[tokio::test]
async fn with_a_refusal_recorded_a_refused_share_falls_back_to_a_proposal_on_the_same_commit() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    mock.protect_branch("main", "Changes must be made through a pull request.");
    share_direct(&mock, &sub, direct()).await;
    let commits_before = count(&mock, "create_commit:");
    let before = load_state(&sub.state_dir);
    let report = match share_direct(&mock, &sub, direct()).await {
        ProposeOutcome::FellBack {
            report,
            refused_branch,
        } => {
            assert_eq!(refused_branch, "main");
            report
        }
        other => panic!("expected FellBack, got {other:?}"),
    };
    let calls = mock.calls();
    let commits: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("create_commit:"))
        .collect();
    assert_eq!(
        commits.len(),
        commits_before + 1,
        "one commit, reused: {calls:?}"
    );
    let commit = commits
        .last()
        .unwrap()
        .trim_start_matches("create_commit:")
        .to_string();
    assert!(
        calls.contains(&format!("create_branch:{}:{commit}", report.branch)),
        "{calls:?}"
    );
    assert!(calls.contains(&format!("create_proposal:{}", report.branch)));
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1);
    assert_eq!(st.proposals[0].number, report.number);
    assert_eq!(
        st.proposals[0].head_commit.as_deref(),
        Some(commit.as_str())
    );
    assert!(
        st.direct_refusal_for(None).is_some(),
        "the refusal stands until a commit lands"
    );
    assert_eq!(
        st.base_commit, before.base_commit,
        "a fallback moves no base"
    );
    assert_eq!(st.files, before.files, "a fallback moves no base copy");

    let main_updates = count(&mock, "update_branch:main:");
    write(&sub.domain_root.join("notes/third.md"), b"third\n");
    match share_direct(&mock, &sub, direct()).await {
        ProposeOutcome::Updated(updated) => assert_eq!(updated.number, report.number),
        other => panic!("expected the open proposal to be updated, got {other:?}"),
    }
    assert_eq!(
        count(&mock, "update_branch:main:"),
        main_updates,
        "no direct attempt while the own proposal is open"
    );
}

#[tokio::test]
async fn a_direct_commit_that_lands_clears_the_refusal() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    mock.protect_branch("main", "Changes must be made through a pull request.");
    share_direct(&mock, &sub, direct()).await;
    mock.unprotect_branch("main");
    let report = committed(share_direct(&mock, &sub, direct()).await);
    assert!(report.refusal_cleared);
    assert!(load_state(&sub.state_dir).direct_refused.is_empty());
    write(&sub.domain_root.join("notes/again.md"), b"again\n");
    assert!(!committed(share_direct(&mock, &sub, direct()).await).refusal_cleared);
}

#[tokio::test]
async fn as_proposal_true_opens_a_proposal_on_a_direct_domain() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    match share_direct(&mock, &sub, choosing(Some(true))).await {
        ProposeOutcome::Proposed(report) => {
            assert!(report.branch.starts_with("crystalline/share-"))
        }
        other => panic!("expected Proposed, got {other:?}"),
    }
    assert_eq!(count(&mock, "update_branch:main:"), 0, "no direct attempt");
    assert!(load_state(&sub.state_dir).direct_refused.is_empty());
}

#[tokio::test]
async fn as_proposal_false_never_falls_back() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    mock.protect_branch("main", "Changes must be made through a pull request.");
    share_direct(&mock, &sub, direct()).await;
    match share_direct(&mock, &sub, choosing(Some(false))).await {
        ProposeOutcome::BranchProtected { .. } => {}
        other => panic!("expected BranchProtected, got {other:?}"),
    }
    assert_eq!(count(&mock, "create_proposal"), 0);
    assert!(load_state(&sub.state_dir).proposals.is_empty());
}

#[tokio::test]
async fn as_proposal_true_with_a_proposal_that_is_not_open_is_refused_before_any_write() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let before = mock.calls().len();
    let err = propose(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        ShareOptions {
            proposal: Some(99),
            ..choosing(Some(true))
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&err, RemoteError::Refused(text) if text.contains("proposal #99 is not an open layer")),
        "{err}"
    );
    assert!(!mock.calls()[before..].iter().any(|c| is_write_call(c)));

    // With an own open proposal, the refusal names it as the layer to use.
    let number = match share_direct(&mock, &sub, choosing(Some(true))).await {
        ProposeOutcome::Proposed(report) => report.number,
        other => panic!("expected Proposed, got {other:?}"),
    };
    write(&sub.domain_root.join("notes/third.md"), b"third\n");
    let before = mock.calls().len();
    let err = propose(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        ShareOptions {
            proposal: Some(99),
            ..choosing(Some(true))
        },
    )
    .await
    .unwrap_err();
    let layers = format!("open layers: #{number} (layer 1)");
    assert!(
        matches!(&err, RemoteError::Refused(text) if text.contains("proposal #99 is not an open layer") && text.contains(&layers)),
        "{err}"
    );
    assert!(!mock.calls()[before..].iter().any(|c| is_write_call(c)));
}

/// Direct only stays direct only: a named own proposal is not amended.
#[tokio::test]
async fn as_proposal_false_answers_a_named_own_proposal_with_direct_no_amend() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let number = match share_direct(&mock, &sub, choosing(Some(true))).await {
        ProposeOutcome::Proposed(report) => report.number,
        other => panic!("expected Proposed, got {other:?}"),
    };
    write(&sub.domain_root.join("notes/third.md"), b"third\n");
    let before = mock.calls().len();
    let err = propose(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        ShareOptions {
            proposal: Some(number),
            ..choosing(Some(false))
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&err, RemoteError::Refused(text) if text == DIRECT_NO_AMEND),
        "{err}"
    );
    assert!(!mock.calls()[before..].iter().any(|c| is_write_call(c)));
}

#[tokio::test]
async fn as_proposal_false_clears_the_refusal_when_the_commit_lands() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    mock.protect_branch("main", "Changes must be made through a pull request.");
    share_direct(&mock, &sub, direct()).await;
    assert!(
        load_state(&sub.state_dir)
            .direct_refusal_for(None)
            .is_some()
    );
    mock.unprotect_branch("main");
    let report = committed(share_direct(&mock, &sub, choosing(Some(false))).await);
    assert!(report.refusal_cleared);
    assert!(load_state(&sub.state_dir).direct_refused.is_empty());
}

/// A fallback opens a fresh bottom layer, so the number of a stack whose
/// layers were all declined goes with it: the next share stacks onto the
/// fallback in a new stack instead of extending the dead one.
#[tokio::test]
async fn a_fallback_after_a_declined_stack_starts_a_new_stack() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _) = direct_domain(&mock).await;
    let stacked = || ShareOptions {
        stacks_allowed: true,
        ..direct()
    };
    mock.protect_branch("main", "Changes must be made through a pull request.");
    share_direct(&mock, &sub, stacked()).await;
    let first = match share_direct(&mock, &sub, stacked()).await {
        ProposeOutcome::FellBack { report, .. } => report.number,
        other => panic!("expected FellBack, got {other:?}"),
    };
    write(&sub.domain_root.join("notes/second.md"), b"second\n");
    let second = match share_direct(&mock, &sub, stacked()).await {
        ProposeOutcome::Proposed(report) => report.number,
        other => panic!("expected a stacked layer, got {other:?}"),
    };
    let dead = load_state(&sub.state_dir)
        .stack_number
        .expect("the two layers form a stack");
    mock.set_proposal_state(first, ProposalState::Declined);
    mock.set_proposal_state(second, ProposalState::Declined);

    write(&sub.domain_root.join("notes/third.md"), b"third\n");
    let fallback = match share_direct(&mock, &sub, stacked()).await {
        ProposeOutcome::FellBack { report, .. } => report.number,
        other => panic!("expected FellBack, got {other:?}"),
    };
    let st = load_state(&sub.state_dir);
    assert_eq!(st.stack_number, None, "the dead stack's number is gone");
    assert!(!st.stack_link_pending);

    let calls_before = mock.calls().len();
    write(&sub.domain_root.join("notes/fourth.md"), b"fourth\n");
    let top = match share_direct(&mock, &sub, stacked()).await {
        ProposeOutcome::Proposed(report) => {
            assert_eq!(report.stack_position, Some((2, 2)), "{report:?}");
            report.number
        }
        other => panic!("expected a layer stacked onto the fallback, got {other:?}"),
    };
    let calls = mock.calls()[calls_before..].to_vec();
    assert!(
        calls.contains(&format!("create_stack:[{fallback},{top}]")),
        "{calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with(&format!("extend_stack:{dead}:"))),
        "{calls:?}"
    );
}

fn by(login: &'static str, options: ShareOptions<'static>) -> ShareOptions<'static> {
    ShareOptions {
        author_login: Some(login),
        ..options
    }
}

/// Two people share from one origin state. Alice is refused and Bob is not
/// (the mock's branch rule is switched between their shares to stand for the
/// forge's per-person rule): Bob's share lands and leaves Alice's refusal in
/// place, and Alice's next share still falls back.
#[tokio::test]
async fn a_refusal_steers_only_the_login_it_was_recorded_for() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    mock.protect_branch("main", "Changes must be made through a pull request.");
    match share_direct(&mock, &sub, by("alice", direct())).await {
        ProposeOutcome::BranchProtected { .. } => {}
        other => panic!("expected BranchProtected, got {other:?}"),
    }
    let st = load_state(&sub.state_dir);
    assert!(st.direct_refusal_for(Some("alice")).is_some());
    assert!(st.direct_refusal_for(Some("bob")).is_none());

    mock.unprotect_branch("main");
    let report = committed(share_direct(&mock, &sub, by("bob", direct())).await);
    assert!(!report.refusal_cleared, "Bob had nothing to clear");
    assert!(
        load_state(&sub.state_dir)
            .direct_refusal_for(Some("alice"))
            .is_some(),
        "Bob's landed commit proves nothing for Alice"
    );

    mock.protect_branch("main", "Changes must be made through a pull request.");
    write(&sub.domain_root.join("notes/alice.md"), b"alice\n");
    match share_direct(&mock, &sub, by("alice", direct())).await {
        ProposeOutcome::FellBack { report, .. } => {
            assert_eq!(report.added, vec!["notes/alice.md".to_string()]);
        }
        other => panic!("expected FellBack, got {other:?}"),
    }
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1);
    assert_eq!(st.proposals[0].author_login.as_deref(), Some("alice"));
}

/// Alice's open proposal is not Bob's: his share neither goes into it nor
/// answers "proposal open", his commit leaves her proposed file out, and the
/// number he names is not his to amend.
#[tokio::test]
async fn another_logins_open_proposal_neither_routes_nor_is_amended() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    mock.protect_branch("main", "Changes must be made through a pull request.");
    share_direct(&mock, &sub, by("alice", direct())).await;
    let alice = match share_direct(&mock, &sub, by("alice", direct())).await {
        ProposeOutcome::FellBack { report, .. } => report.number,
        other => panic!("expected FellBack, got {other:?}"),
    };
    mock.unprotect_branch("main");

    let before = count(&mock, "update_branch:main:");
    write(&sub.domain_root.join("notes/bob.md"), b"bob\n");
    let plan = preview_direct_share(&mock, &sub, by("bob", direct())).await;
    assert!(
        matches!(plan.action, PlannedAction::Commit { .. }),
        "{:?}",
        plan.action
    );
    assert_eq!(plan.note, None);
    let err = propose(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        ShareOptions {
            proposal: Some(alice),
            ..by("bob", direct())
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&err, RemoteError::Refused(text) if text == DIRECT_NO_AMEND),
        "{err}"
    );
    let report = committed(share_direct(&mock, &sub, by("bob", direct())).await);
    assert_eq!(count(&mock, "update_branch:main:"), before + 1);
    // The three changes Alice's proposal carries stay out of Bob's commit.
    assert_eq!(report.added, vec!["notes/bob.md".to_string()]);
    assert!(report.updated.is_empty(), "{report:?}");
    assert!(report.deleted.is_empty(), "{report:?}");
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1, "Alice's proposal stays as it was");
    assert_eq!(st.proposals[0].number, alice);
    assert!(st.direct_refusal_for(Some("alice")).is_some());

    // Alice's own share still goes into her proposal.
    write(&sub.domain_root.join("notes/alice2.md"), b"alice again\n");
    match share_direct(&mock, &sub, by("alice", direct())).await {
        ProposeOutcome::Updated(updated) => assert_eq!(updated.number, alice),
        other => panic!("expected Alice's proposal to be updated, got {other:?}"),
    }
}

/// Alice has a proposal open and Bob's direct commit is refused. Bob's
/// refusal offers no proposal, and `as_proposal: true` answers ProposalOpen
/// instead of going into Alice's proposal, in the preview and the share.
#[tokio::test]
async fn as_proposal_does_not_reach_another_logins_open_proposal() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let alice = match share_direct(&mock, &sub, by("alice", choosing(Some(true)))).await {
        ProposeOutcome::Proposed(report) => report.number,
        other => panic!("expected Proposed, got {other:?}"),
    };
    mock.protect_branch("main", "Changes must be made through a pull request.");
    write(&sub.domain_root.join("notes/bob.md"), b"bob\n");
    match share_direct(&mock, &sub, by("bob", direct())).await {
        ProposeOutcome::BranchProtected {
            branch,
            message,
            offers_proposal,
        } => {
            assert!(!offers_proposal, "no proposal can be offered to Bob");
            assert_eq!(
                crystalline_remote::error::branch_protected_blocked_guidance(&branch, &message),
                "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Another person's proposal is open on this domain, so share again once it is merged or closed."
            );
        }
        other => panic!("expected BranchProtected, got {other:?}"),
    }
    let plan = preview_direct_share(&mock, &sub, by("bob", choosing(Some(true)))).await;
    assert!(
        matches!(plan.action, PlannedAction::ProposalOpen { number, own: false, .. } if number == alice),
        "{:?}",
        plan.action
    );
    let before = mock.calls().len();
    match share_direct(&mock, &sub, by("bob", choosing(Some(true)))).await {
        ProposeOutcome::ProposalOpen { number, own, .. } => {
            assert_eq!(number, alice);
            assert!(!own, "Alice's proposal is not Bob's own");
        }
        other => panic!("expected ProposalOpen, got {other:?}"),
    }
    assert!(!mock.calls()[before..].iter().any(|c| is_write_call(c)));
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1);
    assert_eq!(st.proposals[0].author_login.as_deref(), Some("alice"));
}

/// N1: with conflicts pending and only another person's proposal open, the
/// preview answers the conflicts, the way the share does.
#[tokio::test]
async fn the_preview_reports_conflicts_before_another_logins_open_proposal() {
    let mock = MockProvider::new();
    let (sub, c1) = direct_domain(&mock).await;
    let alice = match share_direct(&mock, &sub, by("alice", choosing(Some(true)))).await {
        ProposeOutcome::Proposed(report) => report.number,
        other => panic!("expected Proposed, got {other:?}"),
    };
    // A same-line conflict, recorded by the pull the preview runs.
    write(&sub.domain_root.join("notes/keep.md"), b"keep LOCAL\n");
    let c2 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", DIRECT_MANIFEST),
            ("notes/keep.md", b"keep UPSTREAM\n"),
            ("notes/edit.md", b"before\n"),
            ("notes/gone.md", b"bye\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let plan = preview_direct_share(&mock, &sub, by("bob", choosing(Some(true)))).await;
    assert!(
        matches!(plan.action, PlannedAction::ConflictsPending { count: 1 }),
        "the conflicts come first, not proposal #{alice}: {:?}",
        plan.action
    );
    let err = propose(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        by("bob", choosing(Some(true))),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, RemoteError::ConflictsPending { count: 1 }),
        "{err}"
    );
}

/// A named proposal of another login is not amended on a direct domain,
/// with `as_proposal: true` as without it, on a forge with stacks too.
#[tokio::test]
async fn a_named_proposal_of_another_login_is_not_amended() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _) = direct_domain(&mock).await;
    let stacked = |login: &'static str, as_proposal: Option<bool>| ShareOptions {
        stacks_allowed: true,
        ..by(login, choosing(as_proposal))
    };
    let alice = match share_direct(&mock, &sub, stacked("alice", Some(true))).await {
        ProposeOutcome::Proposed(report) => report.number,
        other => panic!("expected Proposed, got {other:?}"),
    };
    write(&sub.domain_root.join("notes/bob.md"), b"bob\n");
    for as_proposal in [Some(true), None] {
        let options = ShareOptions {
            proposal: Some(alice),
            ..stacked("bob", as_proposal)
        };
        let before = mock.calls().len();
        let err = propose(
            &mock,
            &share_spec(),
            &sub.domain_root,
            "Brand Team",
            &sub.state_dir,
            options,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, RemoteError::Refused(text) if text == DIRECT_NO_AMEND),
            "{as_proposal:?}: {err}"
        );
        assert!(!mock.calls()[before..].iter().any(|c| is_write_call(c)));
        let err = propose_preview(
            &mock,
            &share_spec(),
            &sub.domain_root,
            "Brand Team",
            &sub.state_dir,
            options,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, RemoteError::Refused(text) if text == DIRECT_NO_AMEND),
            "{as_proposal:?}: {err}"
        );
    }
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals[0].author_login.as_deref(), Some("alice"));
}

/// On a proposal domain a refusal means nothing, so the next share there
/// clears every login's.
#[tokio::test]
async fn a_share_on_a_proposal_domain_clears_the_recorded_refusals() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    mock.protect_branch("main", "Changes must be made through a pull request.");
    share_direct(&mock, &sub, by("alice", direct())).await;
    share_direct(&mock, &sub, by("bob", direct())).await;
    assert_eq!(load_state(&sub.state_dir).direct_refused.len(), 2);
    let proposal_domain = ShareOptions {
        sharing: Sharing::Proposal,
        ..by("alice", direct())
    };
    match share_direct(&mock, &sub, proposal_domain).await {
        ProposeOutcome::Proposed(_) => {}
        other => panic!("expected Proposed, got {other:?}"),
    }
    assert!(load_state(&sub.state_dir).direct_refused.is_empty());
}

#[tokio::test]
async fn the_preview_says_how_a_share_will_go_after_a_refusal() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    assert_eq!(preview_direct_share(&mock, &sub, direct()).await.note, None);
    mock.protect_branch("main", "Changes must be made through a pull request.");
    share_direct(&mock, &sub, direct()).await;
    let plan = preview_direct_share(&mock, &sub, direct()).await;
    assert_eq!(plan.note.as_deref(), Some(PREVIEW_FALLS_BACK));
    let fell_back = match share_direct(&mock, &sub, direct()).await {
        ProposeOutcome::FellBack { report, .. } => report,
        other => panic!("expected FellBack, got {other:?}"),
    };
    let (number, branch) = (fell_back.number, fell_back.branch);
    // A reviewer pushed onto the proposal: the plan opens nothing, so it says
    // nothing about opening a proposal.
    let ours = mock.branch_commit(&branch).unwrap();
    let reviewer = mock.add_commit(sub_commit_files(&[("notes/r.md", b"r\n")]), None);
    mock.set_branch(&branch, &reviewer);
    let plan = preview_direct_share(&mock, &sub, direct()).await;
    assert!(
        matches!(plan.action, PlannedAction::ProposalDiverged { .. }),
        "{:?}",
        plan.action
    );
    assert_eq!(plan.note, None);
    mock.set_branch(&branch, &ours);
    write(&sub.domain_root.join("notes/third.md"), b"third\n");
    let plan = preview_direct_share(&mock, &sub, direct()).await;
    assert_eq!(plan.note, Some(preview_proposal_open_note(number)));
    assert!(
        matches!(plan.action, PlannedAction::Update { .. }),
        "{:?}",
        plan.action
    );
    // Naming the open proposal amends it: nothing is opened, so the preview
    // says nothing about opening one.
    let plan = preview_direct_share(
        &mock,
        &sub,
        ShareOptions {
            proposal: Some(number),
            ..direct()
        },
    )
    .await;
    assert_eq!(plan.note, None, "{:?}", plan.action);
    assert!(
        matches!(
            plan.action,
            PlannedAction::Update { number: n, .. } | PlannedAction::Amend { number: n, .. }
                if n == number
        ),
        "{:?}",
        plan.action
    );
}

/// Without any refusal recorded, naming this machine's own open proposal on a
/// direct domain amends it instead of answering that there is nothing to
/// amend.
#[tokio::test]
async fn naming_an_own_open_proposal_on_a_direct_domain_amends_it() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let number = match share_direct(&mock, &sub, choosing(Some(true))).await {
        ProposeOutcome::Proposed(report) => report.number,
        other => panic!("expected Proposed, got {other:?}"),
    };
    write(&sub.domain_root.join("notes/third.md"), b"third\n");
    let outcome = share_direct(
        &mock,
        &sub,
        ShareOptions {
            proposal: Some(number),
            ..direct()
        },
    )
    .await;
    match outcome {
        ProposeOutcome::Updated(updated) => assert_eq!(updated.number, number),
        other => panic!("expected the named proposal to be amended, got {other:?}"),
    }
    assert_eq!(count(&mock, "update_branch:main:"), 0, "no direct attempt");
    assert!(load_state(&sub.state_dir).direct_refused.is_empty());
}

#[tokio::test]
async fn propose_preview_on_a_direct_domain_names_the_commit_and_the_refusals() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let before = mock.calls().len();
    let plan = propose_preview(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        direct(),
    )
    .await
    .unwrap();
    assert_eq!(
        plan.action,
        PlannedAction::Commit {
            branch: "main".to_string()
        }
    );
    assert_eq!(plan.sharing, Sharing::Direct);
    assert_eq!(plan.effective_title, "Share updates from Brand Team");
    assert_eq!(plan.changes.changes.len(), 3);
    assert!(!mock.calls()[before..].iter().any(|c| is_write_call(c)));
    assert!(
        !mock.calls()[before..]
            .iter()
            .any(|c| c.starts_with("list_stacks")),
        "no stacks probe on a direct domain"
    );

    seed_proposal(&sub.state_dir, 9, "notes/other.md", None);
    mock.set_proposal_state(9, ProposalState::Open);
    let plan = propose_preview(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        direct(),
    )
    .await
    .unwrap();
    assert_eq!(
        plan.action,
        PlannedAction::ProposalOpen {
            number: 9,
            url: "https://example.test/pull/9".to_string(),
            title: "Share proposal 9".to_string(),
            own: true
        }
    );
    assert_eq!(plan.effective_title, "");
    assert_eq!(
        plan.changes.changes.len(),
        3,
        "the changes ride beside the refusal"
    );

    let mut st = load_state(&sub.state_dir);
    st.proposals.clear();
    st.save(&sub.state_dir).unwrap();
    committed(share_direct(&mock, &sub, direct()).await);
    let plan = propose_preview(
        &mock,
        &share_spec(),
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        direct(),
    )
    .await
    .unwrap();
    assert_eq!(plan.action, PlannedAction::NothingToShare);
}

#[tokio::test]
async fn materialise_base_paths_writes_the_folder_from_the_base_copies() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let report = committed(share_direct(&mock, &sub, direct()).await);
    // Undo the folder by hand, then ask for it back from the base copies.
    write(&sub.domain_root.join("notes/edit.md"), b"stale\n");
    write(&sub.domain_root.join("notes/gone.md"), b"back?\n");
    std::fs::remove_file(sub.domain_root.join("notes/added.md")).unwrap();
    let paths: Vec<String> = report
        .added
        .iter()
        .chain(&report.updated)
        .chain(&report.deleted)
        .cloned()
        .collect();
    crystalline_remote::ops::materialise_base_paths(&sub.domain_root, &sub.state_dir, &paths)
        .unwrap();
    assert_eq!(read(&sub.domain_root.join("notes/edit.md")), b"after\n");
    assert_eq!(
        read(&sub.domain_root.join("notes/added.md")),
        b"brand new\n"
    );
    assert!(!sub.domain_root.join("notes/gone.md").exists());
    let err = crystalline_remote::ops::materialise_base_paths(
        &sub.domain_root,
        &sub.state_dir,
        &["../escape.md".to_string()],
    )
    .unwrap_err();
    assert!(matches!(err, RemoteError::State(_)), "{err}");
}

// Scenario 19 (e): full circle. The mock merges the proposed branch into
// main verbatim; a later pull consumes the proposal to history as Merged
// with no conflicts, through real propose output rather than seeded state.

#[tokio::test]
async fn scenario_19_propose_full_circle_merged_verbatim_is_consumed_by_pull() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(sub_commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    write(&sub.domain_root.join("notes/new.md"), b"shared content\n");

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };

    // The mock "merges" the proposed branch into main verbatim: a
    // fast-forward onto exactly the commit propose created.
    let branch_commit = mock.branch_commit(&report.branch).unwrap();
    mock.set_branch("main", &branch_commit);
    mock.set_proposal_state(report.number, ProposalState::Merged);

    let pull_report = pull(&mock, &spec, &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(pull_report.conflicts.is_empty());
    assert_eq!(
        pull_report.proposals,
        vec![(report.number, ProposalStatus::Merged)]
    );

    let st = load_state(&sub.state_dir);
    assert!(st.proposals.is_empty());
    assert_eq!(st.history.len(), 1);
    assert_eq!(st.history[0].number, report.number);
    assert_eq!(st.history[0].status, ProposalStatus::Merged);
    assert_eq!(
        read(&sub.domain_root.join("notes/new.md")),
        b"shared content\n"
    );
}

// Scenario 20 (f): amended circle. The mock merges an amended version of the
// proposal; the pull's override path applies since the local hash still
// matches what was proposed, so the amendment wins silently.

#[tokio::test]
async fn scenario_20_propose_amended_merge_upstream_wins_silently() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(sub_commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    write(&sub.domain_root.join("notes/new.md"), b"proposed content\n");

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };

    // A reviewer amends the content before merging: a new commit parented on
    // c1 (not the proposed branch commit) landing different bytes at the
    // same path.
    let amended = b"amended by the reviewer\n";
    let c2 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/new.md", amended)]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    mock.set_proposal_state(report.number, ProposalState::Merged);

    let pull_report = pull(&mock, &spec, &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(pull_report.conflicts.is_empty(), "amendment wins silently");
    assert_eq!(read(&sub.domain_root.join("notes/new.md")), amended);

    let st = load_state(&sub.state_dir);
    assert!(st.proposals.is_empty());
    assert_eq!(st.history[0].status, ProposalStatus::Merged);
}

// Scenario 20: withdraw. Closing an open proposal on the forge, the optional
// revert, the declined and merged cases, a close failure and the targeting
// rules.

#[tokio::test]
async fn scenario_20_withdraw_open_closes_the_pr_and_keeps_files() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;

    let report = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(report.number, first.number);
    assert!(report.closed);
    assert!(report.restored.is_empty() && report.deleted.is_empty());

    let calls = mock.calls();
    assert!(
        calls.contains(&format!("close_proposal:{}", first.number)),
        "{calls:?}"
    );
    assert!(
        calls.contains(&format!("delete_branch:{}", first.branch)),
        "{calls:?}"
    );

    let st = load_state(&sub.state_dir);
    assert!(st.proposals.is_empty());
    assert_eq!(st.history[0].number, first.number);
    assert_eq!(st.history[0].status, ProposalStatus::Withdrawn);
    // The local edit survives: withdraw without revert never touches files.
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha v2\n");
}

#[tokio::test]
async fn scenario_20_withdraw_revert_restores_undiverged_files() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/edit.md", b"before\n"),
            ("notes/gone.md", b"bye\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    write(&sub.domain_root.join("notes/edit.md"), b"after\n");
    write(&sub.domain_root.join("notes/added.md"), b"brand new\n");
    std::fs::remove_file(sub.domain_root.join("notes/gone.md")).unwrap();
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("{other:?}"),
    };
    // One file diverges after sharing: it must be left alone.
    write(
        &sub.domain_root.join("notes/added.md"),
        b"kept working on it\n",
    );

    let w = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(report.number),
        true,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    let mut restored = w.restored.clone();
    restored.sort();
    assert_eq!(
        restored,
        vec!["notes/edit.md".to_string(), "notes/gone.md".to_string()]
    );
    assert!(w.deleted.is_empty());
    assert_eq!(w.skipped_diverged, vec!["notes/added.md".to_string()]);
    assert_eq!(read(&sub.domain_root.join("notes/edit.md")), b"before\n");
    assert_eq!(read(&sub.domain_root.join("notes/gone.md")), b"bye\n");
    assert_eq!(
        read(&sub.domain_root.join("notes/added.md")),
        b"kept working on it\n"
    );
}

/// A revert never writes a second copy of a file that is already there under
/// another spelling of the same name.
///
/// The withdrawal's reads are keyed on the proposal's recorded path, which is
/// the base snapshot's spelling. On a case-sensitive filesystem that spelling
/// opens nothing when the file has been re-cased, so the `Deleted` arm sees an
/// absent file, calls it undiverged and writes the base content back - landing
/// a duplicate engram inside a tracked domain beside the real one. Routing the
/// read through the detector's disk spelling is what makes the arm see the
/// file that is really there and report it as diverged instead.
///
/// Passes either way on a case-insensitive filesystem, where the two spellings
/// are one file; the volume this was demonstrated on was a case-sensitive APFS
/// image.
#[tokio::test]
async fn scenario_20_withdraw_revert_writes_no_duplicate_at_a_recased_path() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/gone.md", b"bye\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    std::fs::remove_file(sub.domain_root.join("notes/gone.md")).unwrap();
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("{other:?}"),
    };

    // The file comes back after the share, under a different spelling of the
    // same name - the shape a re-case makes, and the one the folding detector
    // now treats as the same file.
    write(&sub.domain_root.join("notes/Gone.md"), b"back, renamed\n");

    let w = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(report.number),
        true,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();

    assert_eq!(
        w.skipped_diverged,
        vec!["notes/gone.md".to_string()],
        "the file is there under the other spelling, so it is newer work"
    );
    assert!(
        w.restored.is_empty(),
        "and nothing was put back over it: {:?}",
        w.restored
    );
    let names: Vec<String> = std::fs::read_dir(sub.domain_root.join("notes"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.eq_ignore_ascii_case("gone.md"))
        .collect();
    assert_eq!(
        names,
        vec!["Gone.md".to_string()],
        "exactly one copy of the engram, at the spelling on disk"
    );
    assert_eq!(
        read(&sub.domain_root.join("notes/Gone.md")),
        b"back, renamed\n"
    );
}

#[tokio::test]
async fn scenario_20_withdraw_declined_skips_the_close() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.set_proposal_state(first.number, ProposalState::Declined);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    let report = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert!(!report.closed);
    let calls = mock.calls();
    assert!(
        !calls.contains(&format!("close_proposal:{}", first.number)),
        "{calls:?}"
    );
    assert!(
        calls.contains(&format!("delete_branch:{}", first.branch)),
        "{calls:?}"
    );
    let st = load_state(&sub.state_dir);
    assert_eq!(st.history[0].status, ProposalStatus::Withdrawn);
}

#[tokio::test]
async fn scenario_20_withdraw_refuses_a_merged_proposal() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    // A status flip can leave a Merged record standing in `proposals` until
    // the next pull consumes it; withdrawing one is refused outright.
    let mut st = load_state(&sub.state_dir);
    st.proposals[0].status = ProposalStatus::Merged;
    st.save(&sub.state_dir).unwrap();

    let err = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap_err();
    match err {
        // A refusal, not a corrupt state: the proposal is exactly where the
        // record says it is, the caller simply cannot withdraw it any more.
        crystalline_remote::RemoteError::Refused(msg) => {
            assert!(msg.contains("already merged"), "{msg}");
            assert!(
                msg.starts_with(&format!("proposal #{}", first.number)),
                "the refusal reaches the caller unprefixed: {msg}"
            );
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1, "the record is untouched");
    assert!(st.history.is_empty());
}

#[tokio::test]
async fn scenario_20_withdraw_close_failure_aborts_untouched() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.fail_close_proposal(first.number);

    let err = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        true,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            crystalline_remote::RemoteError::Api { status: 500, .. }
        ),
        "{err:?}"
    );
    let st = load_state(&sub.state_dir);
    assert_eq!(
        st.proposals[0].status,
        ProposalStatus::Open,
        "record untouched"
    );
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"alpha v2\n",
        "no revert happened"
    );
}

#[tokio::test]
async fn scenario_20_withdraw_targeting_names_candidates() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // No open proposal, no number: the error lists candidates (none).
    let err = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap_err();
    match err {
        crystalline_remote::RemoteError::NoWithdrawTarget { open, declined } => {
            assert!(open.is_empty() && declined.is_empty());
        }
        other => panic!("expected NoWithdrawTarget, got {other:?}"),
    }

    // An unknown number stays ProposalNotFound.
    let err = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(99),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            crystalline_remote::RemoteError::ProposalNotFound { number: 99 }
        ),
        "{err:?}"
    );
}

// Scenario 21 (g): withdraw --revert. A declined proposal touching three
// files: one verbatim (restored to its base content), one diverged since
// sharing (skipped, untouched) and one proposed addition (deleted). The
// record lands in history as withdrawn.

#[tokio::test]
async fn scenario_21_withdraw_restores_verbatim_deletes_added_skips_diverged() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/keep.md", b"base keep\n"),
            ("notes/diverge.md", b"base diverge\n"),
        ]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    // What a previous share proposed, without going through a real propose
    // call: two modifications and one addition.
    write(&sub.domain_root.join("notes/keep.md"), b"shared keep v2\n");
    write(
        &sub.domain_root.join("notes/diverge.md"),
        b"shared diverge v2\n",
    );
    write(&sub.domain_root.join("notes/added.md"), b"newly added\n");

    let mut state = load_state(&sub.state_dir);
    state.proposals.push(Proposal {
        number: 9,
        url: "https://github.test/pulls/9".to_string(),
        branch: "crystalline/share-brand-000101000000".to_string(),
        title: "Share updates from brand".to_string(),
        created_at: crystalline_core::time::now(),
        status: ProposalStatus::Declined,
        files: vec![
            ProposedFile {
                path: "notes/keep.md".to_string(),
                change: ProposedChange::Modified,
                sha256: Some(sha256_hex(b"shared keep v2\n")),
                blob_sha: None,
                size: None,
            },
            ProposedFile {
                path: "notes/diverge.md".to_string(),
                change: ProposedChange::Modified,
                sha256: Some(sha256_hex(b"shared diverge v2\n")),
                blob_sha: None,
                size: None,
            },
            ProposedFile {
                path: "notes/added.md".to_string(),
                change: ProposedChange::Added,
                sha256: Some(sha256_hex(b"newly added\n")),
                blob_sha: None,
                size: None,
            },
        ],
        head_commit: None,
        pending_head_commit: None,
        base_commit: None,
        review_state: None,
        feedback: Vec::new(),
        updated_at: None,
        author_login: None,
    });
    state.save(&sub.state_dir).unwrap();

    // The user edits notes/diverge.md again after sharing it.
    write(
        &sub.domain_root.join("notes/diverge.md"),
        b"further edited after sharing\n",
    );

    let report = withdraw(
        &mock,
        &spec,
        &sub.domain_root,
        &sub.state_dir,
        Some(9),
        true,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(report.number, 9);
    assert!(!report.closed, "a declined proposal is already closed");
    assert_eq!(report.restored, vec!["notes/keep.md".to_string()]);
    assert_eq!(report.deleted, vec!["notes/added.md".to_string()]);
    assert_eq!(
        report.skipped_diverged,
        vec!["notes/diverge.md".to_string()]
    );

    assert_eq!(read(&sub.domain_root.join("notes/keep.md")), b"base keep\n");
    assert!(!sub.domain_root.join("notes/added.md").exists());
    assert_eq!(
        read(&sub.domain_root.join("notes/diverge.md")),
        b"further edited after sharing\n",
        "a diverged file must be left untouched"
    );

    let st = load_state(&sub.state_dir);
    assert!(st.proposals.is_empty());
    assert_eq!(st.history.len(), 1);
    assert_eq!(st.history[0].number, 9);
    assert_eq!(st.history[0].status, ProposalStatus::Withdrawn);
}

// Scenario 22 (h): resolve. Mine, theirs (both EditEdit and the
// EditDelete-theirs-means-delete case) and a caller-supplied merge, plus the
// remaining count and the unknown-path error listing open conflicts.

/// Subscribes a fresh domain, then drives a real `EditEdit` conflict at
/// `notes/a.md` through an actual pull: base "line one", local "line one
/// LOCAL", upstream "line one UPSTREAM".
async fn seeded_edit_edit_conflict(mock: &MockProvider, spec: &OriginSpec) -> Subscribed {
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one\n"),
        ]),
        None,
    );
    let sub = subscribe_named(mock, spec, &c1, "brand").await;
    write(&sub.domain_root.join("notes/a.md"), b"line one LOCAL\n");
    let c2 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one UPSTREAM\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    pull(mock, spec, &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert_eq!(load_state(&sub.state_dir).conflicts.len(), 1);
    sub
}

#[tokio::test]
async fn scenario_22_resolve_mine_keeps_local_content_untouched() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let sub = seeded_edit_edit_conflict(&mock, &spec).await;

    let report = resolve(
        &sub.domain_root,
        &sub.state_dir,
        "notes/a.md",
        Resolution::Mine,
    )
    .await
    .unwrap();
    assert_eq!(report.resolved, "notes/a.md");
    assert_eq!(report.remaining, 0);
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"line one LOCAL\n"
    );
    assert!(load_state(&sub.state_dir).conflicts.is_empty());
}

#[tokio::test]
async fn scenario_22_resolve_theirs_edit_edit_takes_upstream_content() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let sub = seeded_edit_edit_conflict(&mock, &spec).await;

    let report = resolve(
        &sub.domain_root,
        &sub.state_dir,
        "notes/a.md",
        Resolution::Theirs,
    )
    .await
    .unwrap();
    assert_eq!(report.remaining, 0);
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"line one UPSTREAM\n"
    );
    assert!(load_state(&sub.state_dir).conflicts.is_empty());
}

#[tokio::test]
async fn scenario_22_resolve_theirs_edit_delete_deletes_the_local_file() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"content\n")]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;
    write(&sub.domain_root.join("notes/a.md"), b"locally edited\n");
    let c2 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", b"# Manifest")]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    pull(&mock, &spec, &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert_eq!(load_state(&sub.state_dir).conflicts.len(), 1);

    let report = resolve(
        &sub.domain_root,
        &sub.state_dir,
        "notes/a.md",
        Resolution::Theirs,
    )
    .await
    .unwrap();
    assert_eq!(report.remaining, 0);
    assert!(!sub.domain_root.join("notes/a.md").exists());
    assert!(load_state(&sub.state_dir).conflicts.is_empty());
}

#[tokio::test]
async fn scenario_22_resolve_merged_writes_the_supplied_content() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let sub = seeded_edit_edit_conflict(&mock, &spec).await;

    let merged: &[u8] = b"merged by hand\n";
    let report = resolve(
        &sub.domain_root,
        &sub.state_dir,
        "notes/a.md",
        Resolution::Merged(merged),
    )
    .await
    .unwrap();
    assert_eq!(report.remaining, 0);
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), merged);
}

/// Seeds a re-cased engram that upstream also edited, so the conflict is
/// recorded at a spelling nothing on disk answers to.
///
/// The engram is re-cased locally and edited under its new spelling, so at the
/// recorded spelling the working tree has nothing: the merge sees a base, no
/// local and an upstream edit, which is the one conflict shape reachable with
/// the local file absent. The base snapshot is what still maps `notes/a.md` to
/// the `notes/A.md` the person can see.
async fn seeded_recased_delete_edit_conflict(mock: &MockProvider, spec: &OriginSpec) -> Subscribed {
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one\n"),
        ]),
        None,
    );
    let sub = subscribe_named(mock, spec, &c1, "brand").await;
    std::fs::remove_file(sub.domain_root.join("notes/a.md")).unwrap();
    write(&sub.domain_root.join("notes/A.md"), b"line one LOCAL\n");
    // The whole point of the scenario only exists where the two spellings are
    // two files; on a case-insensitive filesystem this asserts the same
    // outcome over one file, which is why it passes there either way.
    let case_sensitive = !sub.domain_root.join("notes/a.md").exists();

    let c2 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one UPSTREAM\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    pull(mock, spec, &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    let st = load_state(&sub.state_dir);
    assert_eq!(st.conflicts.len(), 1);
    assert_eq!(st.conflicts[0].path, "notes/a.md");
    // Both filesystems reach a conflict here, by different routes, and the
    // kind says which machine this is running on. Where the two spellings are
    // one file the merge sees a local edit and calls it `EditEdit`; where they
    // are two the recorded spelling opens nothing, which is the one conflict
    // shape reachable with the local file absent.
    assert_eq!(
        st.conflicts[0].kind,
        if case_sensitive {
            ConflictKind::DeleteEdit
        } else {
            ConflictKind::EditEdit
        }
    );
    sub
}

/// The names under `notes/` that differ from `a.md` by case alone.
fn a_md_spellings(domain_root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(domain_root.join("notes"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.eq_ignore_ascii_case("a.md"))
        .collect();
    names.sort();
    names
}

/// A hand-merged body lands on the file the domain actually holds, not at the
/// spelling the conflict was recorded under.
///
/// This is the worst member of the recorded-spelling family: written at the
/// recorded spelling the merge goes to a path nothing reads, the live file
/// keeps its pre-merge content and the conflict is cleared anyway, so somebody
/// is told their resolution worked while it silently is not there.
///
/// Passes either way on a case-insensitive filesystem, where the two spellings
/// are one file; demonstrated on a case-sensitive APFS image.
#[tokio::test]
async fn a_resolved_merge_lands_on_the_recased_file() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let sub = seeded_recased_delete_edit_conflict(&mock, &spec).await;

    let merged: &[u8] = b"merged by hand\n";
    let report = resolve(
        &sub.domain_root,
        &sub.state_dir,
        "notes/a.md",
        Resolution::Merged(merged),
    )
    .await
    .unwrap();
    assert_eq!(
        report.resolved, "notes/a.md",
        "the reported channel stays at the recorded spelling"
    );
    assert_eq!(report.remaining, 0);

    assert_eq!(
        read(&sub.domain_root.join("notes/A.md")),
        merged,
        "the merge has to be in the file the person can open"
    );
    assert_eq!(
        a_md_spellings(&sub.domain_root),
        vec!["A.md".to_string()],
        "exactly one copy of the engram, at the spelling on disk"
    );
    assert!(load_state(&sub.state_dir).conflicts.is_empty());
}

/// Taking the origin's copy of a re-cased file replaces it rather than landing
/// a second copy beside it. The same line as the merge above, the milder
/// outcome.
///
/// Passes either way on a case-insensitive filesystem, where the two spellings
/// are one file; demonstrated on a case-sensitive APFS image.
#[tokio::test]
async fn a_resolved_theirs_replaces_the_recased_file() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let sub = seeded_recased_delete_edit_conflict(&mock, &spec).await;

    let report = resolve(
        &sub.domain_root,
        &sub.state_dir,
        "notes/a.md",
        Resolution::Theirs,
    )
    .await
    .unwrap();
    assert_eq!(report.remaining, 0);

    assert_eq!(
        a_md_spellings(&sub.domain_root),
        vec!["A.md".to_string()],
        "exactly one copy of the engram, at the spelling on disk"
    );
    assert_eq!(
        read(&sub.domain_root.join("notes/A.md")),
        b"line one UPSTREAM\n"
    );
    assert!(load_state(&sub.state_dir).conflicts.is_empty());
}

#[tokio::test]
async fn scenario_22_resolve_unknown_path_errors_and_lists_open_conflicts() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let sub = seeded_edit_edit_conflict(&mock, &spec).await;

    let err = resolve(
        &sub.domain_root,
        &sub.state_dir,
        "notes/missing.md",
        Resolution::Mine,
    )
    .await
    .unwrap_err();
    match err {
        crystalline_remote::RemoteError::ConflictNotFound { path, open } => {
            assert_eq!(path, "notes/missing.md");
            assert_eq!(open, vec!["notes/a.md".to_string()]);
        }
        other => panic!("expected ConflictNotFound, got {other:?}"),
    }
    // Untouched: the error refused before any write.
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"line one LOCAL\n"
    );
    assert_eq!(load_state(&sub.state_dir).conflicts.len(), 1);
}

// Scenario 23: the generated title and summary rules, across singular and
// plural counts and every change mix, checked against the actual PR request
// the mock recorded (title and body are otherwise internal to `propose`).

#[tokio::test]
async fn scenario_23_generated_title_pluralizes_additions_only() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(sub_commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    write(&sub.domain_root.join("notes/one.md"), b"one\n");
    write(&sub.domain_root.join("notes/two.md"), b"two\n");

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };
    let req = mock.proposal_request(report.number).unwrap();
    assert_eq!(req.title, "Share 2 new engrams from brand");
    assert_eq!(req.body.lines().next().unwrap(), "Shares 2 new engrams.");
}

#[tokio::test]
async fn scenario_23_generated_title_singular_modification_only() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"v1\n")]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    write(&sub.domain_root.join("notes/a.md"), b"v2\n");

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };
    let req = mock.proposal_request(report.number).unwrap();
    assert_eq!(req.title, "Refine 1 engram in brand");
    assert_eq!(req.body.lines().next().unwrap(), "Refines 1 engram.");
}

#[tokio::test]
async fn scenario_23_generated_summary_joins_three_plural_clauses_without_an_oxford_comma() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/m1.md", b"v1\n"),
            ("notes/m2.md", b"v1\n"),
            ("notes/d1.md", b"v1\n"),
            ("notes/d2.md", b"v1\n"),
        ]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    write(&sub.domain_root.join("notes/a1.md"), b"new\n");
    write(&sub.domain_root.join("notes/a2.md"), b"new\n");
    write(&sub.domain_root.join("notes/m1.md"), b"v2\n");
    write(&sub.domain_root.join("notes/m2.md"), b"v2\n");
    std::fs::remove_file(sub.domain_root.join("notes/d1.md")).unwrap();
    std::fs::remove_file(sub.domain_root.join("notes/d2.md")).unwrap();

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };

    // A mixed change set always titles as a generic update, regardless of
    // how many files each kind touches.
    let req = mock.proposal_request(report.number).unwrap();
    assert_eq!(req.title, "Share updates from brand");
    assert_eq!(
        report.summary,
        "Shares 2 new engrams, refines 2 engrams and retires 2 engrams."
    );
    assert_eq!(req.body.lines().next().unwrap(), report.summary);
}

#[tokio::test]
async fn scenario_23_caller_supplied_title_and_description_are_used_verbatim() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(sub_commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    let sub = subscribe_named(&mock, &spec, &c1, "brand").await;

    write(&sub.domain_root.join("notes/new.md"), b"content\n");

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "brand",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: Some("My own title"),
            description: Some("My own description, written by hand."),
            proposal: None,
            stacks_allowed: false,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };

    let req = mock.proposal_request(report.number).unwrap();
    assert_eq!(req.title, "My own title");
    assert_eq!(req.body, "My own description, written by hand.");
    // The state also records the caller's title, not a generated one.
    let recorded = &load_state(&sub.state_dir).proposals[0];
    assert_eq!(recorded.title, "My own title");
}

// Scenario 24: a domain whose origin carries hidden upstream paths (a
// dot-file, a dot-directory, the domain config file) never extracts the
// hidden ones to the working tree or the base snapshot; the domain config
// file is the one dot-prefixed exception, since it travels with the domain
// like any other tracked file. Status then reports zero local changes (the
// hidden paths are invisible to both the base snapshot and the local-change
// walk, so nothing looks deleted), and a later share proposal for a trivial
// visible edit proposes only that edit, never a `Deleted` entry for a hidden
// path the domain never tracked in the first place.

#[tokio::test]
async fn scenario_24_hidden_upstream_paths_never_extract_status_or_share_clean() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha"),
            (".gitignore", b"target/\n"),
            (".github/workflows/ci.yml", b"name: ci\n"),
            (".crystalline.yaml", b"config: true\n"),
        ]),
        None,
    );
    let (sub, report) = subscribe_at(&mock, &c1).await;

    // Working tree: the visible file and the domain config file land, the
    // hidden dot-file and dot-directory never do.
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha");
    assert_eq!(
        read(&sub.domain_root.join(".crystalline.yaml")),
        b"config: true\n"
    );
    assert!(!sub.domain_root.join(".gitignore").exists());
    assert!(!sub.domain_root.join(".github").exists());
    assert_eq!(
        report.files_written, 3,
        "MANIFEST.md, notes/a.md and .crystalline.yaml; the two hidden paths never count"
    );

    // Origin state: the same three paths, nothing hidden stamped.
    let st = load_state(&sub.state_dir);
    let mut stamped: Vec<&str> = st.files.keys().map(String::as_str).collect();
    stamped.sort();
    assert_eq!(
        stamped,
        vec![".crystalline.yaml", "MANIFEST.md", "notes/a.md"]
    );
    assert!(!st.files.contains_key(".gitignore"));
    assert!(!st.files.contains_key(".github/workflows/ci.yml"));

    // Status: the hidden paths this domain never tracked cannot show up as
    // local changes, since the base snapshot never claimed them either.
    let status_report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(
        status_report.local_changes, 0,
        "{:?}",
        status_report.local_changes
    );

    // A trivial visible edit proposes only that edit: no `Deleted` entries
    // for hidden paths the domain never tracked.
    write(&sub.domain_root.join("notes/a.md"), b"alpha revised\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "team-knowledge",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let share_report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };
    assert_eq!(share_report.updated, vec!["notes/a.md".to_string()]);
    assert!(share_report.added.is_empty(), "{:?}", share_report.added);
    assert!(
        share_report.deleted.is_empty(),
        "no hidden path may be proposed for deletion: {:?}",
        share_report.deleted
    );
}

// Scenario 25: upstream adds a hidden file (a compare-driven pull, the
// ordinary path when the change set is small). The pull ignores it entirely:
// not written to the working tree, not stamped into the base snapshot and not
// reported in `applied`, even though the base commit still advances to head.

#[tokio::test]
async fn scenario_25_pull_ignores_a_hidden_upstream_addition_via_compare() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha"),
            (".github/workflows/ci.yml", b"name: ci\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(!report.up_to_date);
    assert!(report.applied.is_empty(), "{:?}", report.applied);
    assert!(!sub.domain_root.join(".github").exists());

    let st = load_state(&sub.state_dir);
    assert!(!st.files.contains_key(".github/workflows/ci.yml"));
    assert_eq!(st.base_commit, c2, "base still advances to head");
}

// Scenario 26: the same hidden-addition pull, forced through the whole-tree
// tarball diff fallback (a truncated compare) instead of the compare-based
// path scenario 25 exercises, so both routes into `extract_tarball` agree.

#[tokio::test]
async fn scenario_26_pull_ignores_a_hidden_upstream_addition_via_tarball_fallback() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha revised\n"),
            (".env", b"SECRET=upstream\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    mock.set_truncate(true);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(!report.up_to_date);
    assert_eq!(report.applied, vec!["notes/a.md".to_string()]);
    assert!(!sub.domain_root.join(".env").exists());

    let st = load_state(&sub.state_dir);
    assert!(!st.files.contains_key(".env"));
    assert_eq!(st.base_commit, c2);
}

// --- M10: team-domain out-of-subtree artifact mirror --------------------------
//
// A team domain materializes only its subtree into the working tree, so an
// out-of-subtree provisioning decl (`skills: ../skills`) is served from a
// mirror `subscribe` and `pull` maintain under `<state_dir>/artifacts/<kind>`,
// exactly where `crystalline_core::provision::resolve_source_roots` points a
// team domain's out-of-subtree decls. The mirror's decl set comes from the
// MANIFEST bytes inside the fetched tarball, never the local working tree.

/// A team origin whose domain lives at the `knowledge/` subpath, so a
/// `../skills` decl points at a sibling folder at the repository root rather
/// than climbing out of the repository.
fn team_spec() -> OriginSpec {
    OriginSpec {
        repo: "team/knowledge".to_string(),
        subpath: Some("knowledge".to_string()),
        branch: "main".to_string(),
    }
}

/// A valid MANIFEST engram carrying `provisioning` as its Provisioning bullets.
fn manifest_md(provisioning: &str) -> Vec<u8> {
    let mut source = crystalline_core::manifest_template("Team", "2026-07-10");
    source.push_str("\n## Provisioning\n\n");
    source.push_str(provisioning);
    source.into_bytes()
}

/// A repo-relative path to owned-bytes commit map, for fixtures that mix the
/// domain subtree with out-of-subtree artifact folders in one commit.
fn commit_map(pairs: Vec<(&str, Vec<u8>)>) -> BTreeMap<String, Vec<u8>> {
    pairs
        .into_iter()
        .map(|(path, content)| (path.to_string(), content))
        .collect()
}

#[tokio::test]
async fn subscribe_materializes_out_of_subtree_artifact_mirror() {
    let mock = MockProvider::new();
    let manifest = manifest_md("- skills: ../skills\n- mcps: ../mcps\n- agents: agents\n");
    let c1 = mock.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", manifest.clone()),
            (
                "knowledge/agents/local.md",
                b"served from the working tree".to_vec(),
            ),
            ("skills/tide-tables/SKILL.md", b"# Tide Tables\n".to_vec()),
            (
                "skills/tide-tables/scripts/chart.sh",
                b"echo chart\n".to_vec(),
            ),
            (
                "mcps/lighthouse.json",
                br#"{"server":{"command":"x"}}"#.to_vec(),
            ),
        ]),
        None,
    );
    let spec = team_spec();
    let sub = subscribe_named(&mock, &spec, &c1, "team-knowledge").await;

    // The out-of-subtree folders land under artifacts/<kind>, keyed by kind.
    let artifacts = sub.state_dir.join("artifacts");
    assert_eq!(
        read(&artifacts.join("skills/tide-tables/SKILL.md")),
        b"# Tide Tables\n"
    );
    assert_eq!(
        read(&artifacts.join("skills/tide-tables/scripts/chart.sh")),
        b"echo chart\n"
    );
    assert_eq!(
        read(&artifacts.join("mcps/lighthouse.json")),
        br#"{"server":{"command":"x"}}"#
    );

    // An in-subtree decl creates no mirror dir; the working tree serves it.
    assert!(!artifacts.join("agents").exists());
    assert_eq!(
        read(&sub.domain_root.join("agents/local.md")),
        b"served from the working tree"
    );
    // The out-of-subtree folders never leak into the working tree.
    assert!(!sub.domain_root.join("skills").exists());
    assert!(!sub.domain_root.join("mcps").exists());
}

#[tokio::test]
async fn pull_refreshes_mirror_when_artifact_files_change() {
    let mock = MockProvider::new();
    let manifest = manifest_md("- skills: ../skills\n");
    let c1 = mock.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", manifest.clone()),
            ("skills/tide-tables/SKILL.md", b"# v1\n".to_vec()),
        ]),
        None,
    );
    let spec = team_spec();
    let sub = subscribe_named(&mock, &spec, &c1, "team-knowledge").await;
    let mirrored = sub.state_dir.join("artifacts/skills/tide-tables/SKILL.md");
    assert_eq!(read(&mirrored), b"# v1\n");

    // Upstream changes a mirrored file only; the MANIFEST is unchanged, so the
    // refresh is driven by the changed path falling under the declared root
    // (the compare path, since the change set is small).
    let c2 = mock.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", manifest.clone()),
            ("skills/tide-tables/SKILL.md", b"# v2 upstream\n".to_vec()),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec, &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(!report.up_to_date);
    assert_eq!(read(&mirrored), b"# v2 upstream\n");
    assert_eq!(load_state(&sub.state_dir).base_commit, c2);
}

#[tokio::test]
async fn pull_manifest_change_reshapes_mirror() {
    let mock = MockProvider::new();
    let m1 = manifest_md("- skills: ../skills\n");
    let c1 = mock.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", m1.clone()),
            ("skills/tide-tables/SKILL.md", b"skill\n".to_vec()),
            ("agents/pilot.md", b"pilot\n".to_vec()),
        ]),
        None,
    );
    let spec = team_spec();
    let sub = subscribe_named(&mock, &spec, &c1, "team-knowledge").await;
    assert!(
        sub.state_dir
            .join("artifacts/skills/tide-tables/SKILL.md")
            .exists()
    );
    assert!(!sub.state_dir.join("artifacts/agents").exists());

    // Upstream drops the skills decl and adds an agents decl. The MANIFEST
    // changed, so the mirror is rebuilt from the new decl set.
    let m2 = manifest_md("- agents: ../agents\n");
    let c2 = mock.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", m2.clone()),
            ("skills/tide-tables/SKILL.md", b"skill\n".to_vec()),
            ("agents/pilot.md", b"pilot\n".to_vec()),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    pull(&mock, &spec, &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    // The dropped kind is pruned, the added kind is materialized.
    assert!(!sub.state_dir.join("artifacts/skills").exists());
    assert_eq!(
        read(&sub.state_dir.join("artifacts/agents/pilot.md")),
        b"pilot\n"
    );
}

#[tokio::test]
async fn escaping_decl_fails_subscribe_and_pull() {
    let spec = team_spec();
    let hostile = manifest_md("- skills: ../../evil\n");

    // Subscribe: a decl normalizing outside the repository root fails outright
    // with the target untouched.
    let mock = MockProvider::new();
    let bad = mock.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", hostile.clone()),
            ("evil/x.md", b"nope\n".to_vec()),
        ]),
        None,
    );
    mock.set_branch("main", &bad);
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let domain_root = work.path().join("domain");
    let state_dir = state.path().join("origin");
    let err = subscribe(
        &mock,
        &spec,
        &domain_root,
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, crystalline_remote::RemoteError::State(_)),
        "{err:?}"
    );
    assert!(
        !domain_root.exists(),
        "subscribe must leave the target untouched"
    );
    assert!(OriginState::load(&state_dir).unwrap().is_none());

    // Pull: a clean subscribe, then a later commit whose MANIFEST turns a decl
    // hostile fails the pull and leaves the previous mirror and base intact.
    let mock2 = MockProvider::new();
    let good = manifest_md("- skills: ../skills\n");
    let c1 = mock2.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", good.clone()),
            ("skills/tide-tables/SKILL.md", b"good\n".to_vec()),
        ]),
        None,
    );
    let sub = subscribe_named(&mock2, &spec, &c1, "team-knowledge").await;
    let mirrored = sub.state_dir.join("artifacts/skills/tide-tables/SKILL.md");
    assert_eq!(read(&mirrored), b"good\n");

    let c2 = mock2.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", hostile.clone()),
            ("skills/tide-tables/SKILL.md", b"good\n".to_vec()),
            ("evil/x.md", b"nope\n".to_vec()),
        ]),
        Some(&c1),
    );
    mock2.set_branch("main", &c2);

    let err = pull(&mock2, &spec, &sub.domain_root, &sub.state_dir)
        .await
        .unwrap_err();
    assert!(
        matches!(err, crystalline_remote::RemoteError::State(_)),
        "{err:?}"
    );
    assert_eq!(
        read(&mirrored),
        b"good\n",
        "the previous mirror stays intact"
    );
    assert_eq!(
        load_state(&sub.state_dir).base_commit,
        c1,
        "the base is not advanced when the mirror refresh fails"
    );
}

// Domain removal (section 3): the mirror lives entirely inside the origin
// state directory and never in the working tree. `crystalline` removes a
// domain by dropping it from the config and leaving its files and index rows
// untouched (see `crystalline_cli::cmd::domain_remove`); nothing deletes the
// origin state directory today, so the mirror shares the exact fate of the
// base snapshot and state.json - reclaimed whenever origin state is. This test
// proves the containment that makes any origin-state reclamation sufficient.
#[tokio::test]
async fn domain_removal_drops_the_mirror() {
    let mock = MockProvider::new();
    let manifest = manifest_md("- skills: ../skills\n");
    let c1 = mock.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", manifest.clone()),
            ("skills/tide-tables/SKILL.md", b"skill\n".to_vec()),
        ]),
        None,
    );
    let spec = team_spec();
    let sub = subscribe_named(&mock, &spec, &c1, "team-knowledge").await;

    let artifacts = sub.state_dir.join("artifacts");
    assert!(artifacts.join("skills/tide-tables/SKILL.md").exists());
    // The mirror is never in the working tree, so reclaiming origin state is
    // enough to drop it: no stray artifact folder lingers beside the engrams.
    assert!(!sub.domain_root.join("skills").exists());

    std::fs::remove_dir_all(&sub.state_dir).unwrap();
    assert!(!artifacts.exists());
}

/// Installs a scratch `HOME` and `XDG_STATE_HOME` for a test and restores the
/// previous values on drop, even if an assertion panics. Env must stay
/// installed across the whole test, since both
/// `crystalline_core::config::origin_state_dir` and `resolve_source_roots`
/// (which recomputes it) must resolve to the same scratch state directory.
/// Holds `crate::common::HOME_LOCK` for its whole life, since the suites
/// share one process under the `cargo test` fallback.
struct EnvGuard {
    home: Option<std::ffi::OsString>,
    xdg_state: Option<std::ffi::OsString>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl EnvGuard {
    fn install(home: &Path) -> EnvGuard {
        let lock = crate::common::HOME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let guard = EnvGuard {
            home: std::env::var_os("HOME"),
            xdg_state: std::env::var_os("XDG_STATE_HOME"),
            _lock: lock,
        };
        // SAFETY: every test of this binary that writes HOME or
        // XDG_STATE_HOME holds `crate::common::HOME_LOCK`, and the guard
        // restores both on drop before it lets the lock go.
        unsafe {
            std::env::set_var("HOME", home);
            std::env::set_var("XDG_STATE_HOME", home.join("state"));
        }
        guard
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: see `install` - the lock field is released only after this body runs.
        unsafe {
            match &self.home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match &self.xdg_state {
                Some(v) => std::env::set_var("XDG_STATE_HOME", v),
                None => std::env::remove_var("XDG_STATE_HOME"),
            }
        }
    }
}

// End-to-end at the core boundary: a subscribe-shaped mirror is visible to the
// core provisioning chain. With `origin_state_dir` pointed at a scratch state
// directory, `resolve_source_roots` resolves the `../skills` decl into the
// mirror, `scan_domain` reads the mirrored skill and `desired_set` surfaces its
// rel key sourced from the mirror.
#[tokio::test]
async fn mirror_flows_through_resolve_scan_and_desired_set() {
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::install(home.path());

    let domain = "harbor-team";
    let spec = team_spec();
    let mock = MockProvider::new();
    let manifest = manifest_md("- skills: ../skills\n");
    let c1 = mock.add_commit(
        commit_map(vec![
            ("knowledge/MANIFEST.md", manifest.clone()),
            ("skills/tide-tables/SKILL.md", b"# Tide Tables\n".to_vec()),
            ("skills/tide-tables/scripts/chart.sh", b"echo\n".to_vec()),
        ]),
        None,
    );
    mock.set_branch("main", &c1);

    let state_dir = crystalline_core::config::origin_state_dir(domain).unwrap();
    let work = tempfile::tempdir().unwrap();
    let domain_root = work.path().join("harbor");
    subscribe(
        &mock,
        &spec,
        &domain_root,
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .unwrap();

    // A team-domain entry pointing at the materialized working tree and origin.
    let mut entry = crystalline_core::config::DomainEntry::file(&domain_root);
    entry.origin = Some(crystalline_core::config::OriginConfig {
        repo: "team/knowledge".to_string(),
        path: Some("knowledge".to_string()),
        branch: None,
        poll_secs: None,
    });

    let roots = crystalline_core::provision::resolve_source_roots(domain, &entry);
    let mirror_skills = state_dir.join("artifacts").join("skills");
    assert!(
        roots.iter().any(
            |(kind, path)| *kind == crystalline_core::ArtifactType::Skills
                && *path == mirror_skills
        ),
        "resolve_source_roots should point the skills decl at the mirror: {roots:?}"
    );

    let (artifacts, _notices) = crystalline_core::provision::scan_domain(domain, &roots);
    let (desired, _notices) = crystalline_core::provision::desired_set(
        crystalline_core::HarnessKind::ClaudeCode,
        std::slice::from_ref(&artifacts),
    );

    let key = "skills/tide-tables/SKILL.md";
    assert!(
        desired.files.contains_key(key),
        "desired set should carry the mirrored skill: {:?}",
        desired.files.keys().collect::<Vec<_>>()
    );
    let source = desired.files[key]
        .source_path()
        .expect("a passthrough skill keeps its source path");
    assert!(
        source.starts_with(&mirror_skills),
        "the winning source should be the mirror: {source:?}"
    );

    // Keep the scratch directories alive until every assertion has run.
    drop(home);
    drop(work);
}

// Scenario 27: a second share while the first proposal is open updates it in
// place: one new commit on the same branch, ref advanced, body PATCHed, still
// exactly one Proposal record and no second create_proposal.

#[tokio::test]
async fn scenario_27_consecutive_shares_update_one_proposal() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    let head_after_create = mock.branch_commit(&first.branch).unwrap();

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let updated = match outcome {
        ProposeOutcome::Updated(r) => r,
        other => panic!("expected Updated, got {other:?}"),
    };
    assert_eq!(updated.number, first.number, "same PR");
    assert_eq!(updated.url, first.url, "same URL");
    assert_eq!(updated.branch, first.branch, "same branch");

    // The branch advanced by exactly one new commit whose parent is the
    // previous head, and the record moved with it.
    let head_after_update = mock.branch_commit(&first.branch).unwrap();
    assert_ne!(head_after_update, head_after_create);
    assert_eq!(
        mock.commit_parents(&head_after_update).unwrap(),
        vec![head_after_create.clone()]
    );
    let calls = mock.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.starts_with("create_proposal:"))
            .count(),
        1,
        "never a second PR: {calls:?}"
    );
    assert!(
        calls.contains(&format!(
            "update_branch:{}:{head_after_update}:force=false",
            first.branch
        )),
        "{calls:?}"
    );
    assert!(
        calls.contains(&format!("update_proposal:{}", first.number)),
        "{calls:?}"
    );
    // The body was regenerated from the fresh change list.
    let req = mock.proposal_request(first.number).unwrap();
    assert!(req.body.contains("notes/b.md"), "{}", req.body);

    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1);
    let prop = &st.proposals[0];
    assert_eq!(
        prop.head_commit.as_deref(),
        Some(head_after_update.as_str())
    );
    assert_eq!(prop.base_commit.as_deref(), Some(st.base_commit.as_str()));
    assert!(prop.updated_at.is_some());
    // Both changed files are on the record now.
    let mut paths: Vec<_> = prop.files.iter().map(|f| f.path.clone()).collect();
    paths.sort();
    assert_eq!(
        paths,
        vec!["notes/a.md".to_string(), "notes/b.md".to_string()]
    );
}

// Scenario 28: when upstream advanced between shares, the update commit gets
// two parents (branch head first, then the new base) so the PR's merge base
// moves forward and the diff never shows upstream changes as ours.

#[tokio::test]
async fn scenario_28_share_update_after_upstream_advance_makes_a_merge_commit() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    let head_after_create = mock.branch_commit(&first.branch).unwrap();

    // Upstream gains an unrelated file; the pull inside the next propose
    // integrates it and advances base_commit past the recorded one.
    let old_base = load_state(&sub.state_dir).base_commit.clone();
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha\n"),
            ("notes/upstream.md", b"from the team\n"),
        ]),
        Some(&old_base),
    );
    mock.set_branch("main", &c2);

    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, ProposeOutcome::Updated(_)), "{outcome:?}");

    let head_after_update = mock.branch_commit(&first.branch).unwrap();
    let st = load_state(&sub.state_dir);
    assert_eq!(
        mock.commit_parents(&head_after_update).unwrap(),
        vec![head_after_create, st.base_commit.clone()],
        "branch head first, then the advanced base"
    );
    assert_eq!(
        st.proposals[0].base_commit.as_deref(),
        Some(st.base_commit.as_str()),
        "the record's base moved with the merge"
    );
}

// Scenario 29: a reviewer-amended branch refuses the update with no writes.

#[tokio::test]
async fn scenario_29_diverged_branch_refuses_with_no_writes() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;

    // A reviewer pushes a commit onto the proposal branch: the live head no
    // longer matches the recorded head_commit.
    let reviewer = mock.add_commit(commit_files(&[("MANIFEST.md", b"# amended")]), None);
    mock.set_branch(&first.branch, &reviewer);
    let writes_before = mock
        .calls()
        .iter()
        .filter(|c| {
            c.starts_with("create_blob:")
                || c.starts_with("create_tree:")
                || c.starts_with("create_commit:")
                || c.starts_with("create_branch:")
                || c.starts_with("update_branch:")
                || c.starts_with("update_proposal:")
                || c.starts_with("create_proposal:")
        })
        .count();

    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    match outcome {
        ProposeOutcome::ProposalDiverged {
            number,
            url,
            branch,
        } => {
            assert_eq!(number, first.number);
            assert_eq!(url, first.url);
            assert_eq!(branch, first.branch);
        }
        other => panic!("expected ProposalDiverged, got {other:?}"),
    }
    let writes_after = mock
        .calls()
        .iter()
        .filter(|c| {
            c.starts_with("create_blob:")
                || c.starts_with("create_tree:")
                || c.starts_with("create_commit:")
                || c.starts_with("create_branch:")
                || c.starts_with("update_branch:")
                || c.starts_with("update_proposal:")
                || c.starts_with("create_proposal:")
        })
        .count();
    assert_eq!(writes_after, writes_before, "no provider write happened");
    // The record is untouched: still Open, still the old head.
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals[0].status, ProposalStatus::Open);
}

// Scenario 30: a declined proposal is superseded by the next share - moved to
// history keeping Declined, its branch best-effort deleted, and a fresh PR
// opened.

#[tokio::test]
async fn scenario_30_declined_proposal_is_superseded_on_next_share() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.set_proposal_state(first.number, ProposalState::Declined);
    // The pull inside the next propose marks it Declined first.

    write(&sub.domain_root.join("notes/e.md"), b"epsilon\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let second = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected a fresh Proposed, got {other:?}"),
    };
    assert_ne!(second.number, first.number);

    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1, "only the new proposal remains");
    assert_eq!(st.proposals[0].number, second.number);
    assert_eq!(st.history[0].number, first.number);
    assert_eq!(st.history[0].status, ProposalStatus::Declined);
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", first.branch)),
        "{:?}",
        mock.calls()
    );
}

// Scenario 31: an open record whose branch ref is gone refreshes once; still
// open with no branch means it is treated as declined and a new share opens.

#[tokio::test]
async fn scenario_31_gone_ref_with_open_pr_treats_as_declined_and_creates_new() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    // Someone deleted the branch out from under the still-open PR.
    let _ = mock.delete_branch(&spec(), &first.branch).await;

    write(&sub.domain_root.join("notes/f.md"), b"zeta\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let second = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };
    assert_ne!(second.number, first.number);
    let st = load_state(&sub.state_dir);
    assert_eq!(st.history[0].number, first.number);
    assert_eq!(st.history[0].status, ProposalStatus::Declined);
}

// Scenario 32 (migration): a pre-extension record with head_commit None
// adopts the live branch head silently on its first update.

#[tokio::test]
async fn scenario_32_migration_none_head_commit_adopts_live_head() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    // Erase the recorded head, simulating a record written before the field.
    let mut st = load_state(&sub.state_dir);
    st.proposals[0].head_commit = None;
    st.proposals[0].base_commit = None;
    st.save(&sub.state_dir).unwrap();

    write(&sub.domain_root.join("notes/g.md"), b"eta\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, ProposeOutcome::Updated(_)), "{outcome:?}");
    let st = load_state(&sub.state_dir);
    assert_eq!(
        st.proposals[0].head_commit.as_deref(),
        Some(mock.branch_commit(&first.branch).unwrap().as_str())
    );
    assert_eq!(st.proposals[0].number, first.number);
}

// An interrupted share-update - the branch moved, the proposal patch failed -
// heals on the next share instead of blaming a reviewer forever.

#[tokio::test]
async fn an_interrupted_update_heals_on_the_next_share() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    let head_before = mock.branch_commit(&first.branch).unwrap();

    // Cut the update in half at the worst possible place: `update_branch`
    // lands, `update_proposal` fails, so the branch is ahead of the last head
    // this machine finished recording.
    mock.fail_update_proposal(first.number);
    write(&sub.domain_root.join("notes/h.md"), b"theta\n");
    let err = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            crystalline_remote::RemoteError::Api { status: 500, .. }
        ),
        "{err:?}"
    );
    let pushed = mock.branch_commit(&first.branch).unwrap();
    assert_ne!(pushed, head_before, "the branch really did move");
    let st = load_state(&sub.state_dir);
    assert_eq!(
        st.proposals[0].pending_head_commit.as_deref(),
        Some(pushed.as_str()),
        "the push was announced before it was made, so the record can name it"
    );

    // The retry is an ordinary update, not a divergence, and it leaves the
    // record settled again.
    mock.heal_update_proposal(first.number);
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert!(
        matches!(plan.action, PlannedAction::Update { number, .. } if number == first.number),
        "the preview reads our own half-finished push as ours: {:?}",
        plan.action
    );
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    match outcome {
        ProposeOutcome::Updated(r) => assert_eq!(r.number, first.number),
        other => panic!("expected Updated, got {other:?}"),
    }
    let st = load_state(&sub.state_dir);
    assert_eq!(
        st.proposals[0].head_commit.as_deref(),
        Some(mock.branch_commit(&first.branch).unwrap().as_str()),
        "the record caught up with the branch"
    );
    assert_eq!(
        st.proposals[0].pending_head_commit, None,
        "and nothing is left pending"
    );
}

// The heal is narrow: a head that matches neither the recorded one nor the
// announced one is still a reviewer's, and is still refused.

#[tokio::test]
async fn a_foreign_head_still_refuses_after_an_interrupted_update() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;

    mock.fail_update_proposal(first.number);
    write(&sub.domain_root.join("notes/i.md"), b"iota\n");
    let _ = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap_err();
    mock.heal_update_proposal(first.number);

    // A reviewer pushes on top of the interrupted push: the live head is now
    // neither the recorded head nor the announced one.
    let reviewer = mock.add_commit(commit_files(&[("MANIFEST.md", b"# amended")]), None);
    mock.set_branch(&first.branch, &reviewer);

    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert!(
        matches!(plan.action, PlannedAction::ProposalDiverged { number, .. } if number == first.number),
        "{:?}",
        plan.action
    );
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, ProposeOutcome::ProposalDiverged { number, .. } if number == first.number),
        "{outcome:?}"
    );
}

// The branch name carries 4 random hex chars after the timestamp, killing the
// same-second 422 on two rapid creates.

#[tokio::test]
async fn scenario_33_branch_name_ends_with_a_hex4_suffix() {
    let mock = MockProvider::new();
    let (_sub, report) = shared_once(&mock).await;
    let mut parts = report.branch.rsplit('-');
    let suffix = parts.next().unwrap();
    let timestamp = parts.next().unwrap();
    assert_eq!(suffix.len(), 4, "{}", report.branch);
    assert!(
        suffix.chars().all(|c| c.is_ascii_hexdigit()),
        "{}",
        report.branch
    );
    assert_eq!(timestamp.len(), 12, "{}", report.branch);
    assert!(
        timestamp.chars().all(|c| c.is_ascii_digit()),
        "{}",
        report.branch
    );
}

// NothingToShare leaves an open proposal exactly as it is.

#[tokio::test]
async fn scenario_34_nothing_to_share_leaves_the_open_proposal_untouched() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    let before = load_state(&sub.state_dir);
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    // Everything local is already on the open proposal's branch? No: the base
    // has not moved, so the same local edit is re-detected. Delete the edit
    // first to make the tree truly clean.
    drop(outcome);
    write(&sub.domain_root.join("notes/a.md"), b"alpha\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, ProposeOutcome::NothingToShare { .. }),
        "{outcome:?}"
    );
    let after = load_state(&sub.state_dir);
    assert_eq!(
        after.proposals.first().map(|p| p.number),
        Some(first.number)
    );
    assert_eq!(before.proposals[0].status, after.proposals[0].status);
}

// Scenario 35: the preview classifies without writing.

#[tokio::test]
async fn scenario_35_preview_reports_update_for_an_open_proposal_without_writing() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    write(&sub.domain_root.join("notes/h.md"), b"theta\n");
    let writes_before = mock.calls().iter().filter(|c| is_write_call(c)).count();

    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    match plan.action {
        PlannedAction::Update { number, ref url } => {
            assert_eq!(number, first.number);
            assert_eq!(url, &first.url);
        }
        other => panic!("expected Update, got {other:?}"),
    }
    assert_eq!(
        plan.changes.changes.len(),
        2,
        "the old edit and the new file"
    );
    assert!(!plan.effective_title.is_empty());

    let writes_after = mock.calls().iter().filter(|c| is_write_call(c)).count();
    assert_eq!(writes_after, writes_before, "a preview never writes");
    // And the record did not move.
    assert_eq!(load_state(&sub.state_dir).proposals[0].number, first.number);
}

#[tokio::test]
async fn scenario_35_preview_reports_create_nothing_and_diverged() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // Clean tree: nothing to share.
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(plan.action, PlannedAction::NothingToShare);

    // A local change with no open proposal: create, and the caller's title
    // wins over the generated one.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: Some("My title"),
            description: None,
            proposal: None,
            stacks_allowed: false,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(plan.action, PlannedAction::Create);
    assert_eq!(plan.effective_title, "My title");

    // Share it, amend the branch, preview again: diverged.
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("{other:?}"),
    };
    let amended = mock.add_commit(commit_files(&[("MANIFEST.md", b"# amended")]), None);
    mock.set_branch(&report.branch, &amended);
    write(&sub.domain_root.join("notes/i.md"), b"iota\n");
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert!(
        matches!(plan.action, PlannedAction::ProposalDiverged { number, .. } if number == report.number),
        "{:?}",
        plan.action
    );
}

#[tokio::test]
async fn scenario_35_preview_still_pulls_first() {
    // Freshness is part of previewing honestly: the pull's working-tree
    // writes DO happen.
    let mock = MockProvider::new();
    let c1 = mock.add_commit(commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    let (sub, _) = subscribe_at(&mock, &c1).await;
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/new.md", b"upstream\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let _ = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(read(&sub.domain_root.join("notes/new.md")), b"upstream\n");
}

// Scenario 35 (b): the two preview branches the first pass left untested -
// conflicts pending, and a declined-only record that reads as Create without
// the supersede cleanup a real share would perform.

#[tokio::test]
async fn scenario_35_preview_reports_conflicts_pending() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // A same-line conflict from a previous pull.
    write(&sub.domain_root.join("notes/a.md"), b"line one LOCAL\n");
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"line one UPSTREAM\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert_eq!(load_state(&sub.state_dir).conflicts.len(), 1);

    // An unrelated local change would otherwise be shareable; the outstanding
    // conflict alone decides the plan.
    write(&sub.domain_root.join("notes/new.md"), b"brand new\n");
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(plan.action, PlannedAction::ConflictsPending { count: 1 });
}

#[tokio::test]
async fn scenario_35_preview_of_a_declined_record_creates_without_cleanup() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.set_proposal_state(first.number, ProposalState::Declined);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1);
    assert_eq!(st.proposals[0].status, ProposalStatus::Declined);

    let writes_before = mock.calls().iter().filter(|c| is_write_call(c)).count();
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    // A real share would supersede the declined record; a preview only says
    // what would happen.
    assert_eq!(plan.action, PlannedAction::Create);
    let writes_after = mock.calls().iter().filter(|c| is_write_call(c)).count();
    assert_eq!(
        writes_after, writes_before,
        "a preview never cleans up: no delete_branch, no close_proposal"
    );
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals.len(), 1, "the declined record stays put");
    assert!(st.history.is_empty());
}

// Scenario 36: a pull fetches feedback for still-open proposals and caps it.

#[tokio::test]
async fn scenario_36_pull_fetches_and_caps_feedback_on_open_proposals() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    let items: Vec<FeedbackItem> = (0..60)
        .map(|i| FeedbackItem {
            author: "bob".to_string(),
            body: format!("comment {i}"),
            path: None,
            line: None,
            submitted_at: format!("2026-08-21T10:{:02}:00Z", i % 60),
            kind: FeedbackKind::Comment,
        })
        .collect();
    mock.set_feedback(
        first.number,
        Feedback {
            review_state: Some("changes_requested".to_string()),
            items,
        },
    );

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    let st = load_state(&sub.state_dir);
    let prop = &st.proposals[0];
    assert_eq!(prop.review_state.as_deref(), Some("changes_requested"));
    assert_eq!(prop.feedback.len(), 50, "capped at the 50 newest");
    // Newest by submitted_at survive: comment 59 down to comment 10.
    assert!(prop.feedback.iter().any(|f| f.body == "comment 59"));
    assert!(!prop.feedback.iter().any(|f| f.body == "comment 5"));
    assert!(prop.updated_at.is_some());
}

// Scenario 36 (b): a feedback failure is non-fatal and keeps the previous
// feedback.

#[tokio::test]
async fn scenario_36_feedback_failure_is_non_fatal_and_keeps_previous() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.set_feedback(
        first.number,
        Feedback {
            review_state: Some("commented".to_string()),
            items: vec![FeedbackItem {
                author: "ana".to_string(),
                body: "looks close".to_string(),
                path: None,
                line: None,
                submitted_at: "2026-08-21T09:00:00Z".to_string(),
                kind: FeedbackKind::Comment,
            }],
        },
    );
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    mock.fail_feedback(first.number);
    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect("a feedback failure never fails the pull");
    assert!(report.up_to_date);
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals[0].feedback.len(), 1, "previous feedback kept");
    assert_eq!(st.proposals[0].review_state.as_deref(), Some("commented"));
}

// Scenario 37: status consults the live open-proposal list.

#[tokio::test]
async fn scenario_37_status_flips_a_merged_elsewhere_proposal_without_consuming() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    // Merged on GitHub: gone from the open list, and the single GET says merged.
    mock.set_proposal_state(first.number, ProposalState::Merged);

    let report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert!(
        report.open_proposals.is_empty(),
        "the merged proposal left the open list"
    );
    let st = load_state(&sub.state_dir);
    let prop = st
        .proposals
        .iter()
        .find(|p| p.number == first.number)
        .expect("still in proposals: status never consumes");
    assert_eq!(prop.status, ProposalStatus::Merged);
    // Consumption stays a pull concern. Merging is what moved the branch
    // upstream in the first place, so let the mock forge reflect that (as
    // every other merge scenario does) and pull: the record lands in history.
    let branch_commit = mock.branch_commit(&first.branch).unwrap();
    mock.set_branch("main", &branch_commit);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    let st = load_state(&sub.state_dir);
    assert!(st.proposals.iter().all(|p| p.number != first.number));
    assert_eq!(st.history[0].number, first.number);
}

#[tokio::test]
async fn scenario_37_status_flags_an_amended_branch() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    let amended = mock.add_commit(commit_files(&[("MANIFEST.md", b"# amended")]), None);
    mock.set_branch(&first.branch, &amended);

    let report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(report.amended_upstream, vec![first.number]);
    assert_eq!(report.open_proposals.len(), 1, "still open, just amended");
    // Exactly one live list call answers both questions this status asks.
    assert_eq!(
        mock.calls()
            .iter()
            .filter(|c| *c == "list_open_proposals")
            .count(),
        1
    );
}

#[tokio::test]
async fn scenario_37_status_list_failure_degrades_to_local_state() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.fail_open_proposals();

    let report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .expect("a list failure never fails status");
    assert_eq!(report.open_proposals[0].number, first.number);
    assert!(report.amended_upstream.is_empty());
    let st = load_state(&sub.state_dir);
    assert_eq!(st.proposals[0].status, ProposalStatus::Open, "unchanged");
}

// The stack rules, as the 2026-08-27 spike found them on a live repository:
// bottom-to-top chains only, a closed member stays a member, a stacked
// proposal cannot be retargeted and a dissolve takes the stack away
// outright. This test drives the mock forge directly rather than an
// operation, because the mock is what every later stack scenario stands on.

/// Asserts `err` is an API failure carrying `status`, whose message contains
/// `needle` (empty to check the status alone).
fn assert_api(err: &crystalline_remote::RemoteError, status: u16, needle: &str) {
    match err {
        crystalline_remote::RemoteError::Api {
            status: got,
            message,
            ..
        } => {
            assert_eq!(*got, status, "{err:?}");
            assert!(
                message.contains(needle),
                "{message:?} does not carry {needle:?}"
            );
        }
        other => panic!("expected an Api {status}, got {other:?}"),
    }
}

/// Opens one layer through the ordinary create path: a commit on top of
/// `base_branch`'s head, a branch pointing at it and a proposal targeting
/// `base_branch`. Returns the new proposal's number.
async fn stacked_layer(mock: &MockProvider, branch: &str, base_branch: &str) -> u64 {
    let parent = mock
        .branch_commit(base_branch)
        .unwrap_or_else(|| panic!("no branch {base_branch}"));
    let path = format!("{branch}.md");
    let commit = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# team"), (path.as_str(), b"layer")]),
        Some(&parent),
    );
    mock.create_branch(&spec(), branch, &commit).await.unwrap();
    mock.create_proposal(
        &spec(),
        &ProposalRequest {
            title: format!("share {branch}"),
            body: "one layer".to_string(),
            branch: branch.to_string(),
            base_branch: base_branch.to_string(),
        },
    )
    .await
    .unwrap()
    .number
}

#[tokio::test]
async fn the_mock_forge_models_the_spiked_stack_rules() {
    let mock = MockProvider::new();
    // Before `enable_stacks` the mock is a forge without the preview: all
    // four verbs answer the way the trait defaults do.
    for err in [
        mock.list_stacks(&spec(), None).await.unwrap_err(),
        mock.create_stack(&spec(), &[1, 2]).await.unwrap_err(),
        mock.extend_stack(&spec(), 1, &[2]).await.unwrap_err(),
        mock.dissolve_stack(&spec(), 1).await.unwrap_err(),
    ] {
        assert!(
            matches!(err, crystalline_remote::RemoteError::StacksUnsupported),
            "{err:?}"
        );
    }
    mock.enable_stacks();

    let root = mock.add_commit(commit_files(&[("MANIFEST.md", b"# team")]), None);
    mock.set_branch("main", &root);
    let p1 = stacked_layer(&mock, "layer-a", "main").await;
    let p2 = stacked_layer(&mock, "layer-b", "layer-a").await;
    assert_eq!((p1, p2), (1, 2));

    // A chain runs bottom to top: reversed, the second member's base ref is
    // not the first member's head ref.
    let err = mock.create_stack(&spec(), &[p2, p1]).await.unwrap_err();
    assert_api(&err, 422, "must form a stack");

    let stack = mock.create_stack(&spec(), &[p1, p2]).await.unwrap();
    assert_eq!(
        stack.number, 3,
        "stack numbers come off the same counter as proposals"
    );
    assert!(stack.open);
    assert_eq!(
        stack.members.iter().map(|m| m.number).collect::<Vec<_>>(),
        vec![p1, p2]
    );
    assert_eq!(stack.members[0].state, "open");
    assert_eq!(
        stack.members[1].head_sha,
        mock.branch_commit("layer-b").unwrap(),
        "a member's head is read live off its branch"
    );

    // A member of a live stack cannot be retargeted: unstack first.
    let err = mock
        .update_proposal(&spec(), p2, None, None, Some("main"))
        .await
        .unwrap_err();
    assert_api(&err, 422, "part of a stack");

    // Extending appends on top of the current top member.
    let p3 = stacked_layer(&mock, "layer-c", "layer-b").await;
    let stack = mock
        .extend_stack(&spec(), stack.number, &[p3])
        .await
        .unwrap();
    assert_eq!(stack.members.len(), 3);
    assert_eq!(stack.members[2].number, p3);

    // A layer branched off trunk does not line up with that top.
    let stray = stacked_layer(&mock, "stray", "main").await;
    let err = mock
        .extend_stack(&spec(), stack.number, &[stray])
        .await
        .unwrap_err();
    assert_api(&err, 422, "must form a stack");

    // The conflict injector answers before any validation, and is spent per
    // call, so a caller's retry path can be driven without a real race.
    let p4 = stacked_layer(&mock, "layer-d", "layer-c").await;
    mock.fail_extend_stack_with_conflicts(1);
    let err = mock
        .extend_stack(&spec(), stack.number, &[p4])
        .await
        .unwrap_err();
    assert_api(&err, 409, "");
    let stack = mock
        .extend_stack(&spec(), stack.number, &[p4])
        .await
        .unwrap();
    assert_eq!(stack.members.len(), 4, "the second attempt went through");

    // Closing a member never touches the registry: it stays a member,
    // reported closed, and one open member keeps the stack open.
    mock.close_proposal(&spec(), p4).await.unwrap();
    let stack = mock.stack(stack.number).expect("the stack is still there");
    assert_eq!(stack.members.len(), 4);
    assert_eq!(stack.members[3].state, "closed");
    assert!(stack.open);

    // A closed top blocks the extend, even for a layer branched off it.
    let p5 = stacked_layer(&mock, "layer-e", "layer-d").await;
    let err = mock
        .extend_stack(&spec(), stack.number, &[p5])
        .await
        .unwrap_err();
    assert_api(&err, 422, "must form a stack");

    // Listing answers the whole registry, or one proposal's stack.
    assert_eq!(mock.list_stacks(&spec(), None).await.unwrap().len(), 1);
    assert_eq!(
        mock.list_stacks(&spec(), Some(p3)).await.unwrap()[0].number,
        stack.number
    );
    assert!(
        mock.list_stacks(&spec(), Some(stray))
            .await
            .unwrap()
            .is_empty()
    );

    // Dissolve takes the entry away outright, and the retarget the stack
    // refused a moment ago then goes through.
    mock.dissolve_stack(&spec(), stack.number).await.unwrap();
    assert!(mock.stack(stack.number).is_none());
    assert!(mock.stacks().is_empty());

    // Extending what is no longer in the registry is a 404, not a chain
    // complaint: there is no stack left to line a layer up against.
    let err = mock
        .extend_stack(&spec(), stack.number, &[p3])
        .await
        .unwrap_err();
    assert_api(&err, 404, "no stack");

    mock.update_proposal(&spec(), p2, None, None, Some("main"))
        .await
        .expect("unstack first, then retarget");

    // The hard create injector, and healing it again.
    mock.update_proposal(&spec(), p2, None, None, Some("layer-a"))
        .await
        .unwrap();
    mock.fail_create_stack();
    let err = mock.create_stack(&spec(), &[p1, p2]).await.unwrap_err();
    assert!(
        matches!(err, crystalline_remote::RemoteError::Api { .. }),
        "{err:?}"
    );
    mock.heal_create_stack();
    let again = mock.create_stack(&spec(), &[p1, p2]).await.unwrap();
    assert!(
        again.number > stack.number,
        "a fresh number off the shared counter"
    );

    // One open member keeps a stack open; with the last one closed the stack
    // itself reads shut, while the registry entry stays put.
    mock.close_proposal(&spec(), p1).await.unwrap();
    let half = mock.stack(again.number).expect("still registered");
    assert!(half.open, "p2 is still open, so the stack is");
    mock.close_proposal(&spec(), p2).await.unwrap();
    let shut = mock.stack(again.number).expect("still registered");
    assert_eq!(shut.members.len(), 2, "closing never unstacks a member");
    assert!(!shut.open, "no open member left, so the stack reads closed");

    // Every stack call is recorded, in the colon-separated shape the rest of
    // the lifecycle assertions read.
    let calls = mock.calls();
    assert!(
        calls.contains(&format!("create_stack:[{p1},{p2}]")),
        "{calls:?}"
    );
    assert!(
        calls.contains(&format!("extend_stack:{}:[{p3}]", stack.number)),
        "{calls:?}"
    );
    assert!(
        calls.contains(&format!("dissolve_stack:{}", stack.number)),
        "{calls:?}"
    );
    assert!(calls.contains(&"list_stacks".to_string()), "{calls:?}");
    assert!(calls.contains(&format!("list_stacks:{p3}")), "{calls:?}");
}

// The cached stacks probe: whether this origin's forge serves stacks at all is
// asked once per origin and remembered, and the `github.stacks` config gate
// short-circuits it before a single call leaves the machine.

#[tokio::test]
async fn the_probe_runs_once_and_caches_the_verdict() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // A forge without `enable_stacks`: the probe answers StacksUnsupported and
    // the share takes the ordinary living-proposal path.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, ProposeOutcome::Proposed(_)),
        "a forge without stacks still shares: {outcome:?}"
    );
    assert_eq!(
        load_state(&sub.state_dir).stacks_available,
        Some(false),
        "the verdict is cached in origin state"
    );
    assert_eq!(
        mock.calls().iter().filter(|c| *c == "list_stacks").count(),
        1,
        "exactly one probe: {:?}",
        mock.calls()
    );

    // A second share reads the cache instead of probing again.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        mock.calls().iter().filter(|c| *c == "list_stacks").count(),
        1,
        "still one probe after a second share: {:?}",
        mock.calls()
    );
}

#[tokio::test]
async fn config_off_never_probes() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");

    propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: false,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();

    assert!(
        !mock.calls().iter().any(|c| c.starts_with("list_stacks")),
        "github.stacks off never asks the forge: {:?}",
        mock.calls()
    );
    assert_eq!(
        load_state(&sub.state_dir).stacks_available,
        None,
        "the config gate leaves the cache untouched"
    );
}

// The stacked share: while a chain is open, every share opens a NEW proposal
// layered on top of it rather than rewriting the one below. These scenarios
// drive `propose` end to end against the stack-serving mock forge.

/// Shares with stacking allowed, the call every stacked scenario makes.
async fn stacked_share(mock: &MockProvider, sub: &Subscribed) -> ProposeOutcome {
    propose(
        mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect("a stacked share should succeed")
}

/// The report of a share that opened a proposal, or a panic naming what came
/// back instead.
fn proposed(outcome: ProposeOutcome) -> crystalline_remote::ops::ProposeReport {
    match outcome {
        ProposeOutcome::Proposed(report) => report,
        other => panic!("expected Proposed, got {other:?}"),
    }
}

/// Subscribes a single-file domain against a stack-serving forge and shares
/// one local edit, the bottom layer every stacked scenario builds on.
async fn stacked_bottom_layer(
    mock: &MockProvider,
) -> (Subscribed, crystalline_remote::ops::ProposeReport) {
    stacked_bottom_layer_with_manifest(mock, b"# Manifest").await
}

/// [`stacked_bottom_layer`] for a domain whose MANIFEST is `manifest`, so a
/// scenario that needs a declared policy can have one without moving every
/// other stack test onto it.
async fn stacked_bottom_layer_with_manifest(
    mock: &MockProvider,
    manifest: &[u8],
) -> (Subscribed, crystalline_remote::ops::ProposeReport) {
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", manifest), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(mock, &c1).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let report = proposed(stacked_share(mock, &sub).await);
    (sub, report)
}

#[tokio::test]
async fn a_second_share_stacks_a_new_proposal_on_the_open_one() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;

    // The bottom layer is an ordinary create: there was no chain to stack on.
    assert_eq!(first.stack_number, None);
    assert_eq!(first.stack_position, None);
    assert_eq!(load_state(&sub.state_dir).proposals.len(), 1);

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);

    assert_ne!(second.number, first.number, "a new proposal, not an update");
    let state = load_state(&sub.state_dir);
    let stack = state.stack_number.expect("the chain is linked");
    assert_eq!(second.stack_number, Some(stack));
    assert_eq!(second.stack_position, Some((2, 2)));
    assert_eq!(state.proposals.len(), 2);
    assert_eq!(
        state.stacks_available,
        Some(true),
        "the probe's verdict is cached"
    );

    // The new pull request targets the layer below it, and its commit has
    // exactly one parent: that layer's head, never a two-parent merge.
    let request = mock
        .proposal_request(second.number)
        .expect("the second layer was opened through the provider");
    assert_eq!(request.base_branch, first.branch);
    let top_head = mock.branch_commit(&first.branch).expect("the layer's head");
    let layer_head = mock.branch_commit(&second.branch).expect("the new head");
    assert_eq!(mock.commit_parents(&layer_head), Some(vec![top_head]));

    let calls = mock.calls();
    assert!(
        calls.contains(&format!(
            "create_stack:[{},{}]",
            first.number, second.number
        )),
        "{calls:?}"
    );
}

#[tokio::test]
async fn a_third_share_extends_the_stack() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    let stack = second.stack_number.expect("the chain is linked");

    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let third = proposed(stacked_share(&mock, &sub).await);

    assert_eq!(third.stack_number, Some(stack), "the same stack number");
    assert_eq!(third.stack_position, Some((3, 3)));
    let calls = mock.calls();
    assert!(
        calls.contains(&format!("extend_stack:{stack}:[{}]", third.number)),
        "{calls:?}"
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(state.proposals.len(), 3);
    assert_eq!(state.stack_number, Some(stack));
    assert!(!state.stack_link_pending);
}

#[tokio::test]
async fn a_failed_stack_link_degrades_and_heals_on_the_next_share() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    mock.fail_create_stack();
    let (sub, first) = stacked_bottom_layer(&mock).await;

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    // The pull request exists; only the linking call failed.
    assert_eq!(second.stack_number, None);
    assert_eq!(second.stack_position, Some((2, 2)));
    let state = load_state(&sub.state_dir);
    assert!(state.stack_link_pending, "the chain is degraded, not wrong");
    assert_eq!(state.stack_number, None);
    assert_eq!(state.proposals.len(), 2);

    mock.heal_create_stack();
    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let third = proposed(stacked_share(&mock, &sub).await);

    let delta = mock.calls().split_off(before);
    let retried = format!("create_stack:[{},{}]", first.number, second.number);
    let retry_at = delta
        .iter()
        .position(|c| *c == retried)
        .unwrap_or_else(|| panic!("no retried link in {delta:?}"));
    let stack = third.stack_number.expect("the retry linked the chain");
    let extend_at = delta
        .iter()
        .position(|c| *c == format!("extend_stack:{stack}:[{}]", third.number))
        .unwrap_or_else(|| panic!("no extend in {delta:?}"));
    assert!(
        retry_at < extend_at,
        "the owed link is settled before the new layer's own: {delta:?}"
    );
    let first_write = delta
        .iter()
        .position(|c| c.starts_with("create_blob") || c.starts_with("create_tree"))
        .unwrap_or_else(|| panic!("no share write in {delta:?}"));
    assert!(
        retry_at < first_write,
        "the retry comes before any new share work: {delta:?}"
    );

    let state = load_state(&sub.state_dir);
    assert!(!state.stack_link_pending, "the flag is cleared");
    assert_eq!(state.stack_number, Some(stack));
    assert_eq!(state.proposals.len(), 3);
}

#[tokio::test]
async fn divergence_on_the_top_layer_refuses_the_stacked_share() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);

    // A reviewer pushes onto the TOP layer's branch.
    let foreign = mock.add_commit(commit_files(&[("MANIFEST.md", b"# reviewer")]), None);
    mock.set_branch(&second.branch, &foreign);

    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();
    match outcome {
        ProposeOutcome::ProposalDiverged { number, branch, .. } => {
            assert_eq!(number, second.number, "the TOP layer, not the bottom");
            assert_ne!(number, first.number);
            assert_eq!(branch, second.branch);
        }
        other => panic!("expected ProposalDiverged, got {other:?}"),
    }
    assert_eq!(
        load_state(&sub.state_dir).proposals.len(),
        2,
        "nothing was stacked"
    );
}

#[tokio::test]
async fn preview_names_the_stack_action() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    let top_title = load_state(&sub.state_dir).proposals[0].title.clone();

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let before = mock.calls().len();
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(
        plan.action,
        PlannedAction::StackOnTop {
            top_number: first.number,
            top_title,
        }
    );
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "a preview writes nothing: {delta:?}"
    );
}

#[tokio::test]
async fn legacy_multi_open_state_keeps_the_living_proposal_flow() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // Two open records with no stack behind them: residue from before
    // stacking existed, which the living-proposal flow still owns.
    for number in [41u64, 42] {
        seed_proposal(&sub.state_dir, number, "notes/a.md", None);
        let branch = format!("crystalline/share-{number}");
        mock.register_proposal_branch(number, &branch);
        mock.set_branch(&branch, &c1);
        mock.set_proposal_state(number, ProposalState::Open);
    }
    let state = load_state(&sub.state_dir);
    assert_eq!(state.stack_number, None);
    assert!(!state.stack_link_pending);

    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let outcome = stacked_share(&mock, &sub).await;
    match outcome {
        ProposeOutcome::Updated(report) => {
            assert_eq!(report.number, 41, "the oldest layer, updated in place");
            assert_eq!(report.stack_number, None);
            assert_eq!(report.stack_position, None);
        }
        other => panic!("expected Updated, got {other:?}"),
    }
    // The capability probe still runs (it is a property of the origin), but
    // no stack is ever created, extended or dissolved over legacy residue.
    let calls = mock.calls();
    assert!(
        !calls.iter().any(|c| c.starts_with("create_stack")
            || c.starts_with("extend_stack")
            || c.starts_with("dissolve_stack")),
        "{calls:?}"
    );
    assert_eq!(load_state(&sub.state_dir).proposals.len(), 2);
}

#[tokio::test]
async fn a_failing_probe_falls_back_without_caching_a_verdict() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    mock.fail_list_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");

    let outcome = stacked_share(&mock, &sub).await;
    assert!(
        matches!(outcome, ProposeOutcome::Proposed(_)),
        "a broken probe never fails the share: {outcome:?}"
    );
    assert_eq!(
        load_state(&sub.state_dir).stacks_available,
        None,
        "a transport failure is not a verdict worth remembering"
    );

    // The next share asks again rather than trusting a cache it never wrote.
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    stacked_share(&mock, &sub).await;
    assert_eq!(
        mock.calls().iter().filter(|c| *c == "list_stacks").count(),
        2,
        "{:?}",
        mock.calls()
    );
}

// A layer records its delta against the chain tip - the trunk snapshot with
// every open layer's own files laid over it - not against the trunk. Without
// that, every layer re-proposes what the layers below it already carry, a
// share with nothing new opens an empty layer, and a delete of a file only a
// lower layer holds is invisible.

#[tokio::test]
async fn a_zero_delta_share_on_an_open_chain_is_nothing_to_share() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;

    // Nothing was touched since the layer went up: the working tree IS the
    // chain tip, so there is no second layer to open.
    let before = mock.calls().len();
    let outcome = stacked_share(&mock, &sub).await;
    assert!(
        matches!(outcome, ProposeOutcome::NothingToShare { .. }),
        "expected NothingToShare, got {outcome:?}"
    );
    assert_eq!(
        load_state(&sub.state_dir).proposals.len(),
        1,
        "no empty layer was opened"
    );
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| c.starts_with("create_stack")
            || c.starts_with("extend_stack")
            || c.starts_with("dissolve_stack")
            || c.starts_with("create_proposal")),
        "{delta:?}"
    );
}

#[tokio::test]
async fn a_layer_records_only_its_own_delta_against_the_tip() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);

    // The bottom layer's own change to notes/a.md is part of the tip now, so
    // it is not this layer's work and never appears in it.
    assert_eq!(second.added, vec!["notes/b.md".to_string()]);
    assert!(second.updated.is_empty(), "{:?}", second.updated);
    assert!(second.deleted.is_empty(), "{:?}", second.deleted);

    let state = load_state(&sub.state_dir);
    let files = &state.proposals[1].files;
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0].path, "notes/b.md");
    assert_eq!(files[0].change, ProposedChange::Added);
    assert_eq!(
        files[0].size,
        Some(b"beta\n".len() as u64),
        "the size travels with the record so the tip stamp is exact"
    );
}

#[tokio::test]
async fn a_layer_can_delete_a_file_the_layer_below_added() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // The bottom layer adds a file the trunk has never seen.
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let first = proposed(stacked_share(&mock, &sub).await);
    let first_head = mock.branch_commit(&first.branch).expect("the layer's head");
    assert!(
        mock.commit_tree(&first_head)
            .unwrap()
            .contains_key("notes/b.md")
    );

    // Retiring it again is a change against the tip, invisible against the
    // trunk: the trunk never carried the file at all.
    std::fs::remove_file(sub.domain_root.join("notes/b.md")).unwrap();
    let second = proposed(stacked_share(&mock, &sub).await);

    assert_eq!(second.deleted, vec!["notes/b.md".to_string()]);
    assert!(second.added.is_empty(), "{:?}", second.added);
    assert!(second.updated.is_empty(), "{:?}", second.updated);

    let state = load_state(&sub.state_dir);
    let files = &state.proposals[1].files;
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0].change, ProposedChange::Deleted);

    // The layer's own tree drops the file the layer below it added, so the
    // diff a reviewer reads is exactly that deletion.
    let second_head = mock.branch_commit(&second.branch).expect("the new head");
    assert!(
        !mock
            .commit_tree(&second_head)
            .unwrap()
            .contains_key("notes/b.md"),
        "the layer's tree still carries the retired file"
    );
    assert_eq!(mock.commit_parents(&second_head), Some(vec![first_head]));
}

#[tokio::test]
async fn preview_stacks_on_the_surviving_layer_when_the_top_ref_is_gone() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    let top_title = load_state(&sub.state_dir).proposals[0].title.clone();

    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let second = proposed(stacked_share(&mock, &sub).await);

    // The top layer's branch is gone: a real share settles that record and
    // stacks onto the layer below, so a preview has to say the same.
    mock.delete_branch(&spec(), &second.branch).await.unwrap();

    let before = mock.calls().len();
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(
        plan.action,
        PlannedAction::StackOnTop {
            top_number: first.number,
            top_title,
        }
    );
    // The settled layer's files leave the tip with it, so its content reads
    // as this share's work again - the same list a real share would carry.
    let mut paths: Vec<&str> = plan.changes.changes.iter().map(|c| c.path()).collect();
    paths.sort();
    assert_eq!(paths, vec!["notes/c.md"], "{paths:?}");
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "a preview writes nothing: {delta:?}"
    );
}

#[tokio::test]
async fn preview_of_a_diverged_top_still_measures_against_the_tip() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);

    // A reviewer moves the top layer's branch: the share would refuse, but
    // the change list it reports is still the chain's own delta, not the
    // whole chain re-read against the trunk.
    let foreign = mock.add_commit(commit_files(&[("MANIFEST.md", b"# reviewer")]), None);
    mock.set_branch(&second.branch, &foreign);

    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();

    assert!(
        matches!(plan.action, PlannedAction::ProposalDiverged { .. }),
        "{:?}",
        plan.action
    );
    let mut paths: Vec<&str> = plan.changes.changes.iter().map(|c| c.path()).collect();
    paths.sort();
    assert_eq!(
        paths,
        vec!["notes/c.md"],
        "the layers below already carry the rest: {paths:?}"
    );
}

// Amending a named layer: the share lands on that layer's own branch instead
// of opening a new one, and every layer above it is replayed onto the amended
// head so the chain heals itself.

/// Shares with an explicit layer to amend, the call every amend scenario
/// makes.
async fn amend_share(mock: &MockProvider, sub: &Subscribed, number: u64) -> ProposeOutcome {
    amend_share_as(mock, sub, number, None).await
}

/// The same amend, run as a named GitHub login: the acting identity a personal
/// share resolves, handed to ops as opaque metadata.
async fn amend_share_as(
    mock: &MockProvider,
    sub: &Subscribed,
    number: u64,
    author_login: Option<&str>,
) -> ProposeOutcome {
    propose(
        mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: Some(number),
            stacks_allowed: true,
            author_login,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect("an amend should succeed")
}

/// The report of a share that updated a proposal, or a panic naming what came
/// back instead.
fn updated(outcome: ProposeOutcome) -> crystalline_remote::ops::ProposeReport {
    match outcome {
        ProposeOutcome::Updated(report) => report,
        other => panic!("expected Updated, got {other:?}"),
    }
}

/// A three-layer chain over one subscribed domain: `notes/a.md` refined by the
/// bottom layer, `notes/b.md` added by the middle one and `notes/c.md` by the
/// top one. Returns the layers bottom first.
async fn stacked_three_layers(
    mock: &MockProvider,
) -> (Subscribed, Vec<crystalline_remote::ops::ProposeReport>) {
    let (sub, first) = stacked_bottom_layer(mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(mock, &sub).await);
    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let third = proposed(stacked_share(mock, &sub).await);
    (sub, vec![first, second, third])
}

#[tokio::test]
async fn amending_the_bottom_layer_cascades_force_replays_above() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let (first, second, third) = (&layers[0], &layers[1], &layers[2]);
    let old_bottom_head = mock.branch_commit(&first.branch).expect("the bottom head");
    // A mixed-author chain, the shape spec section 9 exists for: three layers
    // shared by three people, amended by a fourth.
    set_authors(
        &sub.state_dir,
        &[
            (first.number, "alice"),
            (second.number, "bob"),
            (third.number, "carol"),
        ],
    );

    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let before = mock.calls().len();
    let report = updated(amend_share_as(&mock, &sub, first.number, Some("dave")).await);
    assert_eq!(report.number, first.number, "the named layer, amended");
    assert_eq!(
        report.stack_position,
        Some((1, 3)),
        "the amended layer's own position"
    );

    let delta = mock.calls().split_off(before);
    let new_bottom = mock.branch_commit(&first.branch).expect("the new head");
    let new_middle = mock.branch_commit(&second.branch).expect("the new head");
    let new_top = mock.branch_commit(&third.branch).expect("the new head");

    // The amended layer moves fast-forward; every layer above it is re-based
    // and forced.
    assert!(
        delta.contains(&format!(
            "update_branch:{}:{new_bottom}:force=false",
            first.branch
        )),
        "{delta:?}"
    );
    assert!(
        delta.contains(&format!(
            "update_branch:{}:{new_middle}:force=true",
            second.branch
        )),
        "{delta:?}"
    );
    assert!(
        delta.contains(&format!(
            "update_branch:{}:{new_top}:force=true",
            third.branch
        )),
        "{delta:?}"
    );

    // The chain stays linear, every layer re-parented onto the one below it.
    assert_eq!(
        mock.commit_parents(&new_bottom),
        Some(vec![old_bottom_head])
    );
    assert_eq!(
        mock.commit_parents(&new_middle),
        Some(vec![new_bottom.clone()])
    );
    assert_eq!(
        mock.commit_parents(&new_top),
        Some(vec![new_middle.clone()])
    );

    // Trees are snapshots, so the top carries every layer's file - with the
    // amended content - while each layer's own tree carries only its own work.
    let bottom_tree = mock.commit_tree(&new_bottom).expect("the amended tree");
    assert_eq!(
        bottom_tree.get("notes/a.md").map(Vec::as_slice),
        Some(b"alpha v3\n".as_slice())
    );
    assert!(
        !bottom_tree.contains_key("notes/b.md") && !bottom_tree.contains_key("notes/c.md"),
        "the amended layer swallowed the layers above it: {:?}",
        bottom_tree.keys().collect::<Vec<_>>()
    );
    let top_tree = mock.commit_tree(&new_top).expect("the replayed tree");
    assert_eq!(
        top_tree.get("notes/a.md").map(Vec::as_slice),
        Some(b"alpha v3\n".as_slice())
    );
    assert_eq!(
        top_tree.get("notes/b.md").map(Vec::as_slice),
        Some(b"beta\n".as_slice())
    );
    assert_eq!(
        top_tree.get("notes/c.md").map(Vec::as_slice),
        Some(b"gamma\n".as_slice()),
        "a replayed layer's own content is untouched"
    );

    let state = load_state(&sub.state_dir);
    assert_eq!(state.proposals.len(), 3);
    for (record, head) in state
        .proposals
        .iter()
        .zip([&new_bottom, &new_middle, &new_top])
    {
        assert_eq!(record.status, ProposalStatus::Open);
        assert_eq!(record.head_commit.as_deref(), Some(head.as_str()));
        assert_eq!(
            record.pending_head_commit, None,
            "every layer's push finished"
        );
    }

    // The amender's token rewrote the bottom layer, and the layer stays with who
    // opened it, as the pull request does on the forge. The layers above were
    // replayed: a cascade moves a commit onto a new parent.
    let authors: Vec<Option<&str>> = state
        .proposals
        .iter()
        .map(|p| p.author_login.as_deref())
        .collect();
    assert_eq!(
        authors,
        vec![Some("alice"), Some("bob"), Some("carol")],
        "no layer changes its author"
    );

    // An amend changes no base ref, so the stack's membership holds and no
    // stack call is made at all.
    assert!(
        !delta.iter().any(|c| c.starts_with("create_stack")
            || c.starts_with("extend_stack")
            || c.starts_with("dissolve_stack")),
        "{delta:?}"
    );
}

#[tokio::test]
async fn amending_a_stacked_layer_never_writes_a_merge_commit() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let _second = proposed(stacked_share(&mock, &sub).await);

    // The trunk moves on under the open chain.
    let trunk = load_state(&sub.state_dir).base_commit;
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha\n"),
            ("notes/upstream.md", b"news\n"),
        ]),
        Some(&trunk),
    );
    mock.set_branch("main", &c2);

    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let report = updated(amend_share(&mock, &sub, first.number).await);
    assert_eq!(report.number, first.number);

    let state = load_state(&sub.state_dir);
    assert_eq!(state.base_commit, c2, "the amend pulled the trunk in first");
    let new_bottom = mock.branch_commit(&first.branch).expect("the new head");
    assert_eq!(
        mock.commit_parents(&new_bottom).map(|p| p.len()),
        Some(1),
        "a stacked layer is always a single-parent commit"
    );
    // The advanced trunk arrives through the tree the layer is built on, not
    // through a merge commit.
    let tree = mock.commit_tree(&new_bottom).expect("the amended tree");
    assert!(
        tree.contains_key("notes/upstream.md"),
        "{:?}",
        tree.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        tree.get("notes/a.md").map(Vec::as_slice),
        Some(b"alpha v3\n".as_slice())
    );
}

#[tokio::test]
async fn amend_refuses_a_number_that_is_not_an_open_layer() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);

    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let before = mock.calls().len();
    let err = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: Some(999),
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect_err("999 is not an open layer");
    match &err {
        crystalline_remote::RemoteError::Refused(message) => {
            assert!(message.contains("999"), "{message}");
            assert!(
                message.contains(&format!("#{} (layer 1)", first.number)),
                "{message}"
            );
            assert!(
                message.contains(&format!("#{} (layer 2)", second.number)),
                "{message}"
            );
        }
        other => panic!("expected a Refused error, got {other:?}"),
    }
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "a refused amend writes nothing: {delta:?}"
    );
}

#[tokio::test]
async fn amend_preview_counts_the_layers_above() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let middle = &layers[1];

    // A preview needs work to describe: an amend carrying nothing new is
    // NothingToShare, exactly as a stacking share is.
    write(&sub.domain_root.join("notes/b.md"), b"beta v2\n");
    let before = mock.calls().len();
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: Some(middle.number),
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(
        plan.action,
        PlannedAction::Amend {
            number: middle.number,
            url: middle.url.clone(),
            title: load_state(&sub.state_dir).proposals[1].title.clone(),
            layers_above: 1,
        }
    );
    let paths: Vec<&str> = plan.changes.changes.iter().map(|c| c.path()).collect();
    assert_eq!(paths, vec!["notes/b.md"], "{paths:?}");
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "a preview writes nothing: {delta:?}"
    );
}

#[tokio::test]
async fn a_deleted_file_replays_only_where_it_exists_below() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // The bottom layer adds a file the trunk never had; the layer above
    // retires it again.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    write(&sub.domain_root.join("notes/x.md"), b"ex\n");
    let first = proposed(stacked_share(&mock, &sub).await);
    std::fs::remove_file(sub.domain_root.join("notes/x.md")).unwrap();
    let second = proposed(stacked_share(&mock, &sub).await);

    // A retirement of a path nothing below ever carried, crafted by hand: the
    // replay has to drop it rather than write a deletion into the tree.
    {
        let mut state = load_state(&sub.state_dir);
        state.proposals[1].files.push(ProposedFile {
            path: "notes/ghost.md".to_string(),
            change: ProposedChange::Deleted,
            sha256: None,
            blob_sha: None,
            size: None,
        });
        state.save(&sub.state_dir).unwrap();
    }

    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let before = mock.calls().len();
    updated(amend_share(&mock, &sub, first.number).await);
    let delta = mock.calls().split_off(before);

    // Two trees: the amended layer's own and the one replay above it.
    let trees: Vec<&str> = delta
        .iter()
        .filter_map(|c| c.strip_prefix("create_tree:"))
        .collect();
    assert_eq!(trees.len(), 2, "{delta:?}");
    let writes = mock.tree_writes(trees[1]).expect("the replayed tree");
    assert!(
        writes
            .iter()
            .any(|(path, blob)| path == "notes/x.md" && blob.is_none()),
        "a retirement of a file the layer below still adds is replayed: {writes:?}"
    );
    assert!(
        !writes.iter().any(|(path, _)| path == "notes/ghost.md"),
        "a retirement of a path nothing below carries is dropped: {writes:?}"
    );

    // And it lands: the amended layer still adds the file, the layer above
    // still retires it.
    let bottom = mock.branch_commit(&first.branch).expect("the new head");
    let top = mock.branch_commit(&second.branch).expect("the new head");
    assert!(
        mock.commit_tree(&bottom)
            .expect("the amended tree")
            .contains_key("notes/x.md"),
        "the amended layer lost the file it adds"
    );
    assert!(
        !mock
            .commit_tree(&top)
            .expect("the replayed tree")
            .contains_key("notes/x.md")
    );
}

// A record written before blob shas were kept (pre-0.17.0) can still be
// amended: the file it no longer names a blob for is re-read from the working
// tree and uploaded again, unless a layer above owns that same path - there
// the working tree holds the layer above's content, and re-reading it would
// quietly put that content into this layer.
//
// Which of the two helpers below a test uses decides which path it drives,
// and the distinction is easy to lose: a record stripped of its size reads as
// this share's own fresh work and takes the ordinary create path, so only
// `forget_blob_shas_keeping_size` reaches the kept-entry re-read.

/// Strips the blob sha and size off every file the layer at `index` records,
/// leaving the record in the pre-0.17.0 shape. A version that old kept no
/// local copies of proposed files either, so those go too.
fn forget_blob_shas(state_dir: &Path, index: usize) {
    let mut state = load_state(state_dir);
    for file in state.proposals[index].files.iter_mut() {
        file.blob_sha = None;
        file.size = None;
    }
    state.save(state_dir).unwrap();
    forget_proposed_copies(state_dir);
}

/// Removes every local copy of a proposed file, the state a share made by a
/// version before 0.37.0 leaves behind.
fn forget_proposed_copies(state_dir: &Path) {
    match std::fs::remove_dir_all(state_dir.join("proposed")) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => panic!("removing the proposed copies: {e}"),
    }
}

/// The digests of the local copies of proposed files, sorted.
fn proposed_copies(state_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = match std::fs::read_dir(state_dir.join("proposed")) {
        Ok(entries) => entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("listing the proposed copies: {e}"),
    };
    names.sort();
    names
}

/// The sorted digests of `contents`, what [`proposed_copies`] lists for them.
fn digests(contents: &[&[u8]]) -> Vec<String> {
    let mut names: Vec<String> = contents.iter().map(|c| sha256_hex(c)).collect();
    names.sort();
    names
}

/// [`forget_blob_shas`] with the recorded size left alone, which is what it
/// takes to reach the kept-entry re-read at all.
///
/// A record that loses its size too stops matching the chain tip it is
/// measured against - the tip falls back to the trunk's size, and
/// `detect_local_changes` calls a size mismatch a change before it ever
/// hashes - so the path reads as this share's own FRESH work and the
/// kept-entry branch is never entered. Keeping the size is therefore not a
/// convenience here; it is the difference between testing the re-read and
/// testing the ordinary create.
fn forget_blob_shas_keeping_size(state_dir: &Path, index: usize) {
    let mut state = load_state(state_dir);
    for file in state.proposals[index].files.iter_mut() {
        file.blob_sha = None;
    }
    state.save(state_dir).unwrap();
}

#[tokio::test]
async fn amending_a_legacy_layer_re_uploads_what_its_record_lost() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    forget_blob_shas_keeping_size(&sub.state_dir, 0);

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let before = mock.calls().len();
    let report = updated(amend_share(&mock, &sub, first.number).await);
    assert_eq!(report.number, first.number);

    // The file the record could no longer name a blob for was re-read from
    // the working tree and sent again, inline. This is the kept-entry
    // branch, not the fresh-change one: notes/a.md still matches the stamp
    // its own layer records, so this share detects nothing there and the
    // text can only have come from the re-read.
    let delta = mock.calls().split_off(before);
    let tree = delta
        .iter()
        .find_map(|c| c.strip_prefix("create_tree:"))
        .unwrap_or_else(|| panic!("no tree write in {delta:?}"));
    let sent = mock.tree_writes(tree).unwrap();
    assert!(
        sent.iter().any(|(path, sha)| path.ends_with("notes/a.md")
            && sha.as_deref() == Some(git_blob_sha(b"alpha v2\n").as_str())),
        "{sent:?}"
    );

    // And the amend is an ordinary stacked one: one parent, no merge commit,
    // both files in the tree.
    let head = mock.branch_commit(&first.branch).expect("the new head");
    assert_eq!(mock.commit_parents(&head).map(|p| p.len()), Some(1));
    let tree = mock.commit_tree(&head).expect("the amended tree");
    assert_eq!(
        tree.get("notes/a.md").map(Vec::as_slice),
        Some(b"alpha v2\n".as_slice())
    );
    assert_eq!(
        tree.get("notes/b.md").map(Vec::as_slice),
        Some(b"beta\n".as_slice())
    );

    let state = load_state(&sub.state_dir);
    let kept = state.proposals[0]
        .files
        .iter()
        .find(|f| f.path == "notes/a.md")
        .expect("the layer still carries its own file");
    assert_eq!(
        kept.blob_sha.as_deref(),
        Some(git_blob_sha(b"alpha v2\n").as_str()),
        "the record adopted the blob sha of the text the re-read sent: {kept:?}"
    );
    assert_eq!(
        kept.size,
        Some(b"alpha v2\n".len() as u64),
        "and the size the rebuild pass wrote back: {kept:?}"
    );
}

#[tokio::test]
async fn a_legacy_layer_a_layer_above_overwrote_refuses_before_any_write() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;

    // The layer above refines the very file the bottom layer carries.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let _second = proposed(stacked_share(&mock, &sub).await);
    forget_blob_shas(&sub.state_dir, 0);

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let before = mock.calls().len();
    let err = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: Some(first.number),
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect_err("the working tree cannot speak for this layer's copy");
    match &err {
        // A refusal, not a State error: the caller asked for something this
        // chain cannot honor, and the message names the way out.
        crystalline_remote::RemoteError::Refused(message) => {
            assert!(
                message.contains(&format!("layer #{}", first.number)),
                "{message}"
            );
        }
        other => panic!("expected a Refused error, got {other:?}"),
    }
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "a refused amend writes nothing: {delta:?}"
    );
}

#[tokio::test]
async fn a_refusal_on_a_later_kept_entry_leaves_no_orphan_blob_behind() {
    // Two legacy entries: the first has everything it needs to be re-read and
    // uploaded, the second is owned by the layer above and refuses. Every
    // kept entry is judged before the first upload, so the refusal costs the
    // repository nothing - no blob for the first entry goes up and is then
    // stranded by the second entry's refusal.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha\n"),
            ("notes/z.md", b"zeta\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    write(&sub.domain_root.join("notes/z.md"), b"zeta v2\n");
    let first = proposed(stacked_share(&mock, &sub).await);

    // The layer above takes over one of the two paths, which is what makes
    // that entry unrebuildable from the working tree.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let _second = proposed(stacked_share(&mock, &sub).await);

    // Only the blob sha is dropped: an entry that also lost its size reads as
    // a fresh change again and never reaches the kept-entry path at all.
    // The record's file order decides which entry that path reaches first, and
    // the point here is a refusal on a LATER entry, so the owned path is
    // pinned to the end rather than left to detection order.
    let mut state = load_state(&sub.state_dir);
    for file in state.proposals[0].files.iter_mut() {
        file.blob_sha = None;
    }
    state.proposals[0]
        .files
        .sort_by_key(|f| f.path == "notes/a.md");
    state.save(&sub.state_dir).unwrap();
    assert_eq!(
        load_state(&sub.state_dir).proposals[0]
            .files
            .iter()
            .map(|f| f.path.clone())
            .collect::<Vec<_>>(),
        vec!["notes/z.md".to_string(), "notes/a.md".to_string()]
    );

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let before = mock.calls().len();
    let err = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: Some(first.number),
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect_err("the layer above owns notes/a.md");
    assert!(
        matches!(err, crystalline_remote::RemoteError::Refused(_)),
        "{err:?}"
    );

    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| c.starts_with("create_blob")),
        "notes/z.md's blob must not go up ahead of notes/a.md's refusal: {delta:?}"
    );
    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "a refused amend writes nothing: {delta:?}"
    );
}

#[tokio::test]
async fn amend_preview_reports_a_diverged_layer_rather_than_promising_an_amend() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let _second = proposed(stacked_share(&mock, &sub).await);

    // A reviewer pushes onto the layer the share would amend.
    let foreign = mock.add_commit(commit_files(&[("MANIFEST.md", b"# reviewer")]), None);
    mock.set_branch(&first.branch, &foreign);

    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: Some(first.number),
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .unwrap();

    match plan.action {
        PlannedAction::ProposalDiverged {
            number, ref branch, ..
        } => {
            assert_eq!(number, first.number, "the named layer, not the top");
            assert_eq!(*branch, first.branch);
        }
        ref other => panic!("expected ProposalDiverged, got {other:?}"),
    }
}

#[tokio::test]
async fn amend_preview_refuses_over_an_unreplayable_layer_above() {
    // The cascade an amend runs replays every layer above it, and a layer
    // whose record predates blob shas cannot be replayed. The share refuses
    // over that before its first write, so the preview refuses in the same
    // words rather than promising an Amend that would then be turned down.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    forget_blob_shas(&sub.state_dir, 1);

    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let options = || ShareOptions {
        as_proposal: None,
        title: None,
        description: None,
        proposal: Some(first.number),
        stacks_allowed: true,
        author_login: None,
        files: None,
        sharing: Sharing::Proposal,
        ..ShareOptions::default()
    };
    let err = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        options(),
    )
    .await
    .expect_err("the layer above cannot be replayed");
    match &err {
        crystalline_remote::RemoteError::Refused(message) => {
            assert!(
                message.contains(&format!("layer #{}", second.number)),
                "{message}"
            );
        }
        other => panic!("expected a Refused error, got {other:?}"),
    }

    // And the share raises the very same refusal, which is the point: the
    // preview's answer is the share's answer.
    let shared = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        options(),
    )
    .await
    .expect_err("the share refuses too");
    assert_eq!(format!("{shared}"), format!("{err}"));
}

// The stacked withdrawal: taking one layer out of an open chain closes its
// pull request, repairs the stack around the hole it leaves (dissolve, replay,
// retarget, recreate) and excises its content from every layer above it. The
// repair is interruption-safe: `repair_pending` marks it from the first
// forge-visible step, and the next withdraw or share finishes what a dying
// process left behind.

/// Withdraws with stacking allowed, the call every repair scenario makes.
async fn stacked_withdraw(
    mock: &MockProvider,
    sub: &Subscribed,
    number: Option<u64>,
    revert: bool,
) -> crystalline_remote::ops::WithdrawReport {
    withdraw(
        mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        number,
        revert,
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .expect("a stacked withdraw should succeed")
}

/// The numbers of the open layers in saved state, bottom first.
fn open_numbers(state_dir: &Path) -> Vec<u64> {
    load_state(state_dir)
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .map(|p| p.number)
        .collect()
}

/// The index of `call` in a recorded delta, or a panic naming the delta.
fn call_at(delta: &[String], call: &str) -> usize {
    delta
        .iter()
        .position(|c| c == call)
        .unwrap_or_else(|| panic!("no {call} in {delta:?}"))
}

#[tokio::test]
async fn withdrawing_the_top_layer_repairs_the_stack() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    let before = mock.calls().len();
    let report = stacked_withdraw(&mock, &sub, Some(layers[2].number), false).await;
    let delta = mock.calls().split_off(before);

    assert_eq!(report.number, layers[2].number);
    assert!(report.closed);
    let close_at = call_at(&delta, &format!("close_proposal:{}", layers[2].number));
    let dissolve_at = call_at(&delta, &format!("dissolve_stack:{old_stack}"));
    let create_at = call_at(
        &delta,
        &format!("create_stack:[{},{}]", layers[0].number, layers[1].number),
    );
    let delete_at = call_at(&delta, &format!("delete_branch:{}", layers[2].branch));
    assert!(close_at < dissolve_at, "{delta:?}");
    assert!(dissolve_at < create_at, "{delta:?}");
    assert!(
        create_at < delete_at,
        "the withdrawn branch goes last: {delta:?}"
    );

    let state = load_state(&sub.state_dir);
    let new_stack = state.stack_number.expect("the survivors are re-linked");
    assert_ne!(new_stack, old_stack, "a recreate allocates a fresh number");
    assert!(report.repaired);
    assert_eq!(report.restacked, Some(new_stack));
    assert!(!state.repair_pending);
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[0].number, layers[1].number]
    );
}

#[tokio::test]
async fn withdrawing_a_middle_layer_excises_its_content() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");
    let bottom_head = mock
        .branch_commit(&layers[0].branch)
        .expect("the bottom head");

    let before = mock.calls().len();
    let report = stacked_withdraw(&mock, &sub, Some(layers[1].number), false).await;
    let delta = mock.calls().split_off(before);
    assert!(report.repaired);

    // The top layer was replayed onto the layer below the hole, so its tree
    // carries the bottom layer's work and its own, and nothing of the layer
    // that left.
    let new_top = mock
        .branch_commit(&layers[2].branch)
        .expect("the replayed head");
    assert_eq!(mock.commit_parents(&new_top), Some(vec![bottom_head]));
    let tree = mock.commit_tree(&new_top).expect("the replayed tree");
    assert_eq!(
        tree.get("notes/a.md").map(Vec::as_slice),
        Some(b"alpha v2\n".as_slice())
    );
    assert_eq!(
        tree.get("notes/c.md").map(Vec::as_slice),
        Some(b"gamma\n".as_slice())
    );
    assert!(
        !tree.contains_key("notes/b.md"),
        "the withdrawn layer's file rode along: {:?}",
        tree.keys().collect::<Vec<_>>()
    );

    // The survivor above the hole now targets the branch below it, and the
    // retarget waits for the dissolve: a stacked proposal cannot be retargeted.
    let dissolve_at = call_at(&delta, &format!("dissolve_stack:{old_stack}"));
    let retarget_at = call_at(
        &delta,
        &format!(
            "update_proposal_base:{}:{}",
            layers[2].number, layers[0].branch
        ),
    );
    assert!(dissolve_at < retarget_at, "{delta:?}");
    assert!(
        delta.contains(&format!(
            "create_stack:[{},{}]",
            layers[0].number, layers[2].number
        )),
        "{delta:?}"
    );

    let state = load_state(&sub.state_dir);
    assert!(!state.repair_pending);
    assert_eq!(
        state
            .proposals
            .iter()
            .map(|p| p.number)
            .collect::<Vec<u64>>(),
        vec![layers[0].number, layers[2].number]
    );
}

#[tokio::test]
async fn withdrawing_the_bottom_layer_retargets_onto_the_trunk() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    let base = load_state(&sub.state_dir).base_commit;

    let before = mock.calls().len();
    let report = stacked_withdraw(&mock, &sub, Some(first.number), false).await;
    let delta = mock.calls().split_off(before);

    // The survivor is replayed straight onto the trunk and targets it too.
    let new_head = mock
        .branch_commit(&second.branch)
        .expect("the replayed head");
    assert_eq!(mock.commit_parents(&new_head), Some(vec![base]));
    assert!(
        delta.contains(&format!("update_proposal_base:{}:main", second.number)),
        "{delta:?}"
    );
    assert!(
        !delta.iter().any(|c| c.starts_with("create_stack")),
        "one survivor is no stack: {delta:?}"
    );

    let state = load_state(&sub.state_dir);
    assert_eq!(state.stack_number, None);
    assert_eq!(report.restacked, None);
    assert!(report.repaired);
    assert!(!state.repair_pending);
    assert_eq!(open_numbers(&sub.state_dir), vec![second.number]);
}

#[tokio::test]
async fn an_interrupted_repair_resumes_on_the_next_withdraw() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    // A withdrawal of the middle layer died right after the dissolve: the pull
    // request is closed and the stack is gone upstream, while local state
    // still records the layer as open and the repair as pending.
    Provider::close_proposal(&mock, &spec(), layers[1].number)
        .await
        .unwrap();
    Provider::dissolve_stack(&mock, &spec(), old_stack)
        .await
        .unwrap();
    let mut state = load_state(&sub.state_dir);
    state.repair_pending = true;
    state.save(&sub.state_dir).unwrap();

    let before = mock.calls().len();
    let report = stacked_withdraw(&mock, &sub, Some(layers[2].number), false).await;
    let delta = mock.calls().split_off(before);
    assert_eq!(report.number, layers[2].number);

    // The interrupted repair finished before the new withdrawal's own close.
    let retarget_at = call_at(
        &delta,
        &format!(
            "update_proposal_base:{}:{}",
            layers[2].number, layers[0].branch
        ),
    );
    let close_at = call_at(&delta, &format!("close_proposal:{}", layers[2].number));
    assert!(retarget_at < close_at, "{delta:?}");

    let state = load_state(&sub.state_dir);
    assert!(!state.repair_pending);
    assert_eq!(open_numbers(&sub.state_dir), vec![layers[0].number]);
    assert_eq!(state.stack_number, None);
    assert!(
        state.history.iter().any(|p| p.number == layers[1].number
            && matches!(
                p.status,
                ProposalStatus::Withdrawn | ProposalStatus::Declined
            )),
        "the layer the repair settled: {:?}",
        state.history
    );
}

/// A withdrawal whose repair fails after the status flip leaves the record in
/// the chain as Withdrawn with the repair pending, and its own queue call is
/// never reached. The repair the next operation finishes settles that record
/// to history, and it is what queues the branch, once: the share branch is
/// deleted on the forge whichever path settled it.
#[tokio::test]
async fn a_repair_finished_later_still_retires_the_withdrawn_branch_once() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;

    // The middle layer's withdrawal dies at the retarget of the layer above
    // it: the pull request is closed, the stack dissolved, the record flipped.
    mock.fail_update_proposal(layers[2].number);
    withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(layers[1].number),
        false,
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .expect_err("the retarget fails");
    let state = load_state(&sub.state_dir);
    assert!(state.repair_pending, "the repair is left pending");
    let middle = state
        .proposals
        .iter()
        .find(|p| p.number == layers[1].number)
        .expect("the withdrawn layer is still in the chain");
    assert_eq!(middle.status, ProposalStatus::Withdrawn);
    assert!(
        state.retire_queue.is_empty(),
        "the withdrawal never reached its own queue call: {:?}",
        state.retire_queue
    );

    // The next withdrawal finishes the repair first, then takes out the top.
    mock.heal_update_proposal(layers[2].number);
    stacked_withdraw(&mock, &sub, Some(layers[2].number), false).await;

    let deletes = |branch: &str| {
        mock.calls()
            .iter()
            .filter(|c| **c == format!("delete_branch:{branch}"))
            .count()
    };
    assert_eq!(
        deletes(&layers[1].branch),
        1,
        "the middle layer's branch is deleted, once: {:?}",
        mock.calls()
    );
    assert_eq!(deletes(&layers[2].branch), 1, "{:?}", mock.calls());
    let state = load_state(&sub.state_dir);
    assert!(!state.repair_pending);
    assert!(
        state.retire_queue.is_empty(),
        "nothing is left queued: {:?}",
        state.retire_queue
    );
    assert!(
        state
            .history
            .iter()
            .any(|p| p.number == layers[1].number && p.status == ProposalStatus::Withdrawn),
        "{:?}",
        state.history
    );
}

/// The other write arm of a revert - the one that restores from a layer below
/// rather than from the trunk - is protected the same way.
///
/// A path only a lower layer ever carried is not in the base snapshot, so a
/// trunk-only detection cannot say where it lives on disk and the recorded
/// spelling comes back unchanged. On a case-sensitive filesystem the arm then
/// writes the lower layer's blob beside the re-cased file. Resolving against
/// the trunk with the layers below laid over it is what reaches this arm.
///
/// Passes either way on a case-insensitive filesystem; demonstrated on a
/// case-sensitive APFS image.
#[tokio::test]
async fn a_stacked_revert_writes_no_duplicate_at_a_recased_lower_layer_path() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;

    // A path the trunk never carried: added by the middle layer, retired by
    // the top one, so its pre-share content lives only in the middle layer's
    // recorded blob.
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let _second = proposed(stacked_share(&mock, &sub).await);
    std::fs::remove_file(sub.domain_root.join("notes/b.md")).unwrap();
    let third = proposed(stacked_share(&mock, &sub).await);

    // It comes back under the other spelling of the same name.
    write(&sub.domain_root.join("notes/B.md"), b"back, renamed\n");

    let report = stacked_withdraw(&mock, &sub, Some(third.number), true).await;
    assert_eq!(
        report.skipped_diverged,
        vec!["notes/b.md".to_string()],
        "the file is there under the other spelling, so it is newer work"
    );
    assert!(
        report.restored.is_empty(),
        "nothing was put back over it: {:?}",
        report.restored
    );
    let names: Vec<String> = std::fs::read_dir(sub.domain_root.join("notes"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.eq_ignore_ascii_case("b.md"))
        .collect();
    assert_eq!(
        names,
        vec!["B.md".to_string()],
        "exactly one copy of the engram, at the spelling on disk"
    );
    assert_eq!(
        read(&sub.domain_root.join("notes/B.md")),
        b"back, renamed\n"
    );
}

#[tokio::test]
async fn stacked_withdraw_with_no_number_takes_the_top() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);

    let before = mock.calls().len();
    let report = stacked_withdraw(&mock, &sub, None, false).await;
    let delta = mock.calls().split_off(before);

    assert_eq!(
        report.number, second.number,
        "the top layer, not the bottom"
    );
    assert!(delta.contains(&format!("close_proposal:{}", second.number)));
    assert!(
        !delta.contains(&format!("close_proposal:{}", first.number)),
        "{delta:?}"
    );
    assert_eq!(open_numbers(&sub.state_dir), vec![first.number]);
}

#[tokio::test]
async fn withdraw_revert_still_only_touches_the_withdrawn_layers_files() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);

    let report = stacked_withdraw(&mock, &sub, Some(second.number), true).await;

    assert_eq!(report.deleted, vec!["notes/b.md".to_string()]);
    assert!(report.restored.is_empty(), "{:?}", report.restored);
    assert!(
        !sub.domain_root.join("notes/b.md").exists(),
        "the withdrawn layer's own file is gone"
    );
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"alpha v2\n",
        "the layer below keeps its work"
    );
}

#[tokio::test]
async fn a_settled_top_layer_leaves_no_wedged_stack() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    // A reviewer closes the top layer and deletes its branch. The share below
    // settles that record, and the stack it leaves behind holds a closed
    // member, which the forge refuses to extend forever.
    Provider::delete_branch(&mock, &spec(), &second.branch)
        .await
        .unwrap();
    mock.set_proposal_state(second.number, ProposalState::Declined);

    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let third = proposed(stacked_share(&mock, &sub).await);
    let delta = mock.calls().split_off(before);

    assert!(
        delta.contains(&format!("dissolve_stack:{old_stack}")),
        "the wedged stack is dissolved: {delta:?}"
    );
    assert!(
        delta.contains(&format!("create_stack:[{},{}]", first.number, third.number)),
        "{delta:?}"
    );
    let state = load_state(&sub.state_dir);
    assert!(!state.stack_link_pending, "no owed link is left behind");
    assert!(!state.repair_pending);
    let stack = state.stack_number.expect("the healed chain is linked");
    assert_ne!(stack, old_stack);
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![first.number, third.number]
    );
}

#[tokio::test]
async fn an_owed_stack_link_extends_the_stack_that_already_exists() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    // A repair got as far as recreating the stack over the two bottom layers
    // and then died: the top layer's membership is still owed.
    Provider::dissolve_stack(&mock, &spec(), old_stack)
        .await
        .unwrap();
    let recreated = Provider::create_stack(&mock, &spec(), &[layers[0].number, layers[1].number])
        .await
        .unwrap();
    let mut state = load_state(&sub.state_dir);
    state.stack_number = Some(recreated.number);
    state.stack_link_pending = true;
    state.save(&sub.state_dir).unwrap();

    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let _fourth = proposed(stacked_share(&mock, &sub).await);
    let delta = mock.calls().split_off(before);

    assert!(
        delta.contains(&format!(
            "extend_stack:{}:[{}]",
            recreated.number, layers[2].number
        )),
        "the owed member is added to the existing stack: {delta:?}"
    );
    let state = load_state(&sub.state_dir);
    assert!(!state.stack_link_pending);
    assert_eq!(state.stack_number, Some(recreated.number));
}

/// A two-layer chain whose bottom layer adds a file the trunk never carried
/// and whose top layer retires it again, the shape a revert can only undo from
/// the lower layer's recorded blob.
async fn chain_retiring_a_lower_file(
    mock: &MockProvider,
) -> (Subscribed, Vec<crystalline_remote::ops::ProposeReport>) {
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(mock, &c1).await;
    write(&sub.domain_root.join("notes/new.md"), b"fresh\n");
    let first = proposed(stacked_share(mock, &sub).await);
    std::fs::remove_file(sub.domain_root.join("notes/new.md")).unwrap();
    let second = proposed(stacked_share(mock, &sub).await);
    (sub, vec![first, second])
}

#[tokio::test]
async fn a_revert_restores_a_file_only_the_layer_below_ever_carried() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = chain_retiring_a_lower_file(&mock).await;

    let report = stacked_withdraw(&mock, &sub, Some(layers[1].number), true).await;

    assert_eq!(report.restored, vec!["notes/new.md".to_string()]);
    assert!(
        report.skipped_reverts.is_empty(),
        "{:?}",
        report.skipped_reverts
    );
    assert_eq!(
        read(&sub.domain_root.join("notes/new.md")),
        b"fresh\n",
        "restored from the lower layer's recorded blob"
    );
}

#[tokio::test]
async fn a_revert_skips_a_file_no_recorded_blob_can_restore() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = chain_retiring_a_lower_file(&mock).await;
    // The lower layer's record predates blob shas, so there is nothing left to
    // fetch the retired file's content from.
    forget_blob_shas(&sub.state_dir, 0);

    let report = stacked_withdraw(&mock, &sub, Some(layers[1].number), true).await;

    assert_eq!(report.skipped_reverts, vec!["notes/new.md".to_string()]);
    assert!(report.restored.is_empty(), "{:?}", report.restored);
    assert!(
        !sub.domain_root.join("notes/new.md").exists(),
        "nothing was invented for the file"
    );
}

#[tokio::test]
async fn a_repaired_chain_is_not_repaired_again_on_the_next_share() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    stacked_withdraw(&mock, &sub, Some(layers[1].number), false).await;
    let stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the survivors were re-linked");

    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let fourth = proposed(stacked_share(&mock, &sub).await);
    let delta = mock.calls().split_off(before);

    assert!(
        !delta.iter().any(|c| c.starts_with("dissolve_stack")),
        "a healthy chain is left alone: {delta:?}"
    );
    assert!(
        delta.contains(&format!("extend_stack:{stack}:[{}]", fourth.number)),
        "{delta:?}"
    );
    assert_eq!(fourth.stack_number, Some(stack));
}

#[tokio::test]
async fn a_merged_layer_mid_chain_refuses_the_repair_until_it_is_pulled() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;

    // A status poll flips the middle layer to Merged without advancing the
    // base commit: its content is on the trunk, and nothing local knows it
    // yet. Replaying the top onto the bottom here would rebuild it without
    // the merged files, which reads as a deletion on the forge.
    let mut state = load_state(&sub.state_dir);
    state.proposals[1].status = ProposalStatus::Merged;
    state.save(&sub.state_dir).unwrap();

    let before = mock.calls().len();
    let err = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(layers[2].number),
        false,
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .expect_err("a chain with a merged layer cannot be repaired yet");
    let delta = mock.calls().split_off(before);

    match err {
        crystalline_remote::RemoteError::Refused(message) => {
            assert!(
                message.contains(&format!("#{}", layers[1].number)),
                "the refusal names the merged layer: {message}"
            );
            assert!(
                message.contains("pull"),
                "the refusal names the way out: {message}"
            );
        }
        other => panic!("expected a Refused error, got {other:?}"),
    }
    assert!(
        !delta.iter().any(|c| is_write_call(c)
            || c.starts_with("dissolve_stack")
            || c.starts_with("create_stack")),
        "a refused withdrawal writes nothing: {delta:?}"
    );
    let state = load_state(&sub.state_dir);
    assert!(!state.repair_pending);
    assert_eq!(state.proposals.len(), 3, "the chain is left as it stands");
}

#[tokio::test]
async fn a_declined_bottom_layer_heals_the_chain_on_the_next_share() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");
    let trunk = load_state(&sub.state_dir).base_commit;

    // A reviewer closes the BOTTOM layer. Everything above it now sits on a
    // branch that is going nowhere, and the stack holds a closed member.
    mock.set_proposal_state(layers[0].number, ProposalState::Declined);

    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let fourth = proposed(stacked_share(&mock, &sub).await);
    let delta = mock.calls().split_off(before);

    // The survivors were replayed onto the trunk, so the closed layer's own
    // work is excised from every tree above it.
    let new_middle = mock
        .branch_commit(&layers[1].branch)
        .expect("the replayed head");
    assert_eq!(mock.commit_parents(&new_middle), Some(vec![trunk]));
    let tree = mock.commit_tree(&new_middle).expect("the replayed tree");
    assert_eq!(
        tree.get("notes/a.md").map(Vec::as_slice),
        Some(b"alpha\n".as_slice()),
        "the declined layer's refinement is gone"
    );
    assert_eq!(
        tree.get("notes/b.md").map(Vec::as_slice),
        Some(b"beta\n".as_slice())
    );

    assert!(
        delta.contains(&format!("dissolve_stack:{old_stack}")),
        "{delta:?}"
    );
    assert!(
        delta.contains(&format!("update_proposal_base:{}:main", layers[1].number)),
        "the new bottom targets the trunk: {delta:?}"
    );
    assert!(
        delta.contains(&format!(
            "create_stack:[{},{}]",
            layers[1].number, layers[2].number
        )),
        "{delta:?}"
    );

    let state = load_state(&sub.state_dir);
    assert!(!state.repair_pending);
    assert!(!state.stack_link_pending);
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[1].number, layers[2].number, fourth.number]
    );
    assert!(
        state.history.iter().any(|p| p.number == layers[0].number),
        "the closed layer left the chain: {:?}",
        state.history
    );
}

#[tokio::test]
async fn a_repair_settles_a_declined_layer_the_way_it_settles_a_withdrawn_one() {
    // A share supersedes a declined proposal on its way past it, but a
    // withdrawal never goes through that step: the repair is what closes the
    // chain around both holes, so it moves both records to history rather than
    // leaving the declined one behind for the next repair to walk again.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;

    // A reviewer closes the middle layer, and this machine withdraws the
    // bottom one: two holes at once, of two different kinds.
    mock.set_proposal_state(layers[1].number, ProposalState::Declined);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert_eq!(load_state(&sub.state_dir).proposals.len(), 3);

    stacked_withdraw(&mock, &sub, Some(layers[0].number), false).await;

    let state = load_state(&sub.state_dir);
    assert_eq!(open_numbers(&sub.state_dir), vec![layers[2].number]);
    assert!(
        state
            .proposals
            .iter()
            .all(|p| p.status == ProposalStatus::Open),
        "the repair left no settled record in the chain: {:?}",
        state.proposals
    );
    let declined = state
        .history
        .iter()
        .find(|p| p.number == layers[1].number)
        .expect("the declined layer went to history");
    assert_eq!(
        declined.status,
        ProposalStatus::Declined,
        "it keeps the status it settled with"
    );
    let withdrawn = state
        .history
        .iter()
        .find(|p| p.number == layers[0].number)
        .expect("the withdrawn layer went to history");
    assert_eq!(withdrawn.status, ProposalStatus::Withdrawn);
}

#[tokio::test]
async fn legacy_multi_open_withdraw_still_names_its_candidates() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // Two open records with no stack behind them: residue from before
    // stacking, where naming the top would mean something this machine
    // cannot deliver.
    for number in [41u64, 42] {
        seed_proposal(&sub.state_dir, number, "notes/a.md", None);
        let branch = format!("crystalline/share-{number}");
        mock.register_proposal_branch(number, &branch);
        mock.set_branch(&branch, &c1);
        mock.set_proposal_state(number, ProposalState::Open);
    }

    let err = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .expect_err("a legacy multi-open state has no default target");
    match err {
        crystalline_remote::RemoteError::NoWithdrawTarget { open, declined } => {
            assert_eq!(open, vec![41, 42]);
            assert!(declined.is_empty(), "{declined:?}");
        }
        other => panic!("expected NoWithdrawTarget, got {other:?}"),
    }
}

#[tokio::test]
async fn withdraw_settles_an_owed_stack_link_before_closing() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    mock.fail_create_stack();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    assert!(
        load_state(&sub.state_dir).stack_link_pending,
        "the chain is degraded to begin with"
    );

    mock.heal_create_stack();
    let before = mock.calls().len();
    stacked_withdraw(&mock, &sub, Some(second.number), false).await;
    let delta = mock.calls().split_off(before);

    let link_at = call_at(
        &delta,
        &format!("create_stack:[{},{}]", first.number, second.number),
    );
    let close_at = call_at(&delta, &format!("close_proposal:{}", second.number));
    assert!(
        link_at < close_at,
        "the owed link is settled before the withdrawal's own work: {delta:?}"
    );
    let state = load_state(&sub.state_dir);
    assert!(!state.stack_link_pending, "the debt is cleared");
    assert_eq!(state.stack_number, None, "one survivor is no chain");
    assert_eq!(open_numbers(&sub.state_dir), vec![first.number]);
}

// A merge upstream is the one event that moves a whole chain without anyone
// asking this machine: GitHub rebases every layer above the merged one onto
// the new trunk. These scenarios drive the pull that adopts that rebase, the
// amendment it must NOT swallow, and the four stack fields a status carries.

/// A status against the stack-serving mock: online, with stacking allowed.
async fn stacked_status(mock: &MockProvider, sub: &Subscribed) -> OriginStatusReport {
    status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(mock),
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .expect("a status should succeed")
}

/// Marks `layer` merged on the mock forge, moves the trunk onto a commit
/// carrying its file and returns the new trunk commit: the shape GitHub leaves
/// behind when it merges the bottom of a two-layer chain.
async fn merge_the_bottom(mock: &MockProvider, sub: &Subscribed, number: u64) -> String {
    let trunk = load_state(&sub.state_dir).base_commit;
    mock.set_proposal_state(number, ProposalState::Merged);
    let merged = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha v2\n"),
        ]),
        Some(&trunk),
    );
    mock.set_branch("main", &merged);
    merged
}

#[tokio::test]
async fn merging_the_bottom_adopts_githubs_rebase_of_the_layer_above() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    let old_top = mock.branch_commit(&second.branch).expect("the top head");

    // The forge merges the bottom layer and rebases the one above onto the new
    // trunk: a fresh commit with the very same tree and a new parent.
    let merged = merge_the_bottom(&mock, &sub, first.number).await;
    let same_tree = mock.commit_tree(&old_top).expect("the top layer's tree");
    let rebased = mock.add_commit(same_tree, Some(&merged));
    mock.set_branch(&second.branch, &rebased);

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    let state = load_state(&sub.state_dir);
    assert!(
        state.history.iter().any(|p| p.number == first.number),
        "the merged layer was consumed: {:?}",
        state.history
    );
    let top = state
        .proposals
        .iter()
        .find(|p| p.number == second.number)
        .expect("the layer above is still open");
    assert_eq!(
        top.head_commit.as_deref(),
        Some(rebased.as_str()),
        "the rebase was adopted rather than read as an amendment"
    );
    assert_eq!(
        top.base_commit.as_deref(),
        Some(merged.as_str()),
        "the survivor stands on the new trunk"
    );

    let report = stacked_status(&mock, &sub).await;
    assert!(
        report.amended_upstream.is_empty(),
        "nobody amended anything: {report:?}"
    );
}

#[tokio::test]
async fn a_real_amendment_during_rebase_is_still_flagged() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    let old_top = mock.branch_commit(&second.branch).expect("the top head");

    // Same shape, except the new head also changes the layer's OWN file: that
    // is a reviewer's amendment riding along, not a rebase.
    let merged = merge_the_bottom(&mock, &sub, first.number).await;
    let mut tree = mock.commit_tree(&old_top).expect("the top layer's tree");
    tree.insert("notes/b.md".to_string(), b"beta, reviewed\n".to_vec());
    let amended = mock.add_commit(tree, Some(&merged));
    mock.set_branch(&second.branch, &amended);

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    let state = load_state(&sub.state_dir);
    let top = state
        .proposals
        .iter()
        .find(|p| p.number == second.number)
        .expect("the layer above is still open");
    assert_eq!(
        top.head_commit.as_deref(),
        Some(old_top.as_str()),
        "a head that touches the layer's own file is never adopted"
    );

    let report = stacked_status(&mock, &sub).await;
    assert_eq!(report.amended_upstream, vec![second.number]);
}

#[tokio::test]
async fn a_rebase_that_moves_only_unowned_files_is_still_adopted() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    let old_top = mock.branch_commit(&second.branch).expect("the top head");

    // The reviewer merged the bottom layer with a wording change of their own,
    // so the rebase really does move the top layer's tree - in the BOTTOM
    // layer's file, which the top layer does not own. Adoption turns on whose
    // files moved, never on whether anything moved at all.
    let trunk = load_state(&sub.state_dir).base_commit;
    mock.set_proposal_state(first.number, ProposalState::Merged);
    let merged = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha v3\n"),
        ]),
        Some(&trunk),
    );
    mock.set_branch("main", &merged);
    let mut tree = mock.commit_tree(&old_top).expect("the top layer's tree");
    tree.insert("notes/a.md".to_string(), b"alpha v3\n".to_vec());
    let rebased = mock.add_commit(tree, Some(&merged));
    mock.set_branch(&second.branch, &rebased);

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    let moved = Provider::compare(&mock, &spec(), &old_top, &rebased)
        .await
        .unwrap();
    assert_eq!(
        moved
            .files
            .iter()
            .map(|c| c.path.as_str())
            .collect::<Vec<&str>>(),
        vec!["notes/a.md"],
        "the two heads really do differ, in a file the top layer never touched"
    );

    let state = load_state(&sub.state_dir);
    let top = state
        .proposals
        .iter()
        .find(|p| p.number == second.number)
        .expect("the layer above is still open");
    assert_eq!(
        top.head_commit.as_deref(),
        Some(rebased.as_str()),
        "a non-empty diff over unowned paths is still a rebase"
    );

    let report = stacked_status(&mock, &sub).await;
    assert!(
        report.amended_upstream.is_empty(),
        "nobody amended anything: {report:?}"
    );
}

#[tokio::test]
async fn a_reviewer_decline_mid_chain_reads_as_wedged() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    // A reviewer closes the MIDDLE layer: the top is stacked on a branch that
    // is going nowhere, which is what wedged names.
    mock.set_proposal_state(layers[1].number, ProposalState::Declined);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    let report = stacked_status(&mock, &sub).await;
    assert_eq!(report.stack_wedged, vec![layers[1].number]);
    assert_eq!(report.stack_number, Some(old_stack));
    assert!(!report.repair_pending);
    assert!(!report.stack_link_pending);
    assert_eq!(report.declined_proposals.len(), 1);
    assert_eq!(report.open_proposals.len(), 2);

    // The next share repairs the chain before it stacks anything onto it.
    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let fourth = proposed(stacked_share(&mock, &sub).await);
    let delta = mock.calls().split_off(before);

    let dissolve_at = call_at(&delta, &format!("dissolve_stack:{old_stack}"));
    let retarget_at = call_at(
        &delta,
        &format!(
            "update_proposal_base:{}:{}",
            layers[2].number, layers[0].branch
        ),
    );
    let branch_at = delta
        .iter()
        .position(|c| c.starts_with(&format!("create_branch:{}:", fourth.branch)))
        .unwrap_or_else(|| panic!("no branch for the new layer in {delta:?}"));
    assert!(dissolve_at < retarget_at, "{delta:?}");
    assert!(
        dissolve_at < branch_at,
        "the repair runs before the new layer is built: {delta:?}"
    );

    let healed = stacked_status(&mock, &sub).await;
    assert!(healed.stack_wedged.is_empty(), "{healed:?}");
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[0].number, layers[2].number, fourth.number]
    );
    assert!(
        load_state(&sub.state_dir)
            .history
            .iter()
            .any(|p| p.number == layers[1].number),
        "the declined layer left the chain"
    );
}

#[tokio::test]
async fn status_reports_link_pending_and_heals_it_with_a_probe() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    mock.fail_create_stack();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    assert!(
        load_state(&sub.state_dir).stack_link_pending,
        "the chain is degraded to begin with"
    );

    // Offline the debt can only be reported, never settled.
    let offline = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert!(offline.stack_link_pending);
    assert_eq!(offline.stack_number, None);

    mock.heal_create_stack();
    let report = stacked_status(&mock, &sub).await;
    assert!(
        !report.stack_link_pending,
        "the probe settled the owed link: {report:?}"
    );
    let stack = report.stack_number.expect("the chain is linked now");
    assert!(
        mock.calls().contains(&format!(
            "create_stack:[{},{}]",
            first.number, second.number
        )),
        "{:?}",
        mock.calls()
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(state.stack_number, Some(stack));
    assert!(!state.stack_link_pending);
}

/// The daemon's status reads the saved state alone. It says what an offline
/// status says, but for the two fields only a walk can fill.
#[tokio::test]
async fn the_state_report_equals_the_offline_status_but_for_the_walk() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let mut state = load_state(&sub.state_dir);
    state.proposals.pop();
    state.proposals[0].status = ProposalStatus::Declined;
    state.conflicts.push(Conflict {
        id: new_conflict_id(),
        path: "notes/a.md".to_string(),
        kind: ConflictKind::EditEdit,
        base_commit: state.base_commit.clone(),
        upstream_commit: state.base_commit.clone(),
        detected_at: crystalline_core::time::now(),
    });
    state.save(&sub.state_dir).unwrap();
    write(
        &sub.domain_root.join("big.bin"),
        &vec![0; crystalline_remote::changes::MAX_SHARED_FILE_BYTES as usize + 1],
    );

    let mut offline = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert!(offline.local_changes > 0, "{offline:?}");
    assert_eq!(offline.skipped_large.len(), 1, "{offline:?}");
    offline.local_changes = 0;
    offline.skipped_large.clear();

    let report = status_of_state(&sub.state_dir).unwrap();
    assert_eq!(report, offline);
    assert_eq!(report.open_proposals[0].number, layers[1].number);
    assert_eq!(report.declined_proposals[0].number, layers[0].number);
    assert_eq!(report.stack_wedged, [layers[0].number]);
    assert_eq!(report.conflicts.len(), 1);

    let none = tempfile::tempdir().unwrap();
    let refused = status_of_state(none.path()).unwrap_err();
    assert!(matches!(refused, RemoteError::Refused(_)), "{refused:?}");
}

/// A status counts against the one map and the change list against the other,
/// and the daemon's status shows the count of whichever walked last.
#[tokio::test]
async fn both_walks_count_against_the_same_base() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _) = stacked_three_layers(&mock).await;
    let state = load_state(&sub.state_dir);
    let base = unshared_base(&state);
    assert_ne!(base, state.files, "an open layer lies over the trunk");
    assert_eq!(base, tip_stamps(&unshared_sources(&state)));
}

/// Settling an owed link is a forge WRITE, so it is the caller's to permit: a
/// status that says no reports the debt exactly as it stands and makes no
/// stack call at all - not the settlement, not even the capability probe in
/// front of it - and the debt is still there afterwards for a caller that says
/// yes to pay off. The permission is the only difference between the two runs
/// below, which is what makes this a pin on the flag rather than on the
/// weather.
#[tokio::test]
async fn a_status_refused_the_permission_reports_the_owed_link_and_writes_nothing() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    mock.fail_create_stack();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    assert!(
        load_state(&sub.state_dir).stack_link_pending,
        "the chain is degraded to begin with"
    );
    mock.heal_create_stack();

    let before = mock.calls().len();
    let refused = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .expect("a status should succeed");
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| c.starts_with("create_stack")
            || c.starts_with("extend_stack")
            || c.starts_with("list_stacks")),
        "no stack call was permitted: {delta:?}"
    );
    assert!(
        refused.stack_link_pending,
        "the debt is reported, not settled: {refused:?}"
    );
    assert!(
        load_state(&sub.state_dir).stack_link_pending,
        "and it is still owed on disk"
    );

    // The same call with the permission granted pays it off, on the same
    // provider and the same debt.
    let settled = stacked_status(&mock, &sub).await;
    assert!(!settled.stack_link_pending, "{settled:?}");
    assert!(
        mock.calls().contains(&format!(
            "create_stack:[{},{}]",
            first.number, second.number
        )),
        "{:?}",
        mock.calls()
    );
}

#[tokio::test]
async fn merging_the_top_consumes_the_whole_chain_in_one_pull() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    for layer in &layers {
        mock.set_proposal_state(layer.number, ProposalState::Merged);
    }
    // Merging the top merges everything under it, so the trunk lands on the
    // top layer's own head, carrying all three files.
    let top_head = mock.branch_commit(&layers[2].branch).expect("the top head");
    mock.set_branch("main", &top_head);

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    let state = load_state(&sub.state_dir);
    assert!(
        state.proposals.is_empty(),
        "every layer was consumed: {:?}",
        state.proposals
    );
    for layer in &layers {
        assert!(
            state.history.iter().any(|p| p.number == layer.number),
            "layer #{} reached history: {:?}",
            layer.number,
            state.history
        );
    }
    assert_eq!(
        state.stack_number, None,
        "the last open layer left the chain"
    );
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha v2\n");
    assert_eq!(read(&sub.domain_root.join("notes/b.md")), b"beta\n");
    assert_eq!(read(&sub.domain_root.join("notes/c.md")), b"gamma\n");
}

#[tokio::test]
async fn a_merged_top_no_longer_blocks_repairing_the_chain_below_it() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    // A status poll flipped the TOP layer to Merged without consuming it.
    // Nothing sits above it, so no survivor is replayed and no tree can lose
    // what the merge brought: the withdrawal below it goes through.
    let mut state = load_state(&sub.state_dir);
    state.proposals[2].status = ProposalStatus::Merged;
    state.save(&sub.state_dir).unwrap();

    let before = mock.calls().len();
    let report = stacked_withdraw(&mock, &sub, Some(layers[1].number), false).await;
    let delta = mock.calls().split_off(before);

    assert!(report.closed);
    assert!(report.repaired);
    assert!(
        delta.contains(&format!("dissolve_stack:{old_stack}")),
        "{delta:?}"
    );
    assert!(
        !delta.iter().any(|c| c.starts_with("create_tree")),
        "no layer above the hole is replayed: {delta:?}"
    );

    let state = load_state(&sub.state_dir);
    assert_eq!(open_numbers(&sub.state_dir), vec![layers[0].number]);
    assert!(
        state
            .proposals
            .iter()
            .any(|p| p.number == layers[2].number && p.status == ProposalStatus::Merged),
        "the merged layer stays for the next pull to consume: {:?}",
        state.proposals
    );
    assert!(
        state.history.iter().any(|p| p.number == layers[1].number),
        "the withdrawn layer reached history"
    );
    assert!(!state.repair_pending);
}

#[tokio::test]
async fn an_up_to_date_pull_still_consumes_a_merged_layer() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;

    // A status poll flipped the top layer to Merged. The trunk has not moved,
    // so the pull the merged-layer refusal advises takes the up-to-date arm -
    // and it has to consume the record there too, or the advice never clears.
    let mut state = load_state(&sub.state_dir);
    state.proposals[2].status = ProposalStatus::Merged;
    state.save(&sub.state_dir).unwrap();
    mock.set_proposal_state(layers[2].number, ProposalState::Merged);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(report.up_to_date, "the trunk never moved");

    let state = load_state(&sub.state_dir);
    assert!(
        state.proposals.iter().all(|p| p.number != layers[2].number),
        "the merged layer was consumed: {:?}",
        state.proposals
    );
    assert!(
        state.history.iter().any(|p| p.number == layers[2].number),
        "it reached history"
    );
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[0].number, layers[1].number]
    );
}

// The fallback pin: stacking is an optional capability, so the two ways of
// not having it - a forge that answers the probe with a 404, and an install
// with `github.stacks` off - must land on the 0.16.0 living-proposal
// lifecycle exactly as it was: one proposal updated in place, the merge-commit
// rule intact, `withdraw` with no target resolving the single open one. The
// only cost stacking is allowed to add on those paths is the one probe the
// capability question itself costs, and on the config-off path not even that.

/// Shares with `github.stacks` set to `allowed` and no title overrides, the
/// call both fallback scenarios make.
async fn share_with_stacks(mock: &MockProvider, sub: &Subscribed, allowed: bool) -> ProposeOutcome {
    propose(
        mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: allowed,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect("a share should succeed whether or not the forge serves stacks")
}

/// Every stack verb the mock recorded: the probe and the three linking calls.
fn stack_calls(mock: &MockProvider) -> Vec<String> {
    mock.calls()
        .into_iter()
        .filter(|c| {
            c.starts_with("list_stacks")
                || c.starts_with("create_stack")
                || c.starts_with("extend_stack")
                || c.starts_with("dissolve_stack")
        })
        .collect()
}

/// How many capability probes left the machine: `list_stacks` with no
/// argument, the bare listing `stacks_available` asks for.
fn probe_count(mock: &MockProvider) -> usize {
    mock.calls().iter().filter(|c| *c == "list_stacks").count()
}

/// The whole 0.16.0 share lifecycle over one domain: a first share opens a
/// proposal, upstream advances, a second share updates that same proposal in
/// place with a two-parent merge commit, and an untargeted `withdraw` closes
/// it. Asserts the shape; the caller adds the call-level expectations that
/// tell its scenario apart.
async fn assert_living_proposal_lifecycle(mock: &MockProvider, allowed: bool) -> Subscribed {
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(mock, &c1).await;

    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let first = proposed(share_with_stacks(mock, &sub, allowed).await);
    assert_eq!(first.stack_number, None, "nothing was stacked");
    assert_eq!(first.stack_position, None);
    let head_after_create = mock.branch_commit(&first.branch).expect("the branch head");

    // Upstream advances between the shares, so the update commit owes two
    // parents: the merge-base rule the living proposal has always followed.
    let old_base = load_state(&sub.state_dir).base_commit.clone();
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha\n"),
            ("notes/upstream.md", b"from the team\n"),
        ]),
        Some(&old_base),
    );
    mock.set_branch("main", &c2);

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let updated = match share_with_stacks(mock, &sub, allowed).await {
        ProposeOutcome::Updated(report) => report,
        other => panic!("a second share must update the open proposal, got {other:?}"),
    };
    assert_eq!(updated.number, first.number, "the same proposal");
    assert_eq!(updated.url, first.url);
    assert_eq!(updated.branch, first.branch);
    assert_eq!(updated.stack_number, None);

    let head_after_update = mock.branch_commit(&first.branch).expect("the new head");
    let state = load_state(&sub.state_dir);
    assert_eq!(
        mock.commit_parents(&head_after_update).unwrap(),
        vec![head_after_create, state.base_commit.clone()],
        "branch head first, then the advanced base"
    );
    assert_eq!(
        state.proposals.len(),
        1,
        "one living proposal, never a chain"
    );
    assert_eq!(state.stack_number, None);
    assert!(!state.stack_link_pending);
    assert!(!state.repair_pending);

    // No target: the single open proposal is the only thing it could mean.
    let report = withdraw(
        mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        allowed,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .expect("withdrawing the one open proposal");
    assert_eq!(report.number, first.number);
    assert!(report.closed);
    assert!(!report.repaired, "there is no stack to repair");
    assert_eq!(report.restacked, None);

    let state = load_state(&sub.state_dir);
    assert!(state.proposals.is_empty(), "{:?}", state.proposals);
    assert_eq!(state.history[0].number, first.number);
    assert_eq!(state.history[0].status, ProposalStatus::Withdrawn);
    sub
}

#[tokio::test]
async fn a_404_probing_forge_keeps_the_living_proposal_lifecycle() {
    // A forge with no stacks endpoint, with `github.stacks` on throughout:
    // the capability answer is no, and every share and the withdrawal take
    // the flows they took before stacking existed.
    let mock = MockProvider::new();
    let sub = assert_living_proposal_lifecycle(&mock, true).await;

    assert_eq!(
        stack_calls(&mock),
        vec!["list_stacks".to_string()],
        "one probe and no other stack verb, ever: {:?}",
        mock.calls()
    );
    assert_eq!(
        load_state(&sub.state_dir).stacks_available,
        Some(false),
        "the no answer is cached, so the probe is never repeated"
    );
}

#[tokio::test]
async fn config_off_is_byte_for_byte_the_old_flow_even_where_stacks_exist() {
    // The same lifecycle against a forge that does serve stacks, with the
    // config off: the question is never asked, so the answer cannot matter.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let sub = assert_living_proposal_lifecycle(&mock, false).await;

    assert!(
        stack_calls(&mock).is_empty(),
        "github.stacks off spends no stack call at all: {:?}",
        mock.calls()
    );
    assert_eq!(
        load_state(&sub.state_dir).stacks_available,
        None,
        "the config gate leaves the cache unwritten, so turning it on later still asks"
    );
}

#[tokio::test]
async fn stacks_available_cache_survives_and_subscribe_forgets_it() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // A first share against a forge without stacks caches the no.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let first = proposed(share_with_stacks(&mock, &sub, true).await);
    assert_eq!(load_state(&sub.state_dir).stacks_available, Some(false));
    assert_eq!(probe_count(&mock), 1);

    // The forge grows stacks afterwards. The cached verdict wins: an origin
    // is asked once, and this share is still a fallback update in place.
    mock.enable_stacks();
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    match share_with_stacks(&mock, &sub, true).await {
        ProposeOutcome::Updated(report) => assert_eq!(report.number, first.number),
        other => panic!("the cached no must keep the fallback flow, got {other:?}"),
    }
    assert_eq!(probe_count(&mock), 1, "no second probe: {:?}", mock.calls());
    assert_eq!(load_state(&sub.state_dir).stacks_available, Some(false));
    assert!(
        !mock.calls().iter().any(|c| c.starts_with("create_stack")),
        "nothing was stacked: {:?}",
        mock.calls()
    );

    // Subscribing the domain again is a fresh origin state, and a fresh state
    // remembers nothing: the next share asks the forge and finds stacks.
    let (fresh, _) = subscribe_at(&mock, &c1).await;
    write(&fresh.domain_root.join("notes/a.md"), b"alpha rewritten\n");
    let bottom = proposed(share_with_stacks(&mock, &fresh, true).await);
    assert_eq!(
        load_state(&fresh.state_dir).stacks_available,
        Some(true),
        "the fresh subscription probed for itself"
    );
    assert_eq!(probe_count(&mock), 2, "exactly one probe per origin state");

    // And with a yes recorded, the next share stacks a layer instead of
    // rewriting the one below it.
    write(&fresh.domain_root.join("notes/c.md"), b"gamma\n");
    let layer = proposed(share_with_stacks(&mock, &fresh, true).await);
    assert_ne!(layer.number, bottom.number, "a new layer, not an update");
    assert_eq!(layer.stack_position, Some((2, 2)));
    assert!(
        mock.calls().iter().any(|c| {
            c.starts_with(&format!(
                "create_stack:[{},{}]",
                bottom.number, layer.number
            ))
        }),
        "{:?}",
        mock.calls()
    );
    assert_eq!(probe_count(&mock), 2, "the yes is cached too");
}

// Interruption and safety around the cascade: a chain whose re-base died
// half-way heals without churning the stack, a stack the forge no longer
// matches is rebuilt rather than retried forever, and no replay ever runs
// over commits a reviewer put on an upper branch.

/// Breaks the chain the way a cascade that died half-way does: the bottom
/// layer's branch and record move to a fresh commit and nothing above it
/// follows, so the middle layer's recorded base is no longer the head below
/// it. Returns the new bottom head.
async fn half_cascaded_chain(
    mock: &MockProvider,
    sub: &Subscribed,
    layers: &[crystalline_remote::ops::ProposeReport],
) -> String {
    let old_bottom = mock
        .branch_commit(&layers[0].branch)
        .expect("the bottom head");
    let amended = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha v3\n"),
        ]),
        Some(&old_bottom),
    );
    mock.set_branch(&layers[0].branch, &amended);
    let mut state = load_state(&sub.state_dir);
    state.proposals[0].head_commit = Some(amended.clone());
    state.save(&sub.state_dir).unwrap();
    amended
}

#[tokio::test]
async fn a_half_cascaded_chain_re_bases_without_churning_the_stack() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");
    let amended = half_cascaded_chain(&mock, &sub, &layers).await;

    // The next share finds the chain broken and re-bases it before adding to
    // it. Membership never changed, so nothing is dissolved or recreated.
    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let fourth = proposed(stacked_share(&mock, &sub).await);
    let delta = mock.calls().split_off(before);

    let new_middle = mock.branch_commit(&layers[1].branch).expect("the new head");
    let new_top = mock.branch_commit(&layers[2].branch).expect("the new head");
    assert!(
        delta.contains(&format!(
            "update_branch:{}:{new_middle}:force=true",
            layers[1].branch
        )),
        "the stale layer is re-based: {delta:?}"
    );
    assert!(
        delta.contains(&format!(
            "update_branch:{}:{new_top}:force=true",
            layers[2].branch
        )),
        "and the chain above it follows: {delta:?}"
    );
    assert_eq!(
        mock.commit_parents(&new_middle),
        Some(vec![amended.clone()]),
        "the re-based layer sits on the amended head"
    );
    assert_eq!(
        mock.commit_parents(&new_top),
        Some(vec![new_middle.clone()])
    );

    assert!(
        !delta
            .iter()
            .any(|c| c.starts_with("dissolve_stack") || c.starts_with("create_stack")),
        "an intact membership is never dissolved and recreated: {delta:?}"
    );
    assert!(
        delta.contains(&format!("extend_stack:{stack}:[{}]", fourth.number)),
        "the new layer joins the stack that was already there: {delta:?}"
    );

    let state = load_state(&sub.state_dir);
    assert_eq!(state.stack_number, Some(stack), "the same stack, no churn");
    assert_eq!(state.proposals[1].base_commit.as_deref(), Some(&*amended));
    assert_eq!(
        state.proposals[2].base_commit,
        state.proposals[1].head_commit
    );
    assert_eq!(
        state.proposals[3].base_commit,
        state.proposals[2].head_commit
    );

    // And the healed chain stays healed: a second share re-bases nothing.
    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/e.md"), b"epsilon\n");
    let _fifth = proposed(stacked_share(&mock, &sub).await);
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| c.contains(":force=true")),
        "a repaired chain does not re-repair itself: {delta:?}"
    );
}

/// The intact heal never links anything - membership was never dissolved, so
/// there is nothing to recreate - which leaves one thing it must not pass over
/// in silence: a chain of open layers with no stack number is not grouped on
/// the forge at all, and a debt nobody records is a debt nobody pays. The heal
/// records it, and the very next step of the same operation settles it.
///
/// Without that, `chain_is_stacked` reads the same pair (no number, no owed
/// link) and answers false, which drops the domain onto the unstacked flows
/// for good.
#[tokio::test]
async fn an_intact_heal_of_an_ungrouped_chain_records_the_owed_link() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    half_cascaded_chain(&mock, &sub, &layers).await;

    // Intact and misaligned, and nothing groups it: the residue of a create
    // that failed, which leaves the number unset. `repair_pending` is what
    // carries this into the heal at all - the shape test does not fire
    // without a stack number to disagree with.
    let mut state = load_state(&sub.state_dir);
    state.stack_number = None;
    state.stack_link_pending = false;
    state.repair_pending = true;
    state.save(&sub.state_dir).unwrap();

    let before = mock.calls().len();
    let report = stacked_withdraw(&mock, &sub, Some(layers[2].number), false).await;
    let delta = mock.calls().split_off(before);

    let linked = format!(
        "create_stack:[{},{},{}]",
        layers[0].number, layers[1].number, layers[2].number
    );
    let link_at = call_at(&delta, &linked);
    let close_at = call_at(&delta, &format!("close_proposal:{}", layers[2].number));
    assert!(
        link_at < close_at,
        "the healed chain is grouped before this withdrawal does its own work: {delta:?}"
    );

    // And the debt is gone by the end: the withdrawal's own repair recreates
    // over the two survivors, and nothing is left owed.
    let state = load_state(&sub.state_dir);
    assert!(!state.stack_link_pending, "the debt was paid, not carried");
    assert!(state.stack_number.is_some(), "the survivors are grouped");
    assert!(!state.repair_pending);
    assert!(report.repaired);
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[0].number, layers[1].number]
    );
}

/// Runs an amend of the bottom layer whose cascade died before it moved a
/// single layer above it: the amended layer is committed, pushed and RECORDED,
/// and every layer over it still stands exactly where it stood. Returns the
/// amended bottom head.
///
/// The forge and the upper records are rolled back afterwards rather than the
/// cascade being failed mid-flight, which is the same shape with one fewer
/// moving part. What makes this state hard to leave is not where the branches
/// are, it is that the amended content is already recorded: re-detecting the
/// very same edit yields no delta at all.
async fn amend_with_the_cascade_interrupted(
    mock: &MockProvider,
    sub: &Subscribed,
    layers: &[crystalline_remote::ops::ProposeReport],
) -> String {
    let before = load_state(&sub.state_dir);
    updated(amend_share(mock, sub, layers[0].number).await);

    let mut state = load_state(&sub.state_dir);
    for index in 1..state.proposals.len() {
        state.proposals[index] = before.proposals[index].clone();
        let head = state.proposals[index]
            .head_commit
            .clone()
            .expect("every layer was pushed when it was opened");
        mock.set_branch(&state.proposals[index].branch, &head);
    }
    state.save(&sub.state_dir).unwrap();
    mock.branch_commit(&layers[0].branch)
        .expect("the amended bottom head")
}

#[tokio::test]
async fn retrying_an_interrupted_amend_heals_the_chain_before_it_answers() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let amended = amend_with_the_cascade_interrupted(&mock, &sub, &layers).await;

    // The retry: the same verb, the same number, the same working tree. The
    // amended content is recorded already, so there is nothing new to share -
    // and the chain above is still where the dead cascade left it. The heal
    // runs before the named layer is even resolved, so the retry is what puts
    // the chain back together rather than reporting over a broken one.
    let before = mock.calls().len();
    let outcome = amend_share(&mock, &sub, layers[0].number).await;
    let delta = mock.calls().split_off(before);

    assert!(
        matches!(outcome, ProposeOutcome::NothingToShare { .. }),
        "the amended content is recorded, so nothing to share is the honest answer: {outcome:?}"
    );

    let new_middle = mock
        .branch_commit(&layers[1].branch)
        .expect("the re-based head");
    let new_top = mock
        .branch_commit(&layers[2].branch)
        .expect("the re-based head");
    assert!(
        delta.contains(&format!(
            "update_branch:{}:{new_middle}:force=true",
            layers[1].branch
        )),
        "the stale layer was re-based: {delta:?}"
    );
    assert!(
        delta.contains(&format!(
            "update_branch:{}:{new_top}:force=true",
            layers[2].branch
        )),
        "and the chain above it followed: {delta:?}"
    );
    assert_eq!(
        mock.commit_parents(&new_middle),
        Some(vec![amended.clone()]),
        "the re-based layer sits on the amended head"
    );
    assert_eq!(
        mock.commit_parents(&new_top),
        Some(vec![new_middle.clone()])
    );
    assert_eq!(
        mock.branch_commit(&layers[0].branch).as_deref(),
        Some(&*amended),
        "the amended layer itself was not written again"
    );

    let state = load_state(&sub.state_dir);
    assert_eq!(state.proposals[1].base_commit.as_deref(), Some(&*amended));
    assert_eq!(
        state.proposals[2].base_commit,
        state.proposals[1].head_commit
    );
    assert_eq!(
        state.stack_number,
        Some(stack),
        "an intact membership is never churned"
    );
    assert!(
        !delta
            .iter()
            .any(|c| c.starts_with("dissolve_stack") || c.starts_with("create_stack")),
        "nothing left the chain, so nothing is dissolved or recreated: {delta:?}"
    );

    // And the healed chain stays healed: a third try re-bases nothing.
    let before = mock.calls().len();
    let outcome = amend_share(&mock, &sub, layers[0].number).await;
    let delta = mock.calls().split_off(before);
    assert!(
        matches!(outcome, ProposeOutcome::NothingToShare { .. }),
        "{outcome:?}"
    );
    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "a healed chain does not heal itself again: {delta:?}"
    );
}

#[tokio::test]
async fn an_amend_over_a_hole_repairs_the_chain_before_its_own_writes() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    // A reviewer closes the MIDDLE layer: a hole with open work above it, the
    // other shape a repair exists for.
    mock.set_proposal_state(layers[1].number, ProposalState::Declined);

    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let before = mock.calls().len();
    let report = updated(amend_share(&mock, &sub, layers[0].number).await);
    let delta = mock.calls().split_off(before);

    assert_eq!(report.number, layers[0].number, "the named layer, amended");
    assert_eq!(
        report.stack_position,
        Some((1, 2)),
        "the hole left the chain before the amend counted it"
    );

    // The repair ran whole, in its own order, and all of it before the amend's
    // own push.
    let amended_head = mock
        .branch_commit(&layers[0].branch)
        .expect("the amended head");
    let amend_push = call_at(
        &delta,
        &format!(
            "update_branch:{}:{amended_head}:force=false",
            layers[0].branch
        ),
    );
    let dissolve = call_at(&delta, &format!("dissolve_stack:{old_stack}"));
    let retarget = call_at(
        &delta,
        &format!(
            "update_proposal_base:{}:{}",
            layers[2].number, layers[0].branch
        ),
    );
    let restack = call_at(
        &delta,
        &format!("create_stack:[{},{}]", layers[0].number, layers[2].number),
    );
    assert!(
        dissolve < retarget && retarget < restack,
        "the repair keeps the one order the forge accepts: {delta:?}"
    );
    assert!(
        restack < amend_push,
        "and the whole repair precedes the amend's own writes: {delta:?}"
    );

    let state = load_state(&sub.state_dir);
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[0].number, layers[2].number]
    );
    assert!(
        state.history.iter().any(|p| p.number == layers[1].number),
        "the closed layer left the chain: {:?}",
        state.history
    );
    assert!(!state.repair_pending);
    assert_eq!(
        state.proposals[1].base_commit, state.proposals[0].head_commit,
        "the survivor stands on the amended layer"
    );
}

#[tokio::test]
async fn an_amend_over_a_hole_names_the_layer_the_repair_left() {
    // The hazard healing first creates: a repair settles what left the chain
    // into history, so an index resolved BEFORE it names a different record
    // after it. Amending the top layer over a hole is where that shows - it is
    // the third record in the chain the share was handed and the second in the
    // one the repair leaves - and reading the stale index would name the wrong
    // layer or run off the end of the vec.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    mock.set_proposal_state(layers[1].number, ProposalState::Declined);

    write(&sub.domain_root.join("notes/c.md"), b"gamma v2\n");
    let report = updated(amend_share(&mock, &sub, layers[2].number).await);

    assert_eq!(
        report.number, layers[2].number,
        "the layer the number names"
    );
    assert_eq!(report.stack_position, Some((2, 2)));
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[0].number, layers[2].number]
    );

    let head = mock
        .branch_commit(&layers[2].branch)
        .expect("the amended head");
    let tree = mock.commit_tree(&head).expect("the amended tree");
    assert_eq!(
        tree.get("notes/c.md").map(Vec::as_slice),
        Some(b"gamma v2\n".as_slice()),
        "the amend landed on the top layer's own work"
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(
        state.proposals[0].head_commit, state.proposals[1].base_commit,
        "and the layer below it was left where the repair put it"
    );
}

#[tokio::test]
async fn an_amend_refusal_lists_the_layers_the_repair_left_open() {
    // A number that names nothing is refused with what IS open - and after the
    // heal, that list is the chain the repair left rather than the one the
    // share was handed. Which also means a refused amend is no longer
    // write-free where a repair was owed: the heal is the chain's, not this
    // share's, and it stands whether or not the number turns out to be real.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    mock.set_proposal_state(layers[1].number, ProposalState::Declined);

    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let before = mock.calls().len();
    let err = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: Some(999),
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect_err("999 is not an open layer");
    let delta = mock.calls().split_off(before);

    match &err {
        crystalline_remote::RemoteError::Refused(message) => {
            assert!(message.contains("999"), "{message}");
            assert!(
                message.contains(&format!("#{} (layer 1)", layers[0].number)),
                "{message}"
            );
            assert!(
                message.contains(&format!("#{} (layer 2)", layers[2].number)),
                "the survivor took the position the hole vacated: {message}"
            );
            assert!(
                !message.contains(&format!("#{}", layers[1].number)),
                "the settled layer is no layer of this chain: {message}"
            );
        }
        other => panic!("expected a Refused error, got {other:?}"),
    }
    assert!(
        delta.iter().any(|c| c.starts_with("dissolve_stack")),
        "the chain was healed even though the number was not real: {delta:?}"
    );
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[0].number, layers[2].number]
    );
    assert!(!load_state(&sub.state_dir).repair_pending);
}

/// Builds the wedge itself: a three-layer chain whose middle layer merged
/// while the trunk this domain records was rewritten out of existence, with a
/// repair owed on top. Returns the layers.
///
/// The owed repair is what makes an operation enter the repair machinery at
/// all - a merge-wedged chain reads as shape-fine by design.
async fn merge_wedged_chain(
    mock: &MockProvider,
) -> (Subscribed, Vec<crystalline_remote::ops::ProposeReport>) {
    let (sub, layers) = stacked_three_layers(mock).await;
    let mut state = load_state(&sub.state_dir);
    state.proposals[1].status = ProposalStatus::Merged;
    state.repair_pending = true;
    state.base_commit = "ghost-commit".to_string();
    state.save(&sub.state_dir).unwrap();
    mock.gc_commit("ghost-commit");
    let moved = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    mock.set_branch("main", &moved);
    (sub, layers)
}

/// A withdrawal over a chain carrying a merge this domain has not taken in is
/// refused, naming the layer and the way out.
///
/// The merged layer's content sits on the trunk and nowhere the chain can see,
/// so rebuilding the survivors around it would read as deleting what it
/// brought. The withdraw path is where this is still met: it does not pull
/// first, while a share does - and every arm of that pull, the re-baselining
/// one included, consumes the record (the test below this one).
#[tokio::test]
async fn a_withdrawal_on_a_merge_wedged_chain_still_refuses_pull_first() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = merge_wedged_chain(&mock).await;

    let before = mock.calls().len();
    let err = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(layers[2].number),
        false,
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .expect_err("the merge has to be pulled in before this chain is rebuilt");
    let delta = mock.calls().split_off(before);

    match &err {
        crystalline_remote::RemoteError::Refused(message) => {
            assert!(
                message.contains(&format!("#{}", layers[1].number)),
                "the refusal names the merged layer: {message}"
            );
            assert!(
                message.contains("pull"),
                "the refusal names the way out: {message}"
            );
        }
        other => panic!("expected a Refused error, got {other:?}"),
    }
    assert!(
        !delta.iter().any(|c| is_write_call(c)
            || c.starts_with("dissolve_stack")
            || c.starts_with("create_stack")),
        "the pull-first refusal wins before a single repair write: {delta:?}"
    );
    let state = load_state(&sub.state_dir);
    assert!(
        state.repair_pending,
        "and the repair stays owed until the pull clears the way"
    );
    assert_eq!(state.proposals.len(), 3, "the chain is left as it stands");
}

/// The share path cannot meet an unconsumed merge at all: every share pulls
/// first, and every arm of that pull consumes the record - the re-baselining
/// arm included, which is the arm a domain whose base commit is gone takes
/// every time. So the same chain that refuses a withdrawal above lets an
/// amend through, on a chain the pull left two layers deep.
///
/// This is what makes the refusal's own advice - "pull this domain first" -
/// true rather than a loop.
#[tokio::test]
async fn an_amend_over_a_merge_wedged_chain_pulls_the_merge_in_and_proceeds() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = merge_wedged_chain(&mock).await;

    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let report = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: Some(layers[0].number),
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect("the pull in front of the share takes the merge in");
    assert!(
        matches!(
            report,
            ProposeOutcome::Updated(ref r) if r.number == layers[0].number
        ),
        "the named layer is amended: {report:?}"
    );

    let state = load_state(&sub.state_dir);
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[0].number, layers[2].number],
        "the merged layer is out of the chain"
    );
    assert!(
        state
            .history
            .iter()
            .any(|p| p.number == layers[1].number && p.status == ProposalStatus::Merged),
        "and in history: {:?}",
        state.history
    );
    assert!(!state.repair_pending, "the repair the pull unblocked ran");
}

#[tokio::test]
async fn a_fallback_amend_runs_no_repair_machinery() {
    // Off the stacked path the number can only name the one living proposal,
    // and the amend IS the ordinary in-place update. No repair entry sits on
    // that path at all, so a repair recorded pending is left exactly where it
    // stands - the same trade both stacked call sites make.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let first = proposed(share_with_stacks(&mock, &sub, false).await);

    let mut state = load_state(&sub.state_dir);
    state.repair_pending = true;
    state.save(&sub.state_dir).unwrap();

    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let before = mock.calls().len();
    let report = updated(
        propose(
            &mock,
            &spec(),
            &sub.domain_root,
            "eng",
            &sub.state_dir,
            ShareOptions {
                as_proposal: None,
                title: None,
                description: None,
                proposal: Some(first.number),
                stacks_allowed: false,
                author_login: None,
                files: None,
                sharing: Sharing::Proposal,
                ..ShareOptions::default()
            },
        )
        .await
        .expect("a fallback amend is the ordinary update"),
    );
    let delta = mock.calls().split_off(before);

    assert_eq!(
        report.number, first.number,
        "the one living proposal, updated in place"
    );
    assert_eq!(report.stack_number, None);
    assert_eq!(report.stack_position, None);
    assert!(
        !delta.iter().any(|c| c.starts_with("list_stacks")
            || c.starts_with("create_stack")
            || c.starts_with("extend_stack")
            || c.starts_with("dissolve_stack")),
        "a fallback amend spends no stack call at all: {delta:?}"
    );
    assert!(
        !delta.iter().any(|c| c.contains(":force=true")),
        "and re-bases nothing: {delta:?}"
    );
    assert!(
        load_state(&sub.state_dir).repair_pending,
        "the pending repair is stranded rather than run off the stacked path"
    );
}

#[tokio::test]
async fn a_reviewer_commit_above_refuses_the_amend_before_any_write() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;

    // A reviewer pushes onto the TOP layer's branch. Amending the bottom
    // layer would replay over that commit and lose it.
    let top_head = mock
        .branch_commit(&layers[2].branch)
        .expect("the top layer's head");
    let foreign = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha v2\n"),
            ("notes/b.md", b"beta\n"),
            ("notes/c.md", b"gamma reviewed\n"),
        ]),
        Some(&top_head),
    );
    mock.set_branch(&layers[2].branch, &foreign);

    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let outcome = amend_share(&mock, &sub, layers[0].number).await;
    let delta = mock.calls().split_off(before);

    match outcome {
        ProposeOutcome::ProposalDiverged { number, .. } => assert_eq!(
            number, layers[2].number,
            "the refusal names the layer a reviewer touched"
        ),
        other => panic!("expected the upper layer to refuse the amend, got {other:?}"),
    }
    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "nothing was written before the refusal: {delta:?}"
    );
    assert_eq!(
        mock.branch_commit(&layers[2].branch).as_deref(),
        Some(&*foreign),
        "the reviewer's commit still stands"
    );
}

#[tokio::test]
async fn a_reviewer_commit_above_refuses_the_repair_too() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    half_cascaded_chain(&mock, &sub, &layers).await;

    let top_head = mock
        .branch_commit(&layers[2].branch)
        .expect("the top layer's head");
    let foreign = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha v2\n"),
            ("notes/b.md", b"beta\n"),
            ("notes/c.md", b"gamma reviewed\n"),
        ]),
        Some(&top_head),
    );
    mock.set_branch(&layers[2].branch, &foreign);

    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let err = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login: None,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect_err("the repair must refuse rather than overwrite a reviewer");
    let delta = mock.calls().split_off(before);

    let message = err.to_string();
    assert!(
        message.contains(&format!("#{}", layers[2].number)),
        "the refusal names the layer a reviewer touched: {message}"
    );
    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "nothing was written before the refusal: {delta:?}"
    );
    assert!(
        !delta
            .iter()
            .any(|c| c.starts_with("dissolve_stack") || c.starts_with("create_stack")),
        "and the stack was left alone: {delta:?}"
    );
    assert_eq!(
        mock.branch_commit(&layers[2].branch).as_deref(),
        Some(&*foreign),
        "the reviewer's commit still stands"
    );
}

#[tokio::test]
async fn a_settled_top_member_rebuilds_the_stack_instead_of_wedging_it() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    // A reviewer declines the TOP layer and a pull records that. The stack
    // still holds it as its top member, which the forge refuses to extend
    // for as long as it stands.
    mock.set_proposal_state(layers[2].number, ProposalState::Declined);
    let mut state = load_state(&sub.state_dir);
    state.proposals[2].status = ProposalStatus::Declined;
    state.save(&sub.state_dir).unwrap();

    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let fourth = proposed(stacked_share(&mock, &sub).await);
    let delta = mock.calls().split_off(before);

    assert!(
        delta.contains(&format!("extend_stack:{old_stack}:[{}]", fourth.number)),
        "the extend is tried once: {delta:?}"
    );
    assert!(
        delta.contains(&format!("dissolve_stack:{old_stack}")),
        "the stack the forge no longer matches is dissolved: {delta:?}"
    );
    assert!(
        delta.contains(&format!(
            "create_stack:[{},{},{}]",
            layers[0].number, layers[1].number, fourth.number
        )),
        "and recreated over the open chain: {delta:?}"
    );

    let state = load_state(&sub.state_dir);
    assert!(!state.stack_link_pending, "no owed link is left behind");
    let stack = state.stack_number.expect("the rebuilt chain is linked");
    assert_ne!(stack, old_stack);
    assert_eq!(fourth.stack_number, Some(stack));
    assert_eq!(
        open_numbers(&sub.state_dir),
        vec![layers[0].number, layers[1].number, fourth.number],
        "the new layer landed"
    );
}

#[tokio::test]
async fn an_owed_link_to_a_dissolved_stack_recreates_it() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let old_stack = load_state(&sub.state_dir)
        .stack_number
        .expect("the chain is linked");

    // Somebody dissolved the stack on the website, and this machine still
    // owes it a member: the extend can only ever 404 from here.
    Provider::dissolve_stack(&mock, &spec(), old_stack)
        .await
        .unwrap();
    let mut state = load_state(&sub.state_dir);
    state.stack_link_pending = true;
    state.save(&sub.state_dir).unwrap();

    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let fourth = proposed(stacked_share(&mock, &sub).await);
    let delta = mock.calls().split_off(before);

    assert!(
        delta.contains(&format!(
            "create_stack:[{},{},{}]",
            layers[0].number, layers[1].number, layers[2].number
        )),
        "the owed link rebuilds the stack it can no longer extend: {delta:?}"
    );
    let state = load_state(&sub.state_dir);
    assert!(!state.stack_link_pending, "the debt is settled");
    let stack = state.stack_number.expect("the rebuilt chain is linked");
    assert_ne!(stack, old_stack);
    assert_eq!(fourth.stack_number, Some(stack));
    assert!(
        delta.contains(&format!("extend_stack:{stack}:[{}]", fourth.number)),
        "and the new layer joins the rebuilt stack: {delta:?}"
    );
}

// --- generated folder indexes ------------------------------------------------
//
// A generated `index.md` travels with a domain that asks for it, so a team
// repository stays browsable on the forge, and the local generator stays the
// single authority on what it says. Asking for it is
// `generated_indexes: shared` in the MANIFEST every member shares; the default
// is `local`, and the tests further down pin that side. The tests below pin
// both halves of the `shared` side: an index is detected, shared and stamped
// like any other file, and a pull records the origin's copy without ever
// writing it over the local one - which is also what makes an index
// structurally incapable of raising a conflict. A pull behaves that way under
// either policy, which is why those two tests need no declaration at all.

/// A MANIFEST declaring that this domain's generated folder listings travel
/// with it. The default is `local`, so a scenario that pins an index being
/// shared has to say so, exactly the way a real team says it once in the file
/// all of its members hold.
const SHARED_INDEXES_MANIFEST: &[u8] = b"---\ntype: manifest\ntitle: Knowledge\npermalink: manifest\nstatus: stable\ngenerated_indexes: shared\n---\n\n## Scope\n\n- The knowledge this domain holds\n\n## When to Use\n\n- When a question is about this domain\n";

#[tokio::test]
async fn a_generated_index_is_detected_and_shared_like_any_other_file() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", SHARED_INDEXES_MANIFEST),
            ("notes/keep.md", b"keep\n"),
        ]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "Brand Team").await;

    write(&sub.domain_root.join("notes/added.md"), b"brand new\n");
    write(&sub.domain_root.join("index.md"), b"# Contents\n");
    write(&sub.domain_root.join("notes/index.md"), b"# Contents\n");

    let outcome = propose(
        &mock,
        &spec,
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let report = proposed(outcome);

    let mut added = report.added.clone();
    added.sort();
    assert_eq!(
        added,
        vec![
            "index.md".to_string(),
            "notes/added.md".to_string(),
            "notes/index.md".to_string(),
        ],
        "both listings ride along with the engram"
    );

    // The commit really carries them, under the domain's subpath.
    let branch_commit = mock.branch_commit(&report.branch).unwrap();
    let tree = mock.commit_tree(&branch_commit).unwrap();
    assert_eq!(
        tree.get("knowledge/index.md"),
        Some(&b"# Contents\n".to_vec())
    );
    assert_eq!(
        tree.get("knowledge/notes/index.md"),
        Some(&b"# Contents\n".to_vec())
    );

    // And each one is recorded as an ordinary layer entry, blob and size and
    // all, so a withdrawal can excise it like anything else.
    let st = load_state(&sub.state_dir);
    let recorded = st.proposals[0]
        .files
        .iter()
        .find(|f| f.path == "notes/index.md")
        .expect("the nested listing is a recorded file");
    assert_eq!(recorded.change, ProposedChange::Added);
    assert_eq!(recorded.blob_sha, Some(git_blob_sha(b"# Contents\n")));
    assert_eq!(recorded.size, Some(b"# Contents\n".len() as u64));
}

#[tokio::test]
async fn an_upgraded_repository_proposes_nothing_about_the_indexes_it_already_carries() {
    // Day one for every existing team repository: it carries index files
    // committed before the switch existed, its MANIFEST declares nothing, so
    // the policy is `local` and every one of those paths drops out of change
    // detection on both sides at once.
    //
    // The listings stay in the repository and stay on disk. That is deliberate
    // and somebody's to clean up by hand: a share must not offer to delete
    // them, which is exactly what a one-sided exclusion would have done.
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("index.md", b"# Contents\n"),
            ("notes/index.md", b"# Contents\n"),
            ("notes/a.md", b"alpha\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // The base snapshot really does record them: this is the shape the hazard
    // needs, not a repository where the listings were never there.
    let st = load_state(&sub.state_dir);
    assert!(st.files.contains_key("index.md"));
    assert!(st.files.contains_key("notes/index.md"));
    assert_eq!(
        read(&sub.domain_root.join("notes/index.md")),
        b"# Contents\n"
    );

    // A local generator refreshes one listing, somebody deletes the other, and
    // one engram is real work.
    write(
        &sub.domain_root.join("notes/index.md"),
        b"# Contents, regenerated\n",
    );
    std::fs::remove_file(sub.domain_root.join("index.md")).unwrap();
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");

    let standing = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(standing.local_changes, 1, "the engram is the only work");

    let report = proposed(
        propose(
            &mock,
            &spec(),
            &sub.domain_root,
            "eng",
            &sub.state_dir,
            ShareOptions::default(),
        )
        .await
        .unwrap(),
    );

    assert_eq!(report.added, vec!["notes/b.md".to_string()]);
    assert!(report.updated.is_empty(), "{:?}", report.updated);
    assert!(
        report.deleted.is_empty(),
        "a listing that left the disk is not a deletion to propose: {:?}",
        report.deleted
    );
    assert!(
        !mock.proposal_request(1).unwrap().body.contains("index.md"),
        "no listing is named in the proposal body"
    );

    // And the origin's copies are untouched in the proposed tree.
    let branch_commit = mock.branch_commit(&report.branch).unwrap();
    let tree = mock.commit_tree(&branch_commit).unwrap();
    assert_eq!(tree.get("index.md"), Some(&b"# Contents\n".to_vec()));
    assert_eq!(tree.get("notes/index.md"), Some(&b"# Contents\n".to_vec()));
}

#[tokio::test]
async fn a_locally_kept_index_stays_quiet_on_every_share_after_the_first() {
    // The hazard is a standing one: an exclusion applied to the walk alone
    // reports the same phantom deletion every time anybody asks, not once. So
    // ask again, after a share has moved the base snapshot on.
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/index.md", b"# Contents\n"),
            ("notes/a.md", b"alpha\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    write(&sub.domain_root.join("notes/index.md"), b"# Contents, v2\n");
    let first = proposed(
        propose(
            &mock,
            &spec(),
            &sub.domain_root,
            "eng",
            &sub.state_dir,
            ShareOptions::default(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(first.updated, vec!["notes/a.md".to_string()]);
    assert!(first.deleted.is_empty());

    // The second share amends the proposal the first one opened, which is the
    // point: it is measured against a base snapshot that has moved on.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    write(&sub.domain_root.join("notes/index.md"), b"# Contents, v3\n");
    let second = match propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap()
    {
        ProposeOutcome::Updated(r) => r,
        other => panic!("expected Updated, got {other:?}"),
    };
    assert_eq!(second.updated, vec!["notes/a.md".to_string()]);
    assert!(
        second.deleted.is_empty(),
        "still nothing to delete on the second share: {:?}",
        second.deleted
    );
    assert_eq!(
        recorded_paths(&sub.state_dir, second.number),
        vec!["notes/a.md".to_string()]
    );
}

#[tokio::test]
async fn a_pull_stamps_the_origins_index_without_writing_it_to_disk() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("index.md", b"# Contents\n\n* [A](notes/a.md)\n"),
            ("notes/a.md", b"alpha\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // The local generator rewrote the listing; upstream someone else's
    // generator wrote a different one.
    let locally_generated = b"# Contents\n\n* [A](notes/a.md)\n* [B](notes/b.md)\n";
    write(&sub.domain_root.join("index.md"), locally_generated);
    let upstream_index = b"# Contents\n\n* [A](notes/a.md)\n* [C](notes/c.md)\n";
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("index.md", upstream_index),
            ("notes/a.md", b"alpha revised\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert_eq!(
        report.applied,
        vec!["notes/a.md".to_string()],
        "the engram is applied and the listing is not"
    );
    assert_eq!(
        read(&sub.domain_root.join("index.md")),
        locally_generated,
        "the local generator stays the authority on disk"
    );

    // The stamp advances all the same, so the next share carries the delta.
    let st = load_state(&sub.state_dir);
    assert_eq!(
        st.files.get("index.md").map(|s| s.sha256.clone()),
        Some(sha256_hex(upstream_index)),
        "the origin's copy is what the base snapshot records"
    );
    assert_eq!(
        crystalline_remote::state::read_base_file(&sub.state_dir, "index.md").unwrap(),
        Some(upstream_index.to_vec())
    );

    // Which is exactly what makes the listing the next thing to share.
    let after = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(
        after.local_changes, 0,
        "a listing on its own is not work to share"
    );
}

#[tokio::test]
async fn a_diverging_origin_index_never_records_a_conflict() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("index.md", b"# Contents\n\n* [A](a.md)\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // Both sides rewrote the very same line, which for any ordinary file is
    // the textbook same-line conflict.
    write(
        &sub.domain_root.join("index.md"),
        b"# Contents\n\n* [A](a.md) - local\n",
    );
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("index.md", b"# Contents\n\n* [A](a.md) - upstream\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(
        report.conflicts.is_empty(),
        "a derived file is nothing to choose sides over: {:?}",
        report.conflicts
    );
    assert!(load_state(&sub.state_dir).conflicts.is_empty());
    assert_eq!(
        read(&sub.domain_root.join("index.md")),
        b"# Contents\n\n* [A](a.md) - local\n"
    );
}

#[tokio::test]
async fn an_index_only_share_still_opens_a_proposal() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", SHARED_INDEXES_MANIFEST),
            ("notes/keep.md", b"keep\n"),
        ]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "Brand Team").await;

    write(&sub.domain_root.join("index.md"), b"# Contents\n");

    // Nothing a status would call work to share, and an explicit share still
    // proceeds: somebody asked for the repository to be browsable.
    let standing = status(
        &spec,
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(standing.local_changes, 0);

    let plan = propose_preview(
        &mock,
        &spec,
        &sub.domain_root,
        "Brand Team",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(plan.action, PlannedAction::Create);
    assert_eq!(plan.changes.substantive_count(), 0);
    assert_eq!(plan.changes.index_count(), 1);
    // The generated title says what the share is, never "1 new engram".
    assert_eq!(plan.effective_title, "Refresh 1 folder index in Brand Team");

    let report = proposed(
        propose(
            &mock,
            &spec,
            &sub.domain_root,
            "Brand Team",
            &sub.state_dir,
            ShareOptions::default(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(report.added, vec!["index.md".to_string()]);
    assert_eq!(report.summary, "Refreshes 1 folder index.");
    assert_eq!(
        mock.proposal_request(1).unwrap().title,
        "Refresh 1 folder index in Brand Team"
    );
}

#[tokio::test]
async fn a_shares_title_names_the_engrams_and_never_the_listings_beside_them() {
    let mock = MockProvider::new();
    let spec = share_spec();
    let c1 = mock.add_commit(
        sub_commit_files(&[
            ("MANIFEST.md", SHARED_INDEXES_MANIFEST),
            ("notes/keep.md", b"keep\n"),
        ]),
        None,
    );
    let sub = subscribe_named(&mock, &spec, &c1, "Brand Team").await;

    write(&sub.domain_root.join("notes/added.md"), b"brand new\n");
    write(&sub.domain_root.join("index.md"), b"# Contents\n");
    write(&sub.domain_root.join("notes/index.md"), b"# Contents\n");

    let report = proposed(
        propose(
            &mock,
            &spec,
            &sub.domain_root,
            "Brand Team",
            &sub.state_dir,
            ShareOptions::default(),
        )
        .await
        .unwrap(),
    );

    // One engram travelled, and three files did. The title and the summary are
    // about the engram; the listings are in the commit and in the body's file
    // sections, where completeness is what a reviewer wants.
    assert_eq!(report.added.len(), 3);
    assert_eq!(report.summary, "Shares 1 new engram.");
    assert_eq!(
        mock.proposal_request(1).unwrap().title,
        "Share 1 new engram from Brand Team"
    );
    assert!(
        mock.proposal_request(1).unwrap().body.contains("index.md"),
        "the body still records every file the commit carries"
    );
}

#[tokio::test]
async fn a_status_counts_real_work_and_leaves_index_refreshes_out() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", SHARED_INDEXES_MANIFEST),
            ("notes/a.md", b"alpha\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    write(&sub.domain_root.join("index.md"), b"# Contents\n");
    write(&sub.domain_root.join("notes/index.md"), b"# Contents\n");
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");

    let report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(
        report.local_changes, 1,
        "one engram is the work; two listings are not"
    );

    // The share plan still names all three, so nothing is hidden from the
    // person deciding.
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(plan.changes.changes.len(), 3);
    assert_eq!(plan.changes.substantive_count(), 1);
    assert_eq!(plan.changes.index_count(), 2);
}

#[tokio::test]
async fn a_status_on_a_stacked_chain_counts_only_the_work_above_the_tip() {
    // The badge, the CLI status line and both share nudges read this count,
    // and every one of them said "2 unshared changes" about two changes an
    // open proposal already carried, while the share dialog said there was
    // nothing to share. The plan counts against the chain tip on the stacked
    // path; a status has to count against the same base.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    let options = || ShareOptions {
        as_proposal: None,
        title: None,
        description: None,
        proposal: None,
        stacks_allowed: true,
        author_login: None,
        files: None,
        sharing: Sharing::Proposal,
        ..ShareOptions::default()
    };

    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let before = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(before.local_changes, 2, "nothing is proposed yet");

    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        options(),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, ProposeOutcome::Proposed(_)),
        "{outcome:?}"
    );
    let layer = open_numbers(&sub.state_dir)[0];

    // Both changes stand in the open layer: not unshared, and the plan agrees.
    let shared = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(
        shared.local_changes, 0,
        "work an open proposal carries is not unshared"
    );
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        options(),
    )
    .await
    .unwrap();
    assert!(
        matches!(plan.action, PlannedAction::NothingToShare),
        "{:?}",
        plan.action
    );

    // New work above the tip counts, and only it.
    write(&sub.domain_root.join("notes/c.md"), b"gamma\n");
    let more = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(more.local_changes, 1, "one engram above the tip");
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        options(),
    )
    .await
    .unwrap();
    assert!(
        matches!(plan.action, PlannedAction::StackOnTop { .. }),
        "{:?}",
        plan.action
    );
    assert_eq!(plan.changes.changes.len(), 1);

    // A declined layer hands its work back: the probe learns the decline and
    // the count taken after it says three again.
    mock.set_proposal_state(layer, ProposalState::Declined);
    let declined = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(
        declined.local_changes, 3,
        "a declined layer's files are unshared again"
    );
}

#[tokio::test]
async fn a_merged_layer_nobody_pulled_yet_is_carried_not_unshared() {
    // Why a Merged record belongs in the base a count is taken against: the
    // share plan pulls before it detects, and that pull consumes the merged
    // layer into the trunk, so the plan has nothing to offer for its files. A
    // status cannot pull, so the only way it agrees with the plan is to count
    // the merged layer as carried.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    let options = || ShareOptions {
        as_proposal: None,
        title: None,
        description: None,
        proposal: None,
        stacks_allowed: true,
        author_login: None,
        files: None,
        sharing: Sharing::Proposal,
        ..ShareOptions::default()
    };

    // The forge merges the layer and the trunk moves onto a commit carrying
    // its file. One probing status learns that and records it; nothing pulls,
    // so the record stands here merged and unconsumed, and the trunk snapshot
    // this machine holds still predates the merge.
    merge_the_bottom(&mock, &sub, first.number).await;
    let learned = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(learned.merged_unconsumed, vec![first.number]);

    // The tree is what the merged layer carries, so there is nothing unshared
    // about it - offline, with no probe and no pull.
    let quiet = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(
        quiet.local_changes, 0,
        "a merged layer's own files are upstream already"
    );

    // Editing one of those files is work again: the count is against the
    // layer's recorded digest, not a blanket exemption for its paths.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let edited = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(
        edited.local_changes, 1,
        "editing a merged layer's file is unshared work"
    );

    // Back to the tree the count of zero was taken over, so the plan is asked
    // the same question: it pulls, the pull consumes the merged layer, and it
    // offers nothing. The two agree.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        options(),
    )
    .await
    .unwrap();
    assert!(
        matches!(plan.action, PlannedAction::NothingToShare),
        "{:?}",
        plan.action
    );
}

#[tokio::test]
async fn a_generated_index_replays_with_its_layer_like_any_other_file() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer_with_manifest(&mock, SHARED_INDEXES_MANIFEST).await;

    // The top layer carries an engram and the folder listing that came with
    // it, so its record holds an index entry a replay has to rebuild from.
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    write(&sub.domain_root.join("notes/index.md"), b"# Contents\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    assert!(
        second.added.contains(&"notes/index.md".to_string()),
        "{:?}",
        second.added
    );

    // Amending the layer below replays the one above from its own record,
    // which is where an index entry has to survive: the working tree cannot
    // speak for one layer's copy of a file, and a listing rebuilt from nothing
    // would read on the forge as the layer deleting it.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    updated(amend_share(&mock, &sub, first.number).await);

    let state = load_state(&sub.state_dir);
    let replayed = state
        .proposals
        .iter()
        .find(|p| p.number == second.number)
        .expect("the top layer is still in the chain");
    let entry = replayed
        .files
        .iter()
        .find(|f| f.path == "notes/index.md")
        .expect("the listing is still a recorded file on the replayed layer");
    assert_eq!(entry.change, ProposedChange::Added);
    assert_eq!(entry.blob_sha, Some(git_blob_sha(b"# Contents\n")));
    assert_eq!(entry.size, Some(b"# Contents\n".len() as u64));

    // And the rebuilt commit really carries it, beside the engram it lists.
    let head = mock
        .branch_commit(&second.branch)
        .expect("the replayed layer's head");
    let tree = mock.commit_tree(&head).expect("the replayed tree");
    assert_eq!(
        tree.get("notes/index.md"),
        Some(&b"# Contents\n".to_vec()),
        "the listing rides the replay"
    );
    assert_eq!(tree.get("notes/b.md"), Some(&b"beta\n".to_vec()));
    assert_eq!(
        tree.get("notes/a.md"),
        Some(&b"alpha v3\n".to_vec()),
        "on top of the amended layer below it"
    );
}

#[tokio::test]
async fn a_layer_with_no_recorded_head_does_not_silence_the_repair_above_it() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    write(&sub.domain_root.join("notes/d.md"), b"delta\n");
    let fourth = proposed(stacked_share(&mock, &sub).await);
    let layers = [
        layers[0].clone(),
        layers[1].clone(),
        layers[2].clone(),
        fourth,
    ];

    // Two things are wrong with the recorded chain, and only one of them is
    // fixable. The second layer carries no head commit at all - a record
    // written before the field existed, or one an interrupted push left blank -
    // so nothing can say where the layer above it belongs. Higher up, a cascade
    // died half-way and left the top layer standing on a commit that is no
    // longer its parent's head. The unreadable pair must not hide the fixable
    // one: the walk skips what it cannot read and keeps going.
    let mut state = load_state(&sub.state_dir);
    state.proposals[1].head_commit = None;
    state.proposals[3].base_commit = Some("a commit nothing points at".to_string());
    state.save(&sub.state_dir).unwrap();
    let third_head = state.proposals[2]
        .head_commit
        .clone()
        .expect("the third layer's head");

    let before = mock.calls().len();
    write(&sub.domain_root.join("notes/e.md"), b"epsilon\n");
    stacked_share(&mock, &sub).await;
    let delta = mock.calls().split_off(before);

    // The top layer was re-based onto the layer below it, forced the way every
    // replay is.
    let top = &layers[3];
    let new_top = mock.branch_commit(&top.branch).expect("the replayed head");
    assert!(
        delta.contains(&format!(
            "update_branch:{}:{new_top}:force=true",
            top.branch
        )),
        "the misaligned layer above the unreadable one was replayed: {delta:?}"
    );
    let healed = load_state(&sub.state_dir);
    assert_eq!(
        healed.proposals[3].base_commit,
        Some(third_head),
        "and its record now stands on the layer below it"
    );
    assert!(!healed.repair_pending, "the repair finished");
}

// Who shared a proposal: recorded on the record a share creates or rewrites,
// carried as opaque metadata on `ShareOptions` so `ops` never resolves an
// identity of its own.

/// A stacked share as a named login, the call a mixed-author chain is built
/// out of.
async fn stacked_share_as(
    mock: &MockProvider,
    sub: &Subscribed,
    author_login: Option<&str>,
) -> ProposeOutcome {
    propose(
        mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login,
            files: None,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect("a stacked share should succeed")
}

#[tokio::test]
async fn every_share_path_records_the_login_it_acted_as() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    // The create path: the bottom layer stands on nothing, and is alice's.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    let first = proposed(stacked_share_as(&mock, &sub, Some("alice")).await);

    // The stacking path: a second layer, shared by somebody else.
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share_as(&mock, &sub, Some("bob")).await);

    let state = load_state(&sub.state_dir);
    assert_eq!(state.proposals[0].number, first.number);
    assert_eq!(state.proposals[0].author_login.as_deref(), Some("alice"));
    assert_eq!(state.proposals[1].number, second.number);
    assert_eq!(
        state.proposals[1].author_login.as_deref(),
        Some("bob"),
        "the new layer is the acting login's, and alice's stays hers"
    );
}

#[tokio::test]
async fn a_share_with_no_login_to_name_records_none() {
    let mock = MockProvider::new();
    let (sub, _) = shared_once(&mock).await;

    assert_eq!(
        load_state(&sub.state_dir).proposals[0].author_login,
        None,
        "an instance whose credential carries no login (an env token) names nobody"
    );
}

/// A record with no author yet (shared before logins were recorded, or on a
/// credential that names nobody) takes the first login that can name itself, and
/// keeps it after that. Both ways a share can reach an open record.
#[tokio::test]
async fn a_record_with_no_author_takes_the_first_login() {
    let mock = MockProvider::new();
    let (sub, _first) = shared_once(&mock).await;
    let mut state = load_state(&sub.state_dir);
    state.proposals[0].author_login = None;
    state.save(&sub.state_dir).unwrap();
    let share = |login: &'static str, stacks: bool, proposal: Option<u64>| {
        let (mock, sub) = (&mock, &sub);
        async move {
            propose(
                mock,
                &spec(),
                &sub.domain_root,
                "eng",
                &sub.state_dir,
                ShareOptions {
                    proposal,
                    stacks_allowed: stacks,
                    author_login: Some(login),
                    sharing: Sharing::Proposal,
                    ..ShareOptions::default()
                },
            )
            .await
            .expect("the open proposal is updated")
        }
    };
    let author = |sub: &Subscribed| load_state(&sub.state_dir).proposals[0].author_login.clone();

    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    share("bob", false, None).await;
    assert_eq!(author(&sub).as_deref(), Some("bob"));
    write(&sub.domain_root.join("notes/a.md"), b"alpha v4\n");
    share("carol", false, None).await;
    assert_eq!(author(&sub).as_deref(), Some("bob"), "the first one stays");

    // The amend's own path, on a chain.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let mut state = load_state(&sub.state_dir);
    state.proposals[0].author_login = None;
    state.save(&sub.state_dir).unwrap();
    write(&sub.domain_root.join("notes/a.md"), b"amended\n");
    updated(amend_share_as(&mock, &sub, layers[0].number, Some("dave")).await);
    assert_eq!(author(&sub).as_deref(), Some("dave"));
}

#[tokio::test]
async fn updating_the_living_proposal_never_changes_its_author() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    set_authors(&sub.state_dir, &[(first.number, "alice")]);

    // An update by bob goes out on bob's credential, and the proposal stays with
    // who opened it, as the pull request does on the forge.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let report = updated(
        propose(
            &mock,
            &spec(),
            &sub.domain_root,
            "eng",
            &sub.state_dir,
            ShareOptions {
                as_proposal: None,
                title: None,
                description: None,
                proposal: None,
                stacks_allowed: false,
                author_login: Some("bob"),
                files: None,
                sharing: Sharing::Proposal,
                ..ShareOptions::default()
            },
        )
        .await
        .expect("the open proposal is updated"),
    );
    assert_eq!(report.number, first.number);
    assert_eq!(
        load_state(&sub.state_dir).proposals[0]
            .author_login
            .as_deref(),
        Some("alice")
    );

    // An update with no login to name leaves the recorded author alone rather
    // than erasing it: unknown is not "nobody".
    write(&sub.domain_root.join("notes/a.md"), b"alpha v4\n");
    propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .expect("the open proposal is updated again");
    assert_eq!(
        load_state(&sub.state_dir).proposals[0]
            .author_login
            .as_deref(),
        Some("alice"),
        "an unknown login never overwrites a recorded one"
    );
}

/// The boundary this whole crate is on the right side of: `ops` orchestrates a
/// share, a withdrawal and a pull without ever learning WHO is doing it. The
/// acting identity is resolved one layer up, in the service engine, which hands
/// `ops` a provider already built from the right credential; nothing here takes
/// an actor, an account or a token identity.
///
/// A source scan rather than a type-level proof, and blunt on purpose: the
/// boundary is the point, so a rename that slips past this string list is a
/// deliberate act someone will have to review.
#[test]
fn ops_signatures_carry_no_identity_types() {
    let ops = include_str!("../../src/ops.rs");
    for name in ["ShareActor", "TokenIdentity", "Caller"] {
        assert!(!ops.contains(name), "{name} leaked into ops.rs");
    }
}

// File-scoped shares: a share may carry a chosen subset of the detected delta
// instead of all of it. The selection is filtered in after detection and
// before anything is planned or collected, so every path a share takes -
// a create, a stacked layer, an amend, a preview - sees the same shortened
// change list.

/// A domain with two folders, each holding an engram and a generated folder
/// listing, and a local edit to every one of them. The starting point for the
/// selection scenarios: whatever is chosen, something in another folder is
/// left behind.
async fn two_folders_all_edited(mock: &MockProvider) -> Subscribed {
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", SHARED_INDEXES_MANIFEST),
            ("notes/a.md", b"alpha\n"),
            ("notes/index.md", b"# notes\n"),
            ("guides/g.md", b"guide\n"),
            ("guides/index.md", b"# guides\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(mock, &c1).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    write(&sub.domain_root.join("notes/index.md"), b"# notes, again\n");
    write(&sub.domain_root.join("guides/g.md"), b"guide v2\n");
    write(
        &sub.domain_root.join("guides/index.md"),
        b"# guides, again\n",
    );
    sub
}

/// Shares `sub` carrying exactly `files`, on the stacked path.
async fn share_files(
    mock: &MockProvider,
    sub: &Subscribed,
    files: &[String],
) -> Result<ProposeOutcome, crystalline_remote::error::RemoteError> {
    propose(
        mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            as_proposal: None,
            title: None,
            description: None,
            proposal: None,
            stacks_allowed: true,
            author_login: None,
            files: Some(files),
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
}

/// The paths one recorded proposal proposes, sorted.
fn recorded_paths(state_dir: &Path, number: u64) -> Vec<String> {
    let st = load_state(state_dir);
    let record = st
        .proposals
        .iter()
        .find(|p| p.number == number)
        .expect("the proposal is recorded");
    let mut paths: Vec<String> = record.files.iter().map(|f| f.path.clone()).collect();
    paths.sort();
    paths
}

#[tokio::test]
async fn a_share_of_chosen_files_carries_them_and_their_folders_listing() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let sub = two_folders_all_edited(&mock).await;

    let first = proposed(
        share_files(&mock, &sub, &["notes/a.md".to_string()])
            .await
            .expect("a share of one file should succeed"),
    );

    // Exactly the chosen file and the listing of the folder it lives in: the
    // other folder's engram and its listing stay behind.
    assert_eq!(
        recorded_paths(&sub.state_dir, first.number),
        vec!["notes/a.md".to_string(), "notes/index.md".to_string()]
    );
    let branch_commit = mock.branch_commit(&first.branch).unwrap();
    let tree = mock.commit_tree(&branch_commit).unwrap();
    assert_eq!(tree.get("notes/a.md"), Some(&b"alpha v2\n".to_vec()));
    assert_eq!(
        tree.get("guides/g.md"),
        Some(&b"guide\n".to_vec()),
        "an unselected file keeps the origin's content in the proposed tree"
    );
    assert_eq!(
        tree.get("guides/index.md"),
        Some(&b"# guides\n".to_vec()),
        "another folder's listing does not ride along"
    );

    // What was left out is simply still unshared: the next share carries it.
    let second = proposed(
        propose(
            &mock,
            &spec(),
            &sub.domain_root,
            "eng",
            &sub.state_dir,
            ShareOptions {
                stacks_allowed: true,
                ..ShareOptions::default()
            },
        )
        .await
        .expect("the rest is still there to share"),
    );
    assert_eq!(
        recorded_paths(&sub.state_dir, second.number),
        vec!["guides/g.md".to_string(), "guides/index.md".to_string()]
    );
}

#[tokio::test]
async fn a_share_naming_a_file_that_is_not_a_change_refuses_naming_it() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let sub = two_folders_all_edited(&mock).await;

    let err = share_files(
        &mock,
        &sub,
        &[
            "notes/a.md".to_string(),
            "notes/ghost.md".to_string(),
            "elsewhere/other.md".to_string(),
        ],
    )
    .await
    .expect_err("a path that is not a change refuses the share");
    let message = err.to_string();
    assert!(
        message.contains("notes/ghost.md") && message.contains("elsewhere/other.md"),
        "every unknown path is named: {message}"
    );
    assert!(
        message.contains("unshared changes"),
        "the refusal says what the paths were measured against: {message}"
    );
    assert!(
        message.contains("share preview"),
        "and points at the surface that lists the real paths - a status report \
         carries only a count: {message}"
    );

    // Refused before a single provider write: nothing was opened, nothing was
    // pushed, and the domain still has everything to share.
    let writes: Vec<String> = mock
        .calls()
        .into_iter()
        .filter(|c| is_write_call(c))
        .collect();
    assert!(writes.is_empty(), "{writes:?}");
    assert!(load_state(&sub.state_dir).proposals.is_empty());
}

#[tokio::test]
async fn a_share_whose_selection_is_empty_has_nothing_to_share() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let sub = two_folders_all_edited(&mock).await;

    let outcome = share_files(&mock, &sub, &[])
        .await
        .expect("an empty selection is an answer, not an error");
    assert!(
        matches!(outcome, ProposeOutcome::NothingToShare { .. }),
        "{outcome:?}"
    );
    assert!(load_state(&sub.state_dir).proposals.is_empty());
}

#[tokio::test]
async fn an_amend_with_a_selection_carries_only_the_chosen_fresh_work() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;

    // Two pieces of fresh work standing on the layer, one of them chosen.
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    write(&sub.domain_root.join("guides/g.md"), b"guide\n");
    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            proposal: Some(first.number),
            stacks_allowed: true,
            files: Some(&["notes/b.md".to_string()]),
            ..ShareOptions::default()
        },
    )
    .await
    .expect("an amend carrying one file should succeed");
    let report = updated(outcome);
    assert_eq!(report.number, first.number);

    assert_eq!(
        recorded_paths(&sub.state_dir, first.number),
        vec!["notes/a.md".to_string(), "notes/b.md".to_string()],
        "the layer's own work plus the chosen fresh file, and nothing else"
    );
    let branch_commit = mock.branch_commit(&first.branch).unwrap();
    let tree = mock.commit_tree(&branch_commit).unwrap();
    assert!(
        !tree.contains_key("guides/g.md"),
        "the unchosen fresh file stays out of the amended layer"
    );
}

#[tokio::test]
async fn a_preview_plans_the_selection_rather_than_the_whole_delta() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let sub = two_folders_all_edited(&mock).await;

    let chosen = ["guides/g.md".to_string()];
    let plan = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            stacks_allowed: true,
            files: Some(&chosen),
            ..ShareOptions::default()
        },
    )
    .await
    .expect("a preview of a selection should plan it");

    assert!(
        matches!(plan.action, PlannedAction::Create),
        "{:?}",
        plan.action
    );
    let mut paths: Vec<&str> = plan.changes.changes.iter().map(|c| c.path()).collect();
    paths.sort();
    assert_eq!(paths, vec!["guides/g.md", "guides/index.md"]);

    // And an empty one plans nothing at all, the same answer the share gives.
    let nothing = propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            stacks_allowed: true,
            files: Some(&[]),
            ..ShareOptions::default()
        },
    )
    .await
    .expect("an empty selection previews as nothing to share");
    assert!(
        matches!(nothing.action, PlannedAction::NothingToShare),
        "{:?}",
        nothing.action
    );
}

// A directory whose case was tidied up locally, with an edit inside it. The
// base snapshot still holds the old spelling, so the change is reported at
// that spelling - a path this working tree does not contain. On a
// case-sensitive filesystem the share has to read the file that IS there, or
// it dies with a bare "No such file or directory" naming a path the user
// cannot see; on a case-insensitive one the reported path happens to open the
// file, which is why this needs a case-sensitive volume (or a Linux CI leg) to
// mean anything. Either way the proposal must carry the spelling the
// repository already knows, never a rename no teammate's checkout can hold.
#[tokio::test]
async fn a_case_only_directory_rename_shares_at_the_recorded_spelling() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            (
                "Platform.Components.Common/CustomHeaderModule.md",
                b"header module\n",
            ),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    std::fs::remove_dir_all(sub.domain_root.join("Platform.Components.Common")).unwrap();
    write(
        &sub.domain_root
            .join("platform.components.common/CustomHeaderModule.md"),
        b"header module, revised\n",
    );

    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .expect("a case-only rename must not break the read behind the share");
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };

    assert_eq!(
        report.updated,
        vec!["Platform.Components.Common/CustomHeaderModule.md".to_string()]
    );
    assert!(report.added.is_empty(), "{:?}", report.added);
    assert!(report.deleted.is_empty(), "{:?}", report.deleted);

    let record = load_state(&sub.state_dir)
        .proposals
        .into_iter()
        .find(|p| p.number == report.number)
        .expect("the proposal is recorded");
    let paths: Vec<String> = record.files.iter().map(|f| f.path.clone()).collect();
    assert_eq!(
        paths,
        vec!["Platform.Components.Common/CustomHeaderModule.md".to_string()],
        "the edited bytes travel upstream under the name the repository knows"
    );
}

// The same rename, shared by name. A selection is checked against the delta,
// which is reported at the base snapshot's spelling - so a person typing what
// `ls` shows them would have their own file refused. Both spellings select it,
// and both resolve to the one the repository knows; a path that is neither is
// still refused by name.
#[tokio::test]
async fn a_case_folded_change_can_be_selected_by_either_spelling() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            (
                "Platform.Components.Common/CustomHeaderModule.md",
                b"header module\n",
            ),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    std::fs::remove_dir_all(sub.domain_root.join("Platform.Components.Common")).unwrap();
    write(
        &sub.domain_root
            .join("platform.components.common/CustomHeaderModule.md"),
        b"header module, revised\n",
    );

    let typo = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            files: Some(&["platform.components.common/Nothing.md".to_string()]),
            ..ShareOptions::default()
        },
    )
    .await;
    assert!(
        matches!(&typo, Err(e) if e.to_string().contains("platform.components.common/Nothing.md")),
        "a path that is neither spelling is still refused by name: {typo:?}"
    );

    let outcome = propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            // The spelling on disk, which is the only one this working tree
            // can show a person.
            files: Some(&["platform.components.common/CustomHeaderModule.md".to_string()]),
            ..ShareOptions::default()
        },
    )
    .await
    .expect("the spelling the user can see selects the change");
    let report = match outcome {
        ProposeOutcome::Proposed(r) => r,
        other => panic!("expected Proposed, got {other:?}"),
    };
    assert_eq!(
        report.updated,
        vec!["Platform.Components.Common/CustomHeaderModule.md".to_string()],
        "and it travels upstream under the name the repository knows"
    );
}

// --- issue 113: pull requests based on a merged share branch ------------------

/// Merges proposal `number` the way the forge does: the tracked branch moves
/// onto the head of `branch` and the proposal reads merged.
fn merge_into_main(mock: &MockProvider, number: u64, branch: &str) {
    let head = mock.branch_commit(branch).expect("the layer's head");
    mock.set_branch("main", &head);
    mock.set_proposal_state(number, ProposalState::Merged);
}

#[tokio::test]
async fn a_merged_share_moves_a_hand_made_pull_request_onto_main_before_its_branch_goes() {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first) = shared_once(&mock).await;
    let hand = stacked_layer(&mock, "big-change", &first.branch).await;
    merge_into_main(&mock, first.number, &first.branch);

    let before = mock.calls().len();
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    let delta = mock.calls().split_off(before);

    let moved = call_at(&delta, &format!("update_proposal_base:{hand}:main"));
    let deleted = call_at(&delta, &format!("delete_branch:{}", first.branch));
    assert!(moved < deleted, "moved first, deleted after: {delta:?}");
    let request = mock.proposal_request(hand).unwrap();
    assert_eq!(request.base_branch, "main");
    assert_eq!(request.title, "share big-change", "the title is untouched");
    assert_eq!(request.body, "one layer", "and so is the body");
    assert_eq!(
        Provider::proposal_state(&mock, &spec(), hand)
            .await
            .unwrap(),
        ProposalState::Open,
        "the hand-made pull request survived"
    );
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
}

#[tokio::test]
async fn a_failed_retarget_keeps_the_branch_and_the_next_sync_finishes_it() {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first) = shared_once(&mock).await;
    let hand = stacked_layer(&mock, "big-change", &first.branch).await;
    mock.fail_update_proposal(hand);
    merge_into_main(&mock, first.number, &first.branch);

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(
        !mock
            .calls()
            .contains(&format!("delete_branch:{}", first.branch)),
        "{:?}",
        mock.calls()
    );
    assert!(
        mock.branch_commit(&first.branch).is_some(),
        "the branch stays"
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(state.retire_queue.len(), 1);
    let kept = state.retire_queue[0]
        .kept
        .as_ref()
        .expect("kept, with a reason");
    assert_eq!(kept.blocked_by, Some(hand));
    assert!(
        kept.reason.contains("injected update failure"),
        "{}",
        kept.reason
    );

    let report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert_eq!(report.kept_branches.len(), 1);
    assert_eq!(
        report.kept_branches[0].kept_message().unwrap(),
        format!(
            "Branch {} is kept: pull request #{hand} is based on it and could not be moved to main. The next sync tries again.",
            first.branch
        )
    );

    mock.heal_update_proposal(hand);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", first.branch))
    );
    assert_eq!(mock.proposal_request(hand).unwrap().base_branch, "main");
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
    let report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert!(report.kept_branches.is_empty());
}

#[tokio::test]
async fn a_failed_listing_keeps_every_queued_branch() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.fail_open_proposals();
    merge_into_main(&mock, first.number, &first.branch);

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(
        !mock
            .calls()
            .contains(&format!("delete_branch:{}", first.branch))
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(
        state.history[0].number, first.number,
        "the merge is still consumed"
    );
    let entry = &state.retire_queue[0];
    assert_eq!(entry.kept.as_ref().unwrap().blocked_by, None);
    assert_eq!(
        entry.kept_message().unwrap(),
        format!(
            "Branch {} is kept: the open pull requests could not be listed. The next sync tries again.",
            first.branch
        )
    );
}

#[tokio::test]
async fn nothing_queued_means_no_listing_on_a_quiet_pull() {
    let mock = MockProvider::new();
    let (sub, _first) = shared_once(&mock).await;
    let before = mock.calls().len();
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.contains(&"list_open_proposals".to_string()),
        "{delta:?}"
    );
}

#[tokio::test]
async fn a_stacked_merge_moves_the_hand_made_pull_request_and_leaves_the_forge_its_own_layers() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let hand = stacked_layer(&mock, "big-change", &layers[0].branch).await;
    merge_into_main(&mock, layers[0].number, &layers[0].branch);

    let before = mock.calls().len();
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    let delta = mock.calls().split_off(before);

    call_at(&delta, &format!("update_proposal_base:{hand}:main"));
    call_at(&delta, &format!("delete_branch:{}", layers[0].branch));
    assert!(
        !delta
            .iter()
            .any(|c| c.starts_with(&format!("update_proposal_base:{}:", layers[1].number))),
        "the forge already moved our own layer: {delta:?}"
    );
    for number in [layers[1].number, layers[2].number, hand] {
        assert_eq!(
            Provider::proposal_state(&mock, &spec(), number)
                .await
                .unwrap(),
            ProposalState::Open,
            "#{number} survived"
        );
    }
}

#[tokio::test]
async fn a_middle_layer_merged_into_the_layer_below_sends_its_pull_requests_there() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let hand = stacked_layer(&mock, "big-change", &layers[1].branch).await;
    // Merged on the forge; the trunk did not move, so the pull settles up to
    // date and consumes it there.
    mock.set_proposal_state(layers[1].number, ProposalState::Merged);

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert_eq!(
        mock.proposal_request(hand).unwrap().base_branch,
        layers[0].branch
    );
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", layers[1].branch))
    );
}

#[tokio::test]
async fn a_share_preview_leaves_merged_branches_and_pull_requests_alone() {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first) = shared_once(&mock).await;
    let hand = stacked_layer(&mock, "big-change", &first.branch).await;
    merge_into_main(&mock, first.number, &first.branch);

    let before = mock.calls().len();
    propose_preview(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    let delta = mock.calls().split_off(before);

    assert!(
        !delta.iter().any(|c| is_write_call(c)),
        "a preview writes nothing: {delta:?}"
    );
    assert!(
        !delta.contains(&"list_open_proposals".to_string()),
        "{delta:?}"
    );
    assert!(
        mock.branch_commit(&first.branch).is_some(),
        "the branch stays"
    );
    assert_eq!(
        mock.proposal_request(hand).unwrap().base_branch,
        first.branch
    );
    // The merge is consumed and its branch queued, untouched, for later.
    let state = load_state(&sub.state_dir);
    assert_eq!(state.history[0].number, first.number);
    assert_eq!(state.retire_queue.len(), 1);
    assert_eq!(state.retire_queue[0].kept, None);

    // The next sync does the cleanup.
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert_eq!(mock.proposal_request(hand).unwrap().base_branch, "main");
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", first.branch))
    );
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
}

#[tokio::test]
async fn a_pull_request_moved_by_one_entry_is_moved_again_by_the_next_entry_in_the_same_pass() {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first) = shared_once(&mock).await;
    let hand = stacked_layer(&mock, "big-change", &first.branch).await;
    // An older share merged into this one's branch in an earlier pull and
    // kept there: its branch is queued with `onto` = this share's branch,
    // and a pull request still stands on it.
    let older = stacked_layer(&mock, "crystalline/share-older", &first.branch).await;
    mock.set_proposal_state(older, ProposalState::Merged);
    let on_top = stacked_layer(&mock, "on-top", "crystalline/share-older").await;
    let mut state = load_state(&sub.state_dir);
    state.retire_queue.push(QueuedBranch {
        number: older,
        branch: "crystalline/share-older".to_string(),
        onto: first.branch.clone(),
        why: RetireWhy::Merged,
        kept: None,
    });
    state.save(&sub.state_dir).unwrap();
    merge_into_main(&mock, first.number, &first.branch);

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    // `on-top` went share-older -> this share's branch -> main in one pass,
    // so neither deletion closed it.
    assert_eq!(mock.proposal_request(on_top).unwrap().base_branch, "main");
    assert_eq!(
        Provider::proposal_state(&mock, &spec(), on_top)
            .await
            .unwrap(),
        ProposalState::Open
    );
    assert_eq!(mock.proposal_request(hand).unwrap().base_branch, "main");
}

#[tokio::test]
async fn a_re_baselining_pull_moves_a_hand_made_pull_request_before_the_branch_goes() {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first) = shared_once(&mock).await;
    let hand = stacked_layer(&mock, "big-change", &first.branch).await;
    // The share merged while the trunk this domain records was rewritten out
    // of existence, so the compare answers 404 and the pull re-baselines.
    let mut state = load_state(&sub.state_dir);
    state.base_commit = "ghost-commit".to_string();
    state.save(&sub.state_dir).unwrap();
    mock.gc_commit("ghost-commit");
    merge_into_main(&mock, first.number, &first.branch);

    let before = mock.calls().len();
    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    let delta = mock.calls().split_off(before);

    assert!(report.re_baselined, "{report:?}");
    let moved = call_at(&delta, &format!("update_proposal_base:{hand}:main"));
    let deleted = call_at(&delta, &format!("delete_branch:{}", first.branch));
    assert!(moved < deleted, "moved first, deleted after: {delta:?}");
    assert_eq!(
        Provider::proposal_state(&mock, &spec(), hand)
            .await
            .unwrap(),
        ProposalState::Open,
        "the hand-made pull request survived"
    );
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
}

#[tokio::test]
async fn a_kept_branch_follows_its_target_when_that_branch_is_retired() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let (bottom, middle) = (&layers[0], &layers[1]);
    let hand = stacked_layer(&mock, "big-change", &middle.branch).await;
    mock.fail_update_proposal(hand);

    // The middle layer merges into the bottom one; its pull request cannot
    // be moved, so the middle branch is kept, bound for the bottom branch.
    mock.set_proposal_state(middle.number, ProposalState::Merged);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    let state = load_state(&sub.state_dir);
    assert_eq!(state.retire_queue.len(), 1);
    assert_eq!(state.retire_queue[0].onto, bottom.branch);
    assert!(state.retire_queue[0].kept.is_some());

    // The bottom layer merges and its branch is retired: the kept entry now
    // goes where the bottom branch went, and reads as queued, not kept, so no
    // message names the branch that is gone.
    merge_into_main(&mock, bottom.number, &bottom.branch);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", bottom.branch))
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(state.retire_queue.len(), 1, "{:?}", state.retire_queue);
    let entry = &state.retire_queue[0];
    assert_eq!(entry.branch, middle.branch);
    assert_eq!(entry.onto, "main", "the target followed the retired branch");
    assert_eq!(entry.kept, None, "re-evaluated on the next pass");
    let report = status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(&mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert!(
        report.kept_branches.is_empty(),
        "{:?}",
        report.kept_branches
    );

    // The next sync finishes it without anybody acting.
    mock.heal_update_proposal(hand);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert_eq!(mock.proposal_request(hand).unwrap().base_branch, "main");
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", middle.branch))
    );
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
}

// --- issue 114: every share-branch deletion goes through one retire queue -----

/// The one queued entry for `branch`, or a panic naming the queue.
fn queued<'a>(state: &'a OriginState, branch: &str) -> &'a QueuedBranch {
    state
        .retire_queue
        .iter()
        .find(|entry| entry.branch == branch)
        .unwrap_or_else(|| panic!("{branch} is not queued: {:?}", state.retire_queue))
}

/// What kept `entry`, as `(kind, blocked_by)`.
fn kept_as(entry: &QueuedBranch) -> Option<(KeptKind, Option<u64>)> {
    entry.kept.as_ref().map(|kept| (kept.kind, kept.blocked_by))
}

/// Declines `declined` on the forge, lets a pull see it, and shares again,
/// which supersedes it.
async fn decline_and_share_again(mock: &MockProvider, sub: &Subscribed, declined: u64) {
    mock.set_proposal_state(declined, ProposalState::Declined);
    pull(mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    write(&sub.domain_root.join("notes/next.md"), b"the next share\n");
    propose(
        mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
}

async fn sync(mock: &MockProvider, sub: &Subscribed) {
    pull(mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
}

async fn kept_messages(mock: &MockProvider, sub: &Subscribed) -> Vec<String> {
    status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(mock),
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap()
    .kept_branches
    .iter()
    .filter_map(QueuedBranch::kept_message)
    .collect()
}

#[tokio::test]
async fn a_declined_share_keeps_its_branch_while_a_pull_request_is_based_on_it() {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first) = shared_once(&mock).await;
    let suggestion = stacked_layer(&mock, "suggest-60", &first.branch).await;
    decline_and_share_again(&mock, &sub, first.number).await;

    let calls = mock.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with(&format!("update_proposal_base:{suggestion}:"))),
        "a declined share's pull requests are never moved: {calls:?}"
    );
    assert!(
        !calls.contains(&format!("delete_branch:{}", first.branch)),
        "{calls:?}"
    );
    let state = load_state(&sub.state_dir);
    let entry = queued(&state, &first.branch);
    assert_eq!(entry.why, RetireWhy::Declined);
    assert_eq!(entry.onto, "main");
    assert_eq!(kept_as(entry), Some((KeptKind::Base, Some(suggestion))));
    assert_eq!(
        kept_messages(&mock, &sub).await,
        vec![format!(
            "Branch {} is kept: pull request #{suggestion} is based on it. The share was declined, so Crystalline does not move the pull request. Once it is closed or moved, the next sync deletes the branch.",
            first.branch
        )]
    );
    assert_eq!(
        Provider::proposal_state(&mock, &spec(), suggestion)
            .await
            .unwrap(),
        ProposalState::Open
    );

    mock.set_proposal_state(suggestion, ProposalState::Declined);
    sync(&mock, &sub).await;
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", first.branch))
    );
    assert!(
        load_state(&sub.state_dir)
            .retire_queue
            .iter()
            .all(|entry| entry.branch != first.branch)
    );
}

#[tokio::test]
async fn a_withdrawn_share_keeps_its_branch_while_a_pull_request_is_based_on_it() {
    // The plain path.
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first) = shared_once(&mock).await;
    let suggestion = stacked_layer(&mock, "suggest-60", &first.branch).await;
    withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    let calls = mock.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with(&format!("update_proposal_base:{suggestion}:"))),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&format!("delete_branch:{}", first.branch)),
        "{calls:?}"
    );
    let state = load_state(&sub.state_dir);
    let entry = queued(&state, &first.branch);
    assert_eq!(
        (entry.why, entry.onto.as_str()),
        (RetireWhy::Withdrawn, "main")
    );
    assert_eq!(kept_as(entry), Some((KeptKind::Base, Some(suggestion))));
    assert_eq!(
        entry.kept_message().unwrap(),
        format!(
            "Branch {} is kept: pull request #{suggestion} is based on it. The share was withdrawn, so Crystalline does not move the pull request. Once it is closed or moved, the next sync deletes the branch.",
            first.branch
        )
    );

    // The repair path: the middle layer of a stack, a suggestion on it.
    let mock = MockProvider::new();
    mock.enable_stacks();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let suggestion = stacked_layer(&mock, "suggest-61", &layers[1].branch).await;
    stacked_withdraw(&mock, &sub, Some(layers[1].number), false).await;
    assert!(
        !mock
            .calls()
            .contains(&format!("delete_branch:{}", layers[1].branch))
    );
    let state = load_state(&sub.state_dir);
    let entry = queued(&state, &layers[1].branch);
    assert_eq!(entry.why, RetireWhy::Withdrawn);
    assert_eq!(entry.onto, layers[0].branch, "the layer below");
    assert_eq!(kept_as(entry), Some((KeptKind::Base, Some(suggestion))));
}

/// M32: a layer the forge declined is queued by the repair as declined, with
/// its pull requests belonging on the layer below it. A suggestion based on
/// its branch keeps the branch, so the entry stays to be read.
#[tokio::test]
async fn a_repair_queues_a_declined_layer_as_declined() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let suggestion = stacked_layer(&mock, "suggest-62", &layers[1].branch).await;

    mock.set_proposal_state(layers[1].number, ProposalState::Declined);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert!(
        load_state(&sub.state_dir)
            .retire_queue
            .iter()
            .all(|entry| entry.branch != layers[1].branch),
        "the pull alone queues nothing"
    );
    stacked_withdraw(&mock, &sub, Some(layers[0].number), false).await;

    let state = load_state(&sub.state_dir);
    let entry = queued(&state, &layers[1].branch);
    assert_eq!(entry.why, RetireWhy::Declined);
    assert_eq!(
        entry.onto, layers[0].branch,
        "the layer below, read before the withdraw's first call"
    );
    assert_eq!(kept_as(entry), Some((KeptKind::Base, Some(suggestion))));
}

/// The branch is queued before the revert, so a revert that fails cannot
/// lose it, and a withdraw tried again queues it once.
#[cfg(unix)]
#[tokio::test]
async fn a_withdraw_whose_revert_fails_has_queued_its_branch_and_a_retry_queues_it_once() {
    use std::os::unix::fs::PermissionsExt;
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    let suggestion = stacked_layer(&mock, "suggest-60", &first.branch).await;
    let notes = sub.domain_root.join("notes");
    let mode = |path: &Path, bits| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap()
    };
    mode(&notes.join("a.md"), 0o444);
    mode(&notes, 0o555);
    let failed = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        true,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await;
    mode(&notes, 0o755);
    mode(&notes.join("a.md"), 0o644);
    let Err(_) = failed else {
        eprintln!("skipped: the revert could write through read-only modes (running as root?)");
        return;
    };
    let state = load_state(&sub.state_dir);
    assert_eq!(queued(&state, &first.branch).why, RetireWhy::Withdrawn);

    withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    let state = load_state(&sub.state_dir);
    assert_eq!(
        state
            .retire_queue
            .iter()
            .filter(|entry| entry.branch == first.branch)
            .count(),
        1,
        "{:?}",
        state.retire_queue
    );
    assert_eq!(
        kept_as(queued(&state, &first.branch)),
        Some((KeptKind::Base, Some(suggestion)))
    );
}

/// The stacked withdraw queues the branch before its revert too, so a revert
/// that fails after the repair moved the record to history cannot lose it.
#[cfg(unix)]
#[tokio::test]
async fn a_stacked_withdraw_whose_revert_fails_has_queued_its_branch() {
    use std::os::unix::fs::PermissionsExt;
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, layers) = stacked_three_layers(&mock).await;
    let notes = sub.domain_root.join("notes");
    let mode = |path: &Path, bits| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap()
    };
    mode(&notes, 0o555);
    let failed = withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(layers[1].number),
        true,
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await;
    mode(&notes, 0o755);
    let Err(_) = failed else {
        eprintln!("skipped: the revert could write through read-only modes (running as root?)");
        return;
    };
    let state = load_state(&sub.state_dir);
    let entry = queued(&state, &layers[1].branch);
    assert_eq!(entry.why, RetireWhy::Withdrawn);
    assert_eq!(entry.onto, layers[0].branch, "the layer below");
}

#[tokio::test]
async fn a_merged_share_keeps_its_branch_while_a_pull_request_comes_from_it() {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first) = shared_once(&mock).await;
    mock.open_pull_request(70, &first.branch, Some("team/knowledge"), "release-1.2");
    merge_into_main(&mock, first.number, &first.branch);
    sync(&mock, &sub).await;

    let calls = mock.calls();
    assert!(
        !calls.contains(&format!("delete_branch:{}", first.branch)),
        "{calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("update_proposal_base:70:")),
        "a head cannot be moved: {calls:?}"
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(
        kept_as(queued(&state, &first.branch)),
        Some((KeptKind::Head, Some(70)))
    );
    assert_eq!(
        kept_messages(&mock, &sub).await,
        vec![format!(
            "Branch {} is kept: pull request #70 comes from it.",
            first.branch
        )]
    );
    assert_eq!(
        Provider::proposal_state(&mock, &spec(), 70).await.unwrap(),
        ProposalState::Open
    );

    mock.set_proposal_state(70, ProposalState::Declined);
    sync(&mock, &sub).await;
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", first.branch))
    );
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
}

#[tokio::test]
async fn a_fork_pull_request_with_the_same_branch_name_does_not_keep_the_branch() {
    for head_repo in [Some("fork/knowledge"), None] {
        let mock = MockProvider::new();
        let (sub, first) = shared_once(&mock).await;
        mock.open_pull_request(70, &first.branch, head_repo, "main");
        merge_into_main(&mock, first.number, &first.branch);
        sync(&mock, &sub).await;
        assert!(
            mock.calls()
                .contains(&format!("delete_branch:{}", first.branch)),
            "{head_repo:?}: {:?}",
            mock.calls()
        );
        assert!(load_state(&sub.state_dir).retire_queue.is_empty());
    }
}

#[tokio::test]
async fn a_head_repo_in_other_letter_case_still_counts_as_ours() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.open_pull_request(70, &first.branch, Some("Team/Knowledge"), "release-1.2");
    merge_into_main(&mock, first.number, &first.branch);
    sync(&mock, &sub).await;
    assert_eq!(
        kept_as(queued(&load_state(&sub.state_dir), &first.branch)),
        Some((KeptKind::Head, Some(70)))
    );
}

/// A merged entry `share-old` bound for `share-mid`, with a hand-made pull
/// request on `share-old` whose move always fails. Returns that pull request.
async fn merged_entry_bound_for_share_mid(mock: &MockProvider, sub: &Subscribed) -> u64 {
    let old = stacked_layer(mock, "crystalline/share-old", "main").await;
    mock.set_proposal_state(old, ProposalState::Merged);
    let mid = stacked_layer(mock, "crystalline/share-mid", "main").await;
    mock.set_proposal_state(mid, ProposalState::Declined);
    let hand = stacked_layer(mock, "big-change", "crystalline/share-old").await;
    mock.fail_update_proposal(hand);
    let mut state = load_state(&sub.state_dir);
    state.retire_queue.push(QueuedBranch {
        number: old,
        branch: "crystalline/share-old".to_string(),
        onto: "crystalline/share-mid".to_string(),
        why: RetireWhy::Merged,
        kept: None,
    });
    state.save(&sub.state_dir).unwrap();
    hand
}

#[tokio::test]
async fn a_kept_move_whose_target_is_gone_stops_retrying() {
    let mock = MockProvider::new();
    let (sub, _first) = shared_once(&mock).await;
    let hand = merged_entry_bound_for_share_mid(&mock, &sub).await;
    sync(&mock, &sub).await;
    assert_eq!(
        kept_as(queued(&load_state(&sub.state_dir), "crystalline/share-old")),
        Some((KeptKind::Base, Some(hand))),
        "the target still exists: the ordinary kept notice"
    );

    mock.delete_branch_by_hand("crystalline/share-mid");
    let before = mock.calls().len();
    sync(&mock, &sub).await;
    let delta = mock.calls().split_off(before);
    let moved = call_at(
        &delta,
        &format!("update_proposal_base:{hand}:crystalline/share-mid"),
    );
    let probed = call_at(&delta, "branch_ref:crystalline/share-mid");
    assert!(moved < probed, "{delta:?}");
    let state = load_state(&sub.state_dir);
    let entry = queued(&state, "crystalline/share-old");
    assert_eq!(kept_as(entry), Some((KeptKind::TargetGone, Some(hand))));
    assert_eq!(
        entry.kept_message().unwrap(),
        format!(
            "Branch crystalline/share-old is kept: pull request #{hand} is based on it and could not be moved to crystalline/share-mid, because that branch no longer exists. Move or close pull request #{hand} by hand."
        )
    );

    let before = mock.calls().len();
    sync(&mock, &sub).await;
    let delta = mock.calls().split_off(before);
    assert!(
        !delta.iter().any(|c| c.starts_with("update_proposal")),
        "no retry once the target is gone: {delta:?}"
    );
    assert_eq!(
        kept_as(queued(&load_state(&sub.state_dir), "crystalline/share-old")),
        Some((KeptKind::TargetGone, Some(hand)))
    );

    mock.set_proposal_state(hand, ProposalState::Declined);
    sync(&mock, &sub).await;
    assert!(
        mock.calls()
            .contains(&"delete_branch:crystalline/share-old".to_string())
    );
}

#[tokio::test]
async fn a_temporary_delete_failure_retries_quietly() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.fail_delete_branch(&first.branch, 503, "Service Unavailable");
    merge_into_main(&mock, first.number, &first.branch);
    sync(&mock, &sub).await;
    let calls = mock.calls();
    call_at(&calls, &format!("delete_branch:{}", first.branch));
    call_at(&calls, &format!("branch_ref:{}", first.branch));
    let state = load_state(&sub.state_dir);
    assert_eq!(queued(&state, &first.branch).kept, None, "no notice");
    assert!(kept_messages(&mock, &sub).await.is_empty());

    mock.heal_delete_branch(&first.branch);
    sync(&mock, &sub).await;
    assert!(mock.branch_commit(&first.branch).is_none(), "deleted");
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
}

#[tokio::test]
async fn a_refused_delete_is_named_and_only_probed_after() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.fail_delete_branch(&first.branch, 422, "Reference update failed");
    merge_into_main(&mock, first.number, &first.branch);
    sync(&mock, &sub).await;
    let state = load_state(&sub.state_dir);
    let entry = queued(&state, &first.branch);
    assert_eq!(kept_as(entry), Some((KeptKind::DeleteRefused, None)));
    assert_eq!(
        entry.kept.as_ref().unwrap().reason,
        "GitHub returned an unexpected answer (status 422): Reference update failed"
    );
    assert_eq!(
        kept_messages(&mock, &sub).await,
        vec![format!(
            "Branch {} could not be deleted: GitHub returned an unexpected answer (status 422): Reference update failed. Delete it by hand.",
            first.branch
        )]
    );

    let before = mock.calls().len();
    sync(&mock, &sub).await;
    let delta = mock.calls().split_off(before);
    call_at(&delta, &format!("branch_ref:{}", first.branch));
    assert!(
        !delta.contains(&format!("delete_branch:{}", first.branch)),
        "never sent again: {delta:?}"
    );

    mock.delete_branch_by_hand(&first.branch);
    sync(&mock, &sub).await;
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
    assert!(kept_messages(&mock, &sub).await.is_empty());
}

/// A failed listing names itself on every entry except one whose notice is
/// about the branch itself: a refused delete stays refused.
#[tokio::test]
async fn a_failed_listing_leaves_a_refused_delete_notice_as_it_was() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.fail_delete_branch(&first.branch, 422, "Reference update failed");
    merge_into_main(&mock, first.number, &first.branch);
    sync(&mock, &sub).await;
    let before = queued(&load_state(&sub.state_dir), &first.branch).clone();
    mock.fail_open_proposals();
    sync(&mock, &sub).await;
    assert_eq!(
        queued(&load_state(&sub.state_dir), &first.branch),
        &before,
        "the refusal notice is not replaced by the listing one"
    );
}

#[tokio::test]
async fn a_failed_listing_leaves_a_target_gone_notice_as_it_was() {
    let mock = MockProvider::new();
    let (sub, _first) = shared_once(&mock).await;
    let hand = merged_entry_bound_for_share_mid(&mock, &sub).await;
    mock.delete_branch_by_hand("crystalline/share-mid");
    sync(&mock, &sub).await;
    let before = queued(&load_state(&sub.state_dir), "crystalline/share-old").clone();
    assert_eq!(kept_as(&before), Some((KeptKind::TargetGone, Some(hand))));
    mock.fail_open_proposals();
    let count = mock.calls().len();
    sync(&mock, &sub).await;
    let delta = mock.calls().split_off(count);
    assert!(
        !delta.iter().any(|c| c.starts_with("update_proposal")),
        "{delta:?}"
    );
    assert_eq!(
        queued(&load_state(&sub.state_dir), "crystalline/share-old"),
        &before,
        "the target_gone notice is not replaced by the listing one"
    );
}

/// A merged entry `share-old` bound for `onto`, kept by a head pull request
/// #70 so it stays in the queue.
async fn head_kept_entry_bound_for(mock: &MockProvider, sub: &Subscribed, onto: &str) {
    let old = stacked_layer(mock, "crystalline/share-old", "main").await;
    mock.set_proposal_state(old, ProposalState::Merged);
    mock.open_pull_request(
        70,
        "crystalline/share-old",
        Some("team/knowledge"),
        "release-1.2",
    );
    let mut state = load_state(&sub.state_dir);
    state.retire_queue.push(QueuedBranch {
        number: old,
        branch: "crystalline/share-old".to_string(),
        onto: onto.to_string(),
        why: RetireWhy::Merged,
        kept: None,
    });
    state.save(&sub.state_dir).unwrap();
}

#[tokio::test]
async fn a_failed_delete_of_a_branch_already_gone_drops_quietly_and_rewrites() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    head_kept_entry_bound_for(&mock, &sub, &first.branch).await;
    merge_into_main(&mock, first.number, &first.branch);
    mock.delete_branch_by_hand(&first.branch);
    mock.fail_delete_branch(&first.branch, 422, "Reference does not exist");
    sync(&mock, &sub).await;
    let state = load_state(&sub.state_dir);
    assert!(
        state.retire_queue.iter().all(|e| e.branch != first.branch),
        "dropped quietly: {:?}",
        state.retire_queue
    );
    let dependent = queued(&state, "crystalline/share-old");
    assert_eq!(dependent.onto, "main", "the rewrite ran");
    assert_eq!(kept_as(dependent), Some((KeptKind::Head, Some(70))));
}

#[tokio::test]
async fn a_failed_delete_never_rewrites_other_entries() {
    for status in [422, 503] {
        let mock = MockProvider::new();
        let (sub, first) = shared_once(&mock).await;
        head_kept_entry_bound_for(&mock, &sub, &first.branch).await;
        merge_into_main(&mock, first.number, &first.branch);
        mock.fail_delete_branch(&first.branch, status, "no");
        sync(&mock, &sub).await;
        let state = load_state(&sub.state_dir);
        assert_eq!(
            queued(&state, "crystalline/share-old").onto,
            first.branch,
            "{status}: the branch is still there"
        );
    }
}

/// share-1 (ours, open), share-2 merged into it, and a hand-made pull request
/// on share-2. Returns the subscription, share-1 and share-2's number.
async fn merged_layer_over_share_one(
    mock: &MockProvider,
) -> (Subscribed, crystalline_remote::ops::ProposeReport, u64) {
    let (sub, first) = shared_once(mock).await;
    let second = stacked_layer(mock, "crystalline/share-2", &first.branch).await;
    mock.set_proposal_state(second, ProposalState::Merged);
    (sub, first, second)
}

fn merged_share_two(second: u64, onto: &str) -> QueuedBranch {
    QueuedBranch {
        number: second,
        branch: "crystalline/share-2".to_string(),
        onto: onto.to_string(),
        why: RetireWhy::Merged,
        kept: None,
    }
}

#[tokio::test]
async fn a_withdrawn_target_is_kept_while_a_move_waits_for_it() {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first, second) = merged_layer_over_share_one(&mock).await;
    let hand = stacked_layer(&mock, "big-change", "crystalline/share-2").await;
    mock.fail_update_proposal(hand);
    let mut state = load_state(&sub.state_dir);
    state
        .retire_queue
        .push(merged_share_two(second, &first.branch));
    state.save(&sub.state_dir).unwrap();

    withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert!(
        !mock
            .calls()
            .contains(&format!("delete_branch:{}", first.branch)),
        "{:?}",
        mock.calls()
    );
    let state = load_state(&sub.state_dir);
    let withdrawn = queued(&state, &first.branch);
    assert_eq!(kept_as(withdrawn), Some((KeptKind::Awaited, Some(hand))));
    assert_eq!(
        withdrawn.kept_message().unwrap(),
        format!(
            "Branch {} is kept: pull request #{hand} is still to move onto it.",
            first.branch
        )
    );
    assert_eq!(queued(&state, "crystalline/share-2").onto, first.branch);

    mock.set_proposal_state(hand, ProposalState::Declined);
    sync(&mock, &sub).await;
    let calls = mock.calls();
    call_at(&calls, "delete_branch:crystalline/share-2");
    call_at(&calls, &format!("delete_branch:{}", first.branch));
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
}

/// A withdrawn target is deleted once nothing waits for it, but the merged
/// entry bound for it keeps pointing at it: its commits are nowhere else, so a
/// pull request opened later on the merged branch is never moved to `main`,
/// past commits it never proposed. Its move fails and it is kept as
/// `target_gone`, for a person to move or close.
#[tokio::test]
async fn a_kept_entry_never_follows_a_withdrawn_target_it_was_bound_for() {
    let mock = MockProvider::new();
    let (sub, first, second) = merged_layer_over_share_one(&mock).await;
    mock.open_pull_request(
        70,
        "crystalline/share-2",
        Some("team/knowledge"),
        "release-1.2",
    );
    let mut state = load_state(&sub.state_dir);
    state
        .retire_queue
        .push(merged_share_two(second, &first.branch));
    state.save(&sub.state_dir).unwrap();

    withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", first.branch))
    );
    let state = load_state(&sub.state_dir);
    let merged = queued(&state, "crystalline/share-2");
    assert_eq!(
        merged.onto, first.branch,
        "a withdrawn share's onto is never passed on"
    );
    assert_eq!(kept_as(merged), Some((KeptKind::Head, Some(70))));

    // Later a pull request is opened on share-2, and #70 closes. The move to
    // the gone share-1 fails; nothing is ever sent to main.
    mock.open_pull_request(
        80,
        "suggest-80",
        Some("team/knowledge"),
        "crystalline/share-2",
    );
    mock.fail_update_proposal(80);
    mock.set_proposal_state(70, ProposalState::Declined);
    sync(&mock, &sub).await;
    sync(&mock, &sub).await;
    let calls = mock.calls();
    assert!(
        !calls.contains(&"update_proposal_base:80:main".to_string()),
        "{calls:?}"
    );
    call_at(&calls, &format!("update_proposal_base:80:{}", first.branch));
    let state = load_state(&sub.state_dir);
    let merged = queued(&state, "crystalline/share-2");
    assert_eq!(merged.onto, first.branch);
    assert_eq!(kept_as(merged), Some((KeptKind::TargetGone, Some(80))));
    assert_eq!(
        merged.kept_message().unwrap(),
        format!(
            "Branch crystalline/share-2 is kept: pull request #80 is based on it and could not be moved to {}, because that branch no longer exists. Move or close pull request #80 by hand.",
            first.branch
        )
    );
    assert_eq!(
        Provider::proposal_state(&mock, &spec(), 80).await.unwrap(),
        ProposalState::Open
    );
}

/// The declined twin of the test above: a declined target is deleted once
/// nothing waits for it, and the merged entry bound for it keeps pointing at
/// it, since a declined share's commits are nowhere else either.
#[tokio::test]
async fn a_kept_entry_never_follows_a_declined_target_it_was_bound_for() {
    let mock = MockProvider::new();
    let (sub, first, second) = merged_layer_over_share_one(&mock).await;
    mock.open_pull_request(
        70,
        "crystalline/share-2",
        Some("team/knowledge"),
        "release-1.2",
    );
    let mut state = load_state(&sub.state_dir);
    state
        .retire_queue
        .push(merged_share_two(second, &first.branch));
    state.save(&sub.state_dir).unwrap();

    decline_and_share_again(&mock, &sub, first.number).await;
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", first.branch))
    );
    let state = load_state(&sub.state_dir);
    let merged = queued(&state, "crystalline/share-2");
    assert_eq!(
        merged.onto, first.branch,
        "a declined share's onto is never passed on"
    );
    assert_eq!(kept_as(merged), Some((KeptKind::Head, Some(70))));

    // Later a pull request is opened on share-2, and #70 closes. The move to
    // the gone share-1 fails; nothing is ever sent to main.
    mock.open_pull_request(
        80,
        "suggest-80",
        Some("team/knowledge"),
        "crystalline/share-2",
    );
    mock.fail_update_proposal(80);
    mock.set_proposal_state(70, ProposalState::Declined);
    sync(&mock, &sub).await;
    sync(&mock, &sub).await;
    let calls = mock.calls();
    assert!(
        !calls.contains(&"update_proposal_base:80:main".to_string()),
        "{calls:?}"
    );
    call_at(&calls, &format!("update_proposal_base:80:{}", first.branch));
    let state = load_state(&sub.state_dir);
    let merged = queued(&state, "crystalline/share-2");
    assert_eq!(merged.onto, first.branch);
    assert_eq!(kept_as(merged), Some((KeptKind::TargetGone, Some(80))));
}

/// A declined entry bound for a merged layer takes the layer's `onto` when the
/// layer's branch goes, and its own `base` notice stays: it is about a pull
/// request on the declined branch, not about the old target.
#[tokio::test]
async fn a_declined_entry_keeps_its_notice_when_its_target_goes() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    let declined = stacked_layer(&mock, "crystalline/share-d", &first.branch).await;
    mock.set_proposal_state(declined, ProposalState::Declined);
    let suggestion = stacked_layer(&mock, "suggest-60", "crystalline/share-d").await;
    let mut state = load_state(&sub.state_dir);
    state.retire_queue.push(QueuedBranch {
        number: declined,
        branch: "crystalline/share-d".to_string(),
        onto: first.branch.clone(),
        why: RetireWhy::Declined,
        kept: None,
    });
    state.save(&sub.state_dir).unwrap();

    merge_into_main(&mock, first.number, &first.branch);
    sync(&mock, &sub).await;
    call_at(&mock.calls(), &format!("delete_branch:{}", first.branch));
    let state = load_state(&sub.state_dir);
    let entry = queued(&state, "crystalline/share-d");
    assert_eq!(entry.onto, "main", "it took the merged layer's onto");
    assert_eq!(kept_as(entry), Some((KeptKind::Base, Some(suggestion))));
}

/// A merged entry whose delete GitHub refused never moves a pull request
/// again, so one opened on its branch later does not keep the withdrawn
/// target below it.
#[tokio::test]
async fn a_refused_merged_entry_does_not_keep_a_withdrawn_target() {
    let mock = MockProvider::new();
    let (sub, first, second) = merged_layer_over_share_one(&mock).await;
    let hand = stacked_layer(&mock, "big-change", "crystalline/share-2").await;
    let mut state = load_state(&sub.state_dir);
    let mut merged = merged_share_two(second, &first.branch);
    merged.kept = Some(BranchKept {
        blocked_by: None,
        reason: "GitHub returned an unexpected answer (status 422): no".to_string(),
        kind: KeptKind::DeleteRefused,
    });
    state.retire_queue.push(merged);
    state.save(&sub.state_dir).unwrap();

    withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    let calls = mock.calls();
    call_at(&calls, &format!("delete_branch:{}", first.branch));
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with(&format!("update_proposal_base:{hand}:"))),
        "{calls:?}"
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(
        kept_as(queued(&state, "crystalline/share-2")),
        Some((KeptKind::DeleteRefused, None))
    );
    assert!(
        state
            .retire_queue
            .iter()
            .all(|entry| entry.branch != first.branch)
    );
}

#[tokio::test]
async fn a_withdrawn_target_is_kept_while_a_head_kept_entry_still_has_a_move_to_make() {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first, second) = merged_layer_over_share_one(&mock).await;
    mock.open_pull_request(
        70,
        "crystalline/share-2",
        Some("team/knowledge"),
        "release-1.2",
    );
    let hand = stacked_layer(&mock, "big-change", "crystalline/share-2").await;
    let mut state = load_state(&sub.state_dir);
    state
        .retire_queue
        .push(merged_share_two(second, &first.branch));
    state.save(&sub.state_dir).unwrap();

    withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    let calls = mock.calls();
    assert!(
        !calls.contains(&format!("delete_branch:{}", first.branch)),
        "{calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with(&format!("update_proposal_base:{hand}:"))),
        "a head-kept entry moves nothing: {calls:?}"
    );
    let state = load_state(&sub.state_dir);
    let merged = queued(&state, "crystalline/share-2");
    assert_eq!(merged.onto, first.branch);
    assert_eq!(kept_as(merged), Some((KeptKind::Head, Some(70))));
    assert_eq!(
        kept_as(queued(&state, &first.branch)),
        Some((KeptKind::Awaited, Some(hand)))
    );
    assert_eq!(
        Provider::proposal_state(&mock, &spec(), hand)
            .await
            .unwrap(),
        ProposalState::Open
    );
}

/// A withdrawn share-1 and a merged share-2 bound for it, queued in the order
/// given, and a hand-made pull request on share-2 whose move succeeds.
async fn work_the_pair(merged_first: bool) -> (MockProvider, Subscribed, String, u64) {
    let mock = MockProvider::new();
    mock.close_proposals_when_their_base_is_deleted();
    let (sub, first, second) = merged_layer_over_share_one(&mock).await;
    let hand = stacked_layer(&mock, "big-change", "crystalline/share-2").await;
    mock.set_proposal_state(first.number, ProposalState::Declined);
    let withdrawn = QueuedBranch {
        number: first.number,
        branch: first.branch.clone(),
        onto: "main".to_string(),
        why: RetireWhy::Withdrawn,
        kept: None,
    };
    let merged = merged_share_two(second, &first.branch);
    let mut state = load_state(&sub.state_dir);
    state.retire_queue = if merged_first {
        vec![merged, withdrawn]
    } else {
        vec![withdrawn, merged]
    };
    state.save(&sub.state_dir).unwrap();
    sync(&mock, &sub).await;
    (mock, sub, first.branch, hand)
}

#[tokio::test]
async fn the_pass_works_dependents_first() {
    for merged_first in [true, false] {
        let (mock, sub, share_one, hand) = work_the_pair(merged_first).await;
        assert_eq!(
            mock.proposal_request(hand).unwrap().base_branch,
            share_one,
            "{merged_first}: moved onto the branch the merge went into, and no further"
        );
        let calls = mock.calls();
        assert!(
            !calls.contains(&format!("delete_branch:{share_one}")),
            "{merged_first}: {calls:?}"
        );
        call_at(&calls, "delete_branch:crystalline/share-2");
        let state = load_state(&sub.state_dir);
        let withdrawn = queued(&state, &share_one);
        assert_eq!(
            (withdrawn.why, kept_as(withdrawn)),
            (RetireWhy::Withdrawn, Some((KeptKind::Base, Some(hand)))),
            "{merged_first}"
        );
    }
}

/// How many listings one share makes, with a kept entry queued so its own
/// opening pull lists too.
async fn listings_in_a_share(with_declined: bool) -> usize {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    head_kept_entry_bound_for(&mock, &sub, "main").await;
    if with_declined {
        mock.set_proposal_state(first.number, ProposalState::Declined);
        sync(&mock, &sub).await;
    }
    write(&sub.domain_root.join("notes/next.md"), b"the next share\n");
    let before = mock.calls().len();
    propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .unwrap();
    mock.calls()
        .split_off(before)
        .iter()
        .filter(|call| *call == "list_open_proposals")
        .count()
}

#[tokio::test]
async fn a_share_that_supersedes_a_declined_one_lists_twice_and_only_then() {
    assert_eq!(listings_in_a_share(true).await, 2);
    assert_eq!(listings_in_a_share(false).await, 1);
}

#[tokio::test]
async fn a_withdrawn_share_s_own_pull_request_listed_as_open_does_not_keep_its_branch() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    mock.list_as_open_once(first.number);
    withdraw(
        &mock,
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        Some(first.number),
        false,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    assert!(
        mock.calls()
            .contains(&format!("delete_branch:{}", first.branch))
    );
    assert!(load_state(&sub.state_dir).retire_queue.is_empty());
}

// A pull that cannot open one of its targets stops before it changes anything:
// no removal, no write, no base advance. Clearing the cause lets the same pull
// finish.
#[cfg(unix)]
#[tokio::test]
async fn a_pull_that_cannot_open_one_file_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;

    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/d1.md", b"one\n"),
            ("notes/d2.md", b"two\n"),
            ("notes/x.md", b"locked\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/x.md", b"locked, revised upstream\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let locked = sub.domain_root.join("notes/x.md");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&locked).is_ok() {
        eprintln!("skipped: permissions are not enforced for this user");
        return;
    }
    let state_before = std::fs::read(sub.state_dir.join("state.json")).ok();

    let err = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect_err("the pull must stop");
    assert!(err.to_string().contains("notes/x.md"), "{err}");
    assert_eq!(read(&sub.domain_root.join("notes/d1.md")), b"one\n");
    assert_eq!(read(&sub.domain_root.join("notes/d2.md")), b"two\n");
    assert_eq!(load_state(&sub.state_dir).base_commit, c1);
    assert_eq!(
        std::fs::read(sub.state_dir.join("state.json")).ok(),
        state_before
    );

    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();
    assert_eq!(report.applied.len(), 3, "{:?}", report.applied);
    assert!(!sub.domain_root.join("notes/d1.md").exists());
    assert_eq!(load_state(&sub.state_dir).base_commit, c2);
}

/// A target the pull could open for reading but not write is refused before
/// anything changes: bytes, base commit, state file and the files the team
/// deleted are all untouched.
#[tokio::test]
async fn a_pull_refuses_a_read_only_target_before_it_changes_anything() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/d1.md", b"one\n"),
            ("notes/x.md", b"locked\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/x.md", b"locked, revised upstream\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let target = sub.domain_root.join("notes/x.md");
    let mut perms = std::fs::metadata(&target).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&target, perms).unwrap();
    let state_before = std::fs::read(sub.state_dir.join("state.json")).unwrap();

    let err = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect_err("a read-only target must stop the pull");
    assert!(err.to_string().contains("x.md"), "{err}");
    assert_eq!(read(&target), b"locked\n");
    assert_eq!(read(&sub.domain_root.join("notes/d1.md")), b"one\n");
    assert_eq!(load_state(&sub.state_dir).base_commit, c1);
    assert_eq!(
        std::fs::read(sub.state_dir.join("state.json")).unwrap(),
        state_before
    );
}

/// A folder where the team has a file is named and refused up front.
#[tokio::test]
async fn a_pull_refuses_a_folder_where_the_team_has_a_file() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/d1.md", b"one\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/d1.md", b"one\n"),
            ("notes/x.md", b"new upstream\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    std::fs::create_dir_all(sub.domain_root.join("notes/x.md")).unwrap();

    let err = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect_err("a folder in the way must stop the pull");
    assert!(err.to_string().contains("x.md"), "{err}");
    assert_eq!(load_state(&sub.state_dir).base_commit, c1);
}

/// Whether the filesystem under `dir` keeps `x.md` and `X.md` as one file.
/// Asked at run time, not from the platform: the macOS and Windows defaults
/// ignore letter case, a case-sensitive volume on either does not.
fn ignores_case(dir: &Path) -> bool {
    let probe = tempfile::tempdir_in(dir).unwrap();
    write(&probe.path().join("x.md"), b"probe");
    probe.path().join("X.md").exists()
}

/// Makes `b` the same file as `a`, as a filesystem that ignores letter case
/// keeps two spellings of one path. Where it already is (that filesystem),
/// nothing changes; elsewhere `b` becomes a hard link to `a`, so the check
/// that asks the filesystem runs on every platform.
fn one_file_for_both(root: &Path, a: &str, b: &str) {
    if ignores_case(root) {
        return;
    }
    std::fs::remove_file(root.join(b)).unwrap();
    std::fs::hard_link(root.join(a), root.join(b)).unwrap();
}

/// A team repository that holds `notes/A.md` and `notes/a.md`, subscribed
/// on this machine. On a filesystem that ignores case the two land in one
/// file.
async fn subscribe_two_spellings(mock: &MockProvider) -> (Subscribed, String) {
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/A.md", b"upper\n"),
            ("notes/a.md", b"lower\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(mock, &c1).await;
    (sub, c1)
}

/// Upstream deletes `notes/a.md` while `notes/A.md` stays. On a filesystem
/// that keeps both as one file, removing it would remove the file that
/// stands for `notes/A.md`, and the next share would propose deleting a
/// teammate's file. The pull refuses before it changes anything.
#[tokio::test]
async fn a_pull_never_removes_a_file_another_spelling_still_needs() {
    let mock = MockProvider::new();
    let (sub, c1) = subscribe_two_spellings(&mock).await;
    one_file_for_both(&sub.domain_root, "notes/a.md", "notes/A.md");
    let c2 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/A.md", b"upper\n")]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    let file = sub.domain_root.join("notes/A.md");
    let bytes_before = read(&file);
    let state_before = std::fs::read(sub.state_dir.join("state.json")).unwrap();

    let err = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect_err("removing the shared file must stop the pull");
    let text = err.to_string();
    assert!(text.contains("'notes/a.md'"), "{text}");
    assert!(text.contains("'notes/A.md'"), "{text}");
    assert!(text.contains("differ only in letter case"), "{text}");
    assert!(
        !text.contains('\u{2014}') && !text.contains('\u{2013}'),
        "{text}"
    );
    assert_eq!(read(&file), bytes_before);
    assert_eq!(load_state(&sub.state_dir).base_commit, c1);
    assert_eq!(
        std::fs::read(sub.state_dir.join("state.json")).unwrap(),
        state_before
    );
}

/// The same when upstream renames one spelling away: a rename removes its
/// old path, and that path shares its file with the spelling that stays.
#[tokio::test]
async fn a_pull_never_renames_away_a_file_another_spelling_still_needs() {
    let mock = MockProvider::new();
    let (sub, c1) = subscribe_two_spellings(&mock).await;
    one_file_for_both(&sub.domain_root, "notes/a.md", "notes/A.md");
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/A.md", b"upper\n"),
            ("notes/b.md", b"lower\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    let file = sub.domain_root.join("notes/A.md");
    let bytes_before = read(&file);
    let state_before = std::fs::read(sub.state_dir.join("state.json")).unwrap();

    let err = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect_err("renaming away the shared file must stop the pull");
    let text = err.to_string();
    assert!(text.contains("'notes/a.md'"), "{text}");
    assert!(text.contains("'notes/A.md'"), "{text}");
    assert_eq!(read(&file), bytes_before);
    assert!(!sub.domain_root.join("notes/b.md").exists());
    assert_eq!(load_state(&sub.state_dir).base_commit, c1);
    assert_eq!(
        std::fs::read(sub.state_dir.join("state.json")).unwrap(),
        state_before
    );
}

/// The way out the refusal names works: once the team repository gives the
/// two files names that differ in more than letter case, the next pull
/// goes through and both files are on disk under their new names.
#[tokio::test]
async fn a_pull_goes_through_once_the_two_spellings_have_distinct_names() {
    let mock = MockProvider::new();
    let (sub, c1) = subscribe_two_spellings(&mock).await;
    if !ignores_case(&sub.domain_root) {
        eprintln!("skipped: this filesystem tells letter case apart");
        return;
    }
    let c2 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/A.md", b"upper\n")]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect_err("the first pull must stop");

    let c3 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/upper.md", b"upper\n"),
            ("notes/lower.md", b"lower\n"),
        ]),
        Some(&c2),
    );
    mock.set_branch("main", &c3);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect("the pull must go through once the names differ");
    assert_eq!(read(&sub.domain_root.join("notes/upper.md")), b"upper\n");
    assert_eq!(read(&sub.domain_root.join("notes/lower.md")), b"lower\n");
    assert!(!sub.domain_root.join("notes/a.md").exists());
    let st = load_state(&sub.state_dir);
    assert_eq!(st.base_commit, c3);
    let local = crystalline_remote::changes::detect_local_changes(&sub.domain_root, &st.files)
        .expect("the next share must plan without a refusal");
    assert!(
        local.changes.is_empty(),
        "nothing may be proposed: {:?}",
        local.changes
    );
}

/// Renaming only one spelling is not a way out: the other spelling stays,
/// and the one file on disk still stands for it, so the pull still refuses
/// and changes nothing.
#[tokio::test]
async fn a_pull_still_refuses_when_only_one_spelling_gets_a_new_name() {
    let mock = MockProvider::new();
    let (sub, c1) = subscribe_two_spellings(&mock).await;
    one_file_for_both(&sub.domain_root, "notes/a.md", "notes/A.md");
    let c2 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/A.md", b"upper\n"),
            ("notes/lower.md", b"lower\n"),
        ]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    let file = sub.domain_root.join("notes/A.md");
    let bytes_before = read(&file);
    let state_before = std::fs::read(sub.state_dir.join("state.json")).unwrap();

    let err = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect_err("one rename leaves the other spelling, so the pull stops");
    let text = err.to_string();
    assert!(text.contains("give both files new names"), "{text}");
    assert_eq!(read(&file), bytes_before);
    assert!(!sub.domain_root.join("notes/lower.md").exists());
    assert_eq!(load_state(&sub.state_dir).base_commit, c1);
    assert_eq!(
        std::fs::read(sub.state_dir.join("state.json")).unwrap(),
        state_before
    );
}

/// After an upstream case-only rename with a local edit, the old spelling
/// is an edit/delete conflict. Keeping theirs means "the old spelling is
/// gone", but its file is the file of the new spelling, edit included, so
/// the conflict is cleared and the file stays.
#[tokio::test]
async fn keeping_theirs_never_removes_a_file_another_spelling_still_needs() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/A.md", b"body\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    let c2 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"body\n")]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);
    write(&sub.domain_root.join("notes/A.md"), b"edited\n");

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect("the pull records conflicts and goes through");
    let old = report
        .conflicts
        .iter()
        .find(|c| c.path == "notes/A.md")
        .expect("the old spelling is a conflict");
    assert_eq!(old.kind, ConflictKind::EditDelete);
    one_file_for_both(&sub.domain_root, "notes/A.md", "notes/a.md");

    resolve(
        &sub.domain_root,
        &sub.state_dir,
        "notes/A.md",
        Resolution::Theirs,
    )
    .await
    .expect("keeping theirs clears the conflict");
    assert!(sub.domain_root.join("notes/A.md").exists());
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"edited\n");
    assert!(
        load_state(&sub.state_dir)
            .conflicts
            .iter()
            .all(|c| c.path != "notes/A.md")
    );
}

/// The control: where the filesystem tells letter case apart, the two
/// spellings are two files, and removing one leaves the other in place.
#[tokio::test]
async fn a_pull_removes_one_spelling_where_the_filesystem_keeps_two_files() {
    let mock = MockProvider::new();
    let (sub, c1) = subscribe_two_spellings(&mock).await;
    if ignores_case(&sub.domain_root) {
        eprintln!("skipped: this filesystem keeps both spellings as one file");
        return;
    }
    let c2 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/A.md", b"upper\n")]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    let report = pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect("two distinct files: the removal goes through");
    assert_eq!(report.applied, vec!["notes/a.md".to_string()]);
    assert!(!sub.domain_root.join("notes/a.md").exists());
    assert_eq!(read(&sub.domain_root.join("notes/A.md")), b"upper\n");
    assert_eq!(load_state(&sub.state_dir).base_commit, c2);
}

/// An upstream rename that changes only letter case lands as the new
/// spelling with its bytes. The removal of the old spelling runs before the
/// write of the new one, so on a filesystem that ignores case it cannot
/// remove the file just written.
#[tokio::test]
async fn a_case_only_rename_upstream_keeps_the_file() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/A.md", b"body\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    let c2 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"body\n")]),
        Some(&c1),
    );
    mock.set_branch("main", &c2);

    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .expect("a case-only rename must pull");
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"body\n");
    let st = load_state(&sub.state_dir);
    assert_eq!(st.base_commit, c2);
    assert_eq!(
        read_base_file(&sub.state_dir, "notes/a.md").unwrap(),
        Some(b"body\n".to_vec())
    );
    let local =
        crystalline_remote::changes::detect_local_changes(&sub.domain_root, &st.files).unwrap();
    assert!(local.changes.is_empty(), "{:?}", local.changes);
}

// A discard on a domain with an open stacked proposal: the change list
// measures against the chain tip, so a discard puts back what the proposal
// carries, never the older team copy underneath it.

/// A discard of `paths` the way the engine makes one, each guarded by the
/// digest of the file as it stands now: a fetch from `mock` first for any
/// proposal content with no local copy, then the discard.
async fn discard_as_a_caller_would(
    mock: &MockProvider,
    sub: &Subscribed,
    paths: &[&str],
) -> crystalline_remote::ops::DiscardReport {
    let state = load_state(&sub.state_dir);
    let sources = crystalline_remote::ops::unshared_sources(&state);
    let local = crystalline_remote::changes::detect_local_changes_against(
        &sub.domain_root,
        &crystalline_remote::ops::tip_stamps(&sources),
        &sub.state_dir,
        crystalline_core::ReflectionMode::Off,
    )
    .unwrap();
    let targets: Vec<crystalline_remote::ops::DiscardTarget> = paths
        .iter()
        .map(|p| crystalline_remote::ops::DiscardTarget {
            path: p.to_string(),
            sha256: std::fs::read(sub.domain_root.join(p))
                .ok()
                .map(|b| sha256_hex(&b)),
        })
        .collect();
    let missing = crystalline_remote::ops::missing_proposed_copies(
        &sub.state_dir,
        &sources,
        &local,
        &targets,
    )
    .unwrap();
    let fetched =
        crystalline_remote::ops::fetch_proposed_copies(mock, &spec(), &sub.state_dir, &missing)
            .await;
    crystalline_remote::ops::discard_local_files(
        &sub.domain_root,
        &sub.state_dir,
        &crystalline_remote::ops::DiscardBase {
            sources: &sources,
            unrestorable: &fetched.unrestorable,
        },
        &local,
        &targets,
    )
    .unwrap()
}

#[tokio::test]
async fn discard_after_a_real_stacked_share_restores_the_layer_content() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");

    let report = discard_as_a_caller_would(&mock, &sub, &["notes/a.md"]).await;

    assert_eq!(
        report.restored,
        vec!["notes/a.md".to_string()],
        "{report:?}"
    );
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha v2\n");
}

#[tokio::test]
async fn withdrawing_an_upper_layer_restores_the_lower_layers_content_not_the_trunks() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let second = proposed(stacked_share(&mock, &sub).await);

    let report = stacked_withdraw(&mock, &sub, Some(second.number), true).await;

    assert_eq!(
        report.restored,
        vec!["notes/a.md".to_string()],
        "{report:?}"
    );
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"alpha v2\n",
        "the lower layer's content, not the trunk's"
    );
}

#[tokio::test]
async fn a_reviewer_amendment_leaves_the_discard_on_what_this_machine_shared() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    let head = mock.branch_commit(&first.branch).expect("the layer head");
    let mut files = mock.commit_tree(&head).expect("the layer tree");
    files.insert(
        "notes/a.md".to_string(),
        b"alpha by the reviewer\n".to_vec(),
    );
    let amended = mock.add_commit(files, Some(&head));
    mock.set_branch(&first.branch, &amended);
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");

    let report = discard_as_a_caller_would(&mock, &sub, &["notes/a.md"]).await;

    assert_eq!(
        report.restored,
        vec!["notes/a.md".to_string()],
        "{report:?}"
    );
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha v2\n");
    assert_eq!(
        mock.branch_commit(&first.branch),
        Some(amended),
        "the reviewer's commit stays on the branch"
    );
}

// An amend whose push landed and whose record never caught up (the
// proposal update after the branch move failed) leaves the layer's record
// on the content it carried before, while the branch already carries the
// new content. A discard must not put that old content back as if it were
// what the proposal carries, and a share must be able to finish the amend.

/// An amend of `number` that is expected to fail.
async fn failed_amend(mock: &MockProvider, sub: &Subscribed, number: u64) {
    propose(
        mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions {
            proposal: Some(number),
            stacks_allowed: true,
            sharing: Sharing::Proposal,
            ..ShareOptions::default()
        },
    )
    .await
    .expect_err("the amend is interrupted");
}

/// What `branch` carries at `path` on the mock forge.
fn branch_file(mock: &MockProvider, branch: &str, path: &str) -> Option<Vec<u8>> {
    let head = mock.branch_commit(branch)?;
    mock.commit_tree(&head)?.get(path).cloned()
}

#[tokio::test]
async fn a_discard_after_an_interrupted_amend_is_refused_until_the_share_finishes() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    mock.fail_update_proposal(first.number);
    failed_amend(&mock, &sub, first.number).await;
    assert!(
        load_state(&sub.state_dir).proposals[0]
            .pending_head_commit
            .is_some(),
        "the push landed and the record did not catch up"
    );
    assert_eq!(
        branch_file(&mock, &first.branch, "notes/a.md"),
        Some(b"alpha v3\n".to_vec()),
        "the branch already carries the amended content"
    );

    let report = discard_as_a_caller_would(&mock, &sub, &["notes/a.md"]).await;

    assert!(report.restored.is_empty(), "{report:?}");
    assert_eq!(report.refused.len(), 1, "{report:?}");
    assert_eq!(report.refused[0].1.code(), "share_pending");
    assert_eq!(
        read(&sub.domain_root.join("notes/a.md")),
        b"alpha v3\n",
        "nothing was written"
    );
    assert!(
        mock.blob_reads().is_empty(),
        "a refused path is never fetched: {:?}",
        mock.blob_reads()
    );

    // Sharing into the proposal again finishes the amend, and the discard
    // then restores what the proposal carries.
    mock.heal_update_proposal(first.number);
    let _ = updated(amend_share(&mock, &sub, first.number).await);
    assert_eq!(
        load_state(&sub.state_dir).proposals[0].pending_head_commit,
        None
    );
    write(&sub.domain_root.join("notes/a.md"), b"alpha v4\n");
    let report = discard_as_a_caller_would(&mock, &sub, &["notes/a.md"]).await;
    assert_eq!(
        report.restored,
        vec!["notes/a.md".to_string()],
        "{report:?}"
    );
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha v3\n");
}

#[tokio::test]
async fn an_amend_with_nothing_new_after_a_landed_push_rebuilds_the_layer_from_its_record() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    mock.fail_update_proposal(first.number);
    failed_amend(&mock, &sub, first.number).await;
    // The person puts the file back by hand to what the record carries, so
    // nothing is new against the record, while the branch still carries v3.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    mock.heal_update_proposal(first.number);

    let outcome = amend_share(&mock, &sub, first.number).await;

    let _ = updated(outcome);
    assert_eq!(
        branch_file(&mock, &first.branch, "notes/a.md"),
        Some(b"alpha v2\n".to_vec()),
        "the branch carries what the record and the working tree say"
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(state.proposals[0].pending_head_commit, None);
    assert_eq!(
        state.proposals[0].head_commit,
        mock.branch_commit(&first.branch)
    );
    assert_eq!(
        state.proposals[0].files[0].sha256,
        Some(sha256_hex(b"alpha v2\n"))
    );
}

#[tokio::test]
async fn an_amend_with_nothing_new_after_a_push_that_never_landed_clears_the_pending_head() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    let head = mock.branch_commit(&first.branch);
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    mock.protect_branch(&first.branch, "no pushes");
    failed_amend(&mock, &sub, first.number).await;
    assert!(
        load_state(&sub.state_dir).proposals[0]
            .pending_head_commit
            .is_some()
    );
    assert_eq!(mock.branch_commit(&first.branch), head, "nothing landed");
    mock.unprotect_branch(&first.branch);
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");

    let outcome = amend_share(&mock, &sub, first.number).await;

    assert!(
        matches!(outcome, ProposeOutcome::NothingToShare { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        mock.branch_commit(&first.branch),
        head,
        "nothing was pushed"
    );
    let state = load_state(&sub.state_dir);
    assert_eq!(state.proposals[0].pending_head_commit, None);
    assert_eq!(state.proposals[0].head_commit, head);
    write(&sub.domain_root.join("notes/a.md"), b"alpha v4\n");
    let report = discard_as_a_caller_would(&mock, &sub, &["notes/a.md"]).await;
    assert_eq!(
        report.restored,
        vec!["notes/a.md".to_string()],
        "{report:?}"
    );
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha v2\n");
}

// A file written while a share is uploading: the share reads each file after
// its detection, so what it records about a file must be what it read, never
// the digest the detection saw. Otherwise the record names content the
// proposal does not carry, and the local copy sits under another name.

/// Every added or modified file of every saved record names the bytes the
/// share sent: a local copy is kept under its digest, and its blob sha is
/// the one git gives those bytes.
fn assert_records_name_what_was_sent(sub: &Subscribed) {
    let state = load_state(&sub.state_dir);
    let mut seen = 0;
    for file in state.proposals.iter().flat_map(|p| p.files.iter()) {
        if file.sha256.is_none() {
            continue;
        }
        seen += 1;
        let sha = file.sha256.as_deref().unwrap();
        let copy = crystalline_remote::state::read_proposed_copy(&sub.state_dir, sha)
            .unwrap()
            .unwrap_or_else(|| panic!("no copy of {} under {sha}", file.path));
        assert_eq!(sha256_hex(&copy), sha, "{}", file.path);
        assert_eq!(file.blob_sha, Some(git_blob_sha(&copy)), "{}", file.path);
        assert_eq!(copy.len() as u64, file.size.unwrap(), "{}", file.path);
    }
    assert!(seen > 0, "nothing was recorded");
}

#[tokio::test]
async fn a_share_records_the_digest_of_the_bytes_it_sent() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha\n"),
            ("notes/b.md", b"beta\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    // Not UTF-8, so a goes up as a blob: the upload is the moment the
    // write to b lands, after its detection and before it is read. Text
    // travels inline in the tree write, which comes after every read.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2 \xff\n");
    write(&sub.domain_root.join("notes/b.md"), b"beta v2\n");
    let later = sub.domain_root.join("notes/b.md");
    mock.before_next_create_blob(move || write(&later, b"beta written during the share\n"));

    let _ = proposed(stacked_share(&mock, &sub).await);

    assert_records_name_what_was_sent(&sub);
    let state = load_state(&sub.state_dir);
    let b = state.proposals[0]
        .files
        .iter()
        .find(|f| f.path == "notes/b.md")
        .expect("b was shared");
    assert_eq!(
        b.sha256,
        Some(sha256_hex(b"beta written during the share\n"))
    );
}

#[tokio::test]
async fn an_amend_records_the_digest_of_the_bytes_it_sent() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    // Not UTF-8, so a goes up as a blob, the moment the write to b lands.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3 \xff\n");
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let later = sub.domain_root.join("notes/b.md");
    mock.before_next_create_blob(move || write(&later, b"beta written during the amend\n"));

    let _ = updated(amend_share(&mock, &sub, first.number).await);

    assert_records_name_what_was_sent(&sub);
    let state = load_state(&sub.state_dir);
    let b = state.proposals[0]
        .files
        .iter()
        .find(|f| f.path == "notes/b.md")
        .expect("b was shared");
    assert_eq!(
        b.sha256,
        Some(sha256_hex(b"beta written during the amend\n"))
    );
}

// The local copies of proposed files: a share keeps one per added or modified
// file, and every share, pull, withdrawal and subscribe prunes them down to
// what the saved records still carry.

#[tokio::test]
async fn a_share_keeps_a_copy_of_each_proposed_file() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[
            ("MANIFEST.md", b"# Manifest"),
            ("notes/a.md", b"alpha\n"),
            ("notes/gone.md", b"bye\n"),
        ]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    write(&sub.domain_root.join("notes/new.md"), b"new\n");
    std::fs::remove_file(sub.domain_root.join("notes/gone.md")).unwrap();
    let _ = proposed(stacked_share(&mock, &sub).await);

    assert_eq!(
        proposed_copies(&sub.state_dir),
        digests(&[b"alpha v2\n", b"new\n"]),
        "one copy per file with content, none for the deletion"
    );
    assert_eq!(
        read(
            &sub.state_dir
                .join("proposed")
                .join(sha256_hex(b"alpha v2\n"))
        ),
        b"alpha v2\n"
    );
}

#[tokio::test]
async fn a_merged_layer_leaves_its_copies_behind_at_the_pull() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    assert_eq!(proposed_copies(&sub.state_dir), digests(&[b"alpha v2\n"]));

    let head = mock.branch_commit(&first.branch).expect("the layer head");
    mock.set_branch("main", &head);
    mock.set_proposal_state(first.number, ProposalState::Merged);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    assert!(load_state(&sub.state_dir).proposals.is_empty());
    assert!(
        std::fs::symlink_metadata(sub.state_dir.join("proposed")).is_err(),
        "the folder is gone"
    );
}

#[tokio::test]
async fn a_withdrawn_layer_drops_its_copies() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    assert_eq!(
        proposed_copies(&sub.state_dir),
        digests(&[b"alpha v2\n", b"beta\n"])
    );

    stacked_withdraw(&mock, &sub, Some(second.number), false).await;
    assert_eq!(proposed_copies(&sub.state_dir), digests(&[b"alpha v2\n"]));
    stacked_withdraw(&mock, &sub, Some(first.number), false).await;
    assert!(proposed_copies(&sub.state_dir).is_empty());
}

#[tokio::test]
async fn a_declined_layer_drops_its_copies_at_the_next_pull() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = stacked_bottom_layer(&mock).await;
    mock.set_proposal_state(first.number, ProposalState::Declined);
    pull(&mock, &spec(), &sub.domain_root, &sub.state_dir)
        .await
        .unwrap();

    let state = load_state(&sub.state_dir);
    assert_eq!(state.proposals[0].status, ProposalStatus::Declined);
    assert!(proposed_copies(&sub.state_dir).is_empty());
}

#[tokio::test]
async fn an_amend_swaps_the_changed_copy_and_keeps_the_rest() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");
    write(&sub.domain_root.join("notes/b.md"), b"beta\n");
    let first = proposed(stacked_share(&mock, &sub).await);

    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    let _ = updated(amend_share(&mock, &sub, first.number).await);

    assert_eq!(
        proposed_copies(&sub.state_dir),
        digests(&[b"alpha v3\n", b"beta\n"])
    );
}

#[tokio::test]
async fn a_copy_two_layers_share_stays_until_both_leave() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    let (sub, _) = subscribe_at(&mock, &c1).await;
    write(&sub.domain_root.join("notes/x.md"), b"same\n");
    let first = proposed(stacked_share(&mock, &sub).await);
    write(&sub.domain_root.join("notes/y.md"), b"same\n");
    let second = proposed(stacked_share(&mock, &sub).await);
    assert_eq!(proposed_copies(&sub.state_dir), digests(&[b"same\n"]));

    stacked_withdraw(&mock, &sub, Some(second.number), false).await;
    assert_eq!(
        proposed_copies(&sub.state_dir),
        digests(&[b"same\n"]),
        "the bottom layer still carries the content"
    );
    stacked_withdraw(&mock, &sub, Some(first.number), false).await;
    assert!(proposed_copies(&sub.state_dir).is_empty());
}

#[tokio::test]
async fn a_failed_copy_write_does_not_fail_the_share() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    write(&sub.state_dir.join("proposed"), b"in the way\n");
    write(&sub.domain_root.join("notes/a.md"), b"alpha v2\n");

    let report = proposed(stacked_share(&mock, &sub).await);

    assert_eq!(report.updated, vec!["notes/a.md".to_string()]);
    assert_eq!(load_state(&sub.state_dir).proposals.len(), 1);
}

#[tokio::test]
async fn a_failed_share_leaves_no_copies() {
    let mock = MockProvider::new();
    let (sub, first) = shared_once(&mock).await;
    assert_eq!(proposed_copies(&sub.state_dir), digests(&[b"alpha v2\n"]));

    // The update of the open proposal moves its branch and then fails, before
    // the record takes the new files.
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");
    mock.fail_update_proposal(first.number);
    propose(
        &mock,
        &spec(),
        &sub.domain_root,
        "eng",
        &sub.state_dir,
        ShareOptions::default(),
    )
    .await
    .expect_err("the update fails");

    let state = load_state(&sub.state_dir);
    assert_eq!(
        state.proposals[0].files[0].sha256,
        Some(sha256_hex(b"alpha v2\n")),
        "the record kept what it carried"
    );
    assert_eq!(
        proposed_copies(&sub.state_dir),
        digests(&[b"alpha v2\n"]),
        "the copy the failed share kept is pruned"
    );
}

#[tokio::test]
async fn a_direct_commit_leaves_no_copies() {
    let mock = MockProvider::new();
    let (sub, _) = direct_domain(&mock).await;
    let _ = committed(share_direct(&mock, &sub, direct()).await);
    assert!(proposed_copies(&sub.state_dir).is_empty());
}

#[tokio::test]
async fn a_fresh_subscribe_prunes_the_copies_an_earlier_one_left() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    mock.set_branch("main", &c1);
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let state_dir = state.path().join("origin");
    write(
        &state_dir.join("proposed").join(sha256_hex(b"old\n")),
        b"old\n",
    );
    subscribe(
        &mock,
        &spec(),
        &work.path().join("domain"),
        &state_dir,
        declared_reflection_mode,
    )
    .await
    .unwrap();
    assert!(proposed_copies(&state_dir).is_empty());
}

// A proposal shared by a version before 0.37.0 left no local copy: a discard
// fetches the content by the blob sha the record names, checks it against the
// record's digest and keeps it, so the next discard of it is offline.

#[tokio::test]
async fn a_pre_upgrade_layer_is_fetched_checked_and_kept() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;
    forget_proposed_copies(&sub.state_dir);
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");

    let report = discard_as_a_caller_would(&mock, &sub, &["notes/a.md"]).await;

    assert_eq!(
        report.restored,
        vec!["notes/a.md".to_string()],
        "{report:?}"
    );
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha v2\n");
    assert_eq!(mock.blob_reads().len(), 1, "{:?}", mock.blob_reads());
    assert_eq!(proposed_copies(&sub.state_dir), digests(&[b"alpha v2\n"]));

    write(&sub.domain_root.join("notes/a.md"), b"alpha v4\n");
    let again = discard_as_a_caller_would(&mock, &sub, &["notes/a.md"]).await;
    assert_eq!(again.restored, vec!["notes/a.md".to_string()]);
    assert_eq!(mock.blob_reads().len(), 1, "the kept copy is read offline");
}

#[tokio::test]
async fn a_failed_fetch_names_fetch_failed() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;
    forget_proposed_copies(&sub.state_dir);
    mock.fail_blob(&git_blob_sha(b"alpha v2\n"));
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");

    let report = discard_as_a_caller_would(&mock, &sub, &["notes/a.md"]).await;

    assert_eq!(report.refused.len(), 1, "{report:?}");
    assert_eq!(report.refused[0].1.code(), "no_base_copy");
    assert_eq!(report.refused[0].1.detail(), Some("fetch_failed"));
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha v3\n");
}

#[tokio::test]
async fn a_blob_that_does_not_hash_names_digest_mismatch() {
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, _first) = stacked_bottom_layer(&mock).await;
    forget_proposed_copies(&sub.state_dir);
    mock.replace_blob(&git_blob_sha(b"alpha v2\n"), b"something else\n");
    write(&sub.domain_root.join("notes/a.md"), b"alpha v3\n");

    let report = discard_as_a_caller_would(&mock, &sub, &["notes/a.md"]).await;

    assert_eq!(report.refused[0].1.detail(), Some("digest_mismatch"));
    assert_eq!(read(&sub.domain_root.join("notes/a.md")), b"alpha v3\n");
    assert!(
        proposed_copies(&sub.state_dir).is_empty(),
        "nothing was stored"
    );
}

/// The walks of `root` since the last look, each of which must have run on
/// another thread than this one. `tokio::test` runs on the current thread,
/// which stands for the serving one here.
fn walks_off_this_thread(root: &Path, what: &str) -> usize {
    let walks = crystalline_remote::changes::walk_log::take(root);
    assert!(!walks.is_empty(), "{what} read the tree");
    let serving = std::thread::current().id();
    assert!(
        walks.iter().all(|walk| walk.thread != serving),
        "{what} walked the tree on the serving thread: {walks:?}"
    );
    walks.len()
}

/// Reading and hashing the working tree takes minutes on a large domain, so a
/// status must not do it on the thread that serves everything else.
#[tokio::test]
async fn a_status_reads_the_working_tree_off_the_runtime_thread() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;

    status(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();

    walks_off_this_thread(&sub.domain_root, "a status");
}

/// The same promise for everything that changes something: the preview, the
/// share on both routes and as an amend, the withdrawal that puts files back,
/// a resolve and its two sides, a pull that starts over and a connect that
/// adopts a folder.
#[tokio::test]
async fn no_operation_reads_the_working_tree_on_the_runtime_thread() {
    // A share as a proposal, then its amend and its withdrawal.
    let mock = MockProvider::new();
    mock.enable_stacks();
    let (sub, first) = shared_once(&mock).await;
    let root = sub.domain_root.clone();
    walks_off_this_thread(&root, "a share");
    write(&root.join("notes/a.md"), b"alpha v3\n");
    let amend = || ShareOptions {
        proposal: Some(first.number),
        stacks_allowed: true,
        ..ShareOptions::default()
    };
    propose_preview(&mock, &spec(), &root, "eng", &sub.state_dir, amend())
        .await
        .unwrap();
    walks_off_this_thread(&root, "a preview of an amend");
    propose(&mock, &spec(), &root, "eng", &sub.state_dir, amend())
        .await
        .unwrap();
    walks_off_this_thread(&root, "an amend");
    withdraw(
        &mock,
        &spec(),
        &root,
        &sub.state_dir,
        None,
        true,
        true,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();
    walks_off_this_thread(&root, "a withdrawal");
    write(&root.join("notes/a.md"), b"alpha v4\n");
    let direct = || ShareOptions {
        sharing: Sharing::Direct,
        ..ShareOptions::default()
    };
    propose_preview(&mock, &spec(), &root, "eng", &sub.state_dir, direct())
        .await
        .unwrap();
    walks_off_this_thread(&root, "a preview of a direct share");
    propose(&mock, &spec(), &root, "eng", &sub.state_dir, direct())
        .await
        .unwrap();
    walks_off_this_thread(&root, "a direct share");

    // A pull whose base commit is gone upstream starts over.
    set_base_commit(&sub.state_dir, "ghost-commit");
    mock.gc_commit("ghost-commit");
    let pulled = pull(&mock, &spec(), &root, &sub.state_dir).await.unwrap();
    assert!(pulled.re_baselined);
    walks_off_this_thread(&root, "a pull that starts over");

    // A conflict: its two sides, then its resolution.
    let mock = MockProvider::new();
    let sub = seeded_edit_edit_conflict(&mock, &share_spec()).await;
    let root = sub.domain_root.clone();
    crystalline_remote::changes::walk_log::take(&root);
    crystalline_remote::ops::conflict_sides(&root, &sub.state_dir, "notes/a.md")
        .await
        .unwrap();
    walks_off_this_thread(&root, "the sides of a conflict");
    resolve(&root, &sub.state_dir, "notes/a.md", Resolution::Theirs)
        .await
        .unwrap();
    walks_off_this_thread(&root, "a resolve");

    // A connect that adopts a folder somebody already filled.
    let mock = MockProvider::new();
    let c1 = mock.add_commit(commit_files(&[("MANIFEST.md", b"# Manifest")]), None);
    mock.set_branch("main", &c1);
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("domain");
    write(&root.join("mine.md"), b"mine");
    subscribe(
        &mock,
        &spec(),
        &root,
        &work.path().join("origin"),
        declared_reflection_mode,
    )
    .await
    .unwrap();
    walks_off_this_thread(&root, "a connect that adopts a folder");
}

/// The list a status hands back is the one its count was taken from.
#[tokio::test]
async fn status_with_changes_lists_what_the_status_counted() {
    let mock = MockProvider::new();
    let c1 = mock.add_commit(
        commit_files(&[("MANIFEST.md", b"# Manifest"), ("notes/a.md", b"alpha\n")]),
        None,
    );
    let (sub, _) = subscribe_at(&mock, &c1).await;
    std::fs::write(sub.domain_root.join("notes/a.md"), b"changed\n").unwrap();
    std::fs::write(sub.domain_root.join("notes/b.md"), b"new\n").unwrap();

    let (report, changes, _) = crystalline_remote::ops::status_with_changes(
        &spec(),
        &sub.domain_root,
        &sub.state_dir,
        None,
        false,
        crystalline_core::ReflectionMode::Off,
    )
    .await
    .unwrap();

    let paths: Vec<&str> = changes.substantive().map(|c| c.path()).collect();
    assert_eq!(paths, ["notes/a.md", "notes/b.md"]);
    assert_eq!(report.local_changes, paths.len());
}
