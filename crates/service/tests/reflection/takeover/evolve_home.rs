//! An admin moves only the evolve home of a GitHub-connected domain to this
//! server: one line of the MANIFEST changes on GitHub, and the move is done
//! once that line is pulled. The Reflection stays where it is.

use crystalline_core::automation::Loop;
use crystalline_core::config::{DomainEntry, GlobalConfig, OriginConfig, load_yaml, save_yaml};
use crystalline_service::RenameStep;

use super::*;

const MOVED: &str = "evolve_home: https://other.example.com\n";

/// The MANIFEST without a Reflection, with `home` as the evolve home and
/// `extra` lines.
fn off(home: &str, extra: &str) -> Vec<u8> {
    manifest(&format!("{extra}evolve_home: {home}\n")).into_bytes()
}

/// `main` with a MANIFEST that names [`HOME`] as the evolve home, holds
/// `extra` and has no Reflection.
pub(super) fn forge_off(extra: &str) -> Arc<MockProvider> {
    let mock = Arc::new(MockProvider::new());
    let mut files = main_tree(HOME);
    files.insert("MANIFEST.md".into(), off(HOME, extra));
    let head = mock.add_commit(files);
    mock.set_branch("main", &head);
    mock
}

/// The second server, connected.
pub(super) async fn connected(tmp: &Path, mock: &Arc<MockProvider>) -> Instance {
    let b = instance(&tmp.join("b"), mock.clone(), OTHER).await;
    b.connect().await;
    b
}

pub(super) fn move_file(b: &Instance) -> PathBuf {
    b.state_dir().join("evolve-home-move.json")
}

pub(super) fn move_record(b: &Instance) -> Value {
    serde_json::from_slice(&std::fs::read(move_file(b)).unwrap()).unwrap()
}

fn move_branch(b: &Instance) -> String {
    move_record(b)["branch"].as_str().unwrap().to_string()
}

/// Write `step` into the record of the move as a crash would have left it.
fn patch_step(b: &Instance, step: Value) {
    let mut now = move_record(b);
    now["step"] = step;
    std::fs::write(move_file(b), now.to_string()).unwrap();
}

fn mark(b: &Instance) -> PathBuf {
    b.state_dir().join("evolve_home_declined")
}

fn said(status: &Value) -> &str {
    status["last_error"].as_str().unwrap_or_default()
}

fn write_manifest(b: &Instance, text: impl AsRef<[u8]>) {
    std::fs::write(b.root().join("MANIFEST.md"), text).unwrap();
}

impl Instance {
    async fn try_move(&self, confirmed: &str) -> Result<Value, String> {
        self.eng
            .start_evolve_home_move("eng", confirmed, ShareActor::Owner, "owner")
            .await
            .map_err(|e| e.to_string())
    }

    async fn move_home(&self) -> Value {
        self.try_move(HOME).await.unwrap()
    }

    async fn move_status(&self) -> Value {
        self.eng.evolve_home_move_status("eng").await.unwrap()
    }

    async fn move_pass(&self) -> Value {
        self.move_pass_at(later()).await
    }

    async fn move_pass_at(&self, now: Instant) -> Value {
        self.eng.reflection_restore_tick(now).await;
        self.move_status().await
    }

    async fn cancel_move(&self, by: &str) -> Result<Value, String> {
        self.eng
            .cancel_evolve_home_move("eng", guest(by), by)
            .await
            .map_err(|e| e.to_string())
    }

    async fn move_rows(&self) -> Vec<Value> {
        let list = self.eng.evolve_home_moves().await.unwrap();
        list["domains"].as_array().unwrap().clone()
    }
}

pub(super) fn assert_moved(b: &Instance, status: &Value) {
    assert_eq!(status["step"], "done", "{status}");
    assert_eq!(status["home"], Value::Null, "{status}");
    assert_eq!(status["old_home"], HOME, "{status}");
    assert_eq!(status["last_error"], Value::Null, "{status}");
    assert_eq!(status["next_try"], Value::Null, "{status}");
    assert_eq!(status["can_cancel"], false, "{status}");
    assert!(b.local_manifest().contains(MOVED), "{}", b.local_manifest());
}

#[tokio::test]
async fn a_direct_move_changes_one_line_and_is_done() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let b = connected(tmp.path(), &mock).await;
    let main = mock.branch_commit("main").unwrap();
    let before = text(&mock, "main", "MANIFEST.md");
    let offered = b.move_status().await;
    assert_eq!(
        offered,
        json!({
            "step": "none", "home": HOME, "refusal": null, "number": null,
            "url": null, "old_home": null, "last_error": null,
            "next_try": null, "can_cancel": false,
        })
    );

    assert_moved(&b, &b.move_home().await);
    let head = mock.branch_commit("main").unwrap();
    assert_eq!(mock.commit_parents(&head), Some(vec![main.clone()]));
    let after = text(&mock, "main", "MANIFEST.md");
    assert_eq!(after, before.replace(HOME, OTHER), "one line changed");
    assert_eq!(mock.commit_paths(&head), mock.commit_paths(&main));
    assert_eq!(
        mock.commit_file(&head, "runbooks/deploy.md"),
        mock.commit_file(&main, "runbooks/deploy.md")
    );
    assert_eq!(b.local_manifest(), after);
    assert_eq!(mock.proposal_body(1), None);
    assert!(!record_file(&b).exists(), "no record of a takeover");
    // No branch was made. That is asked before the commit and noted after it,
    // and the end of the move asks nothing.
    let calls = mock.calls();
    let ours = calls
        .iter()
        .filter(|c| c.starts_with("branch_ref:crystalline/evolve-home"));
    assert_eq!(ours.count(), 2, "{calls:?}");
    assert!(!calls.contains(&"list_open_proposals".to_string()));
}

/// The start of the API answers at the first step and goes on by itself.
#[tokio::test]
async fn a_start_that_does_not_wait_goes_on_by_itself() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let b = connected(tmp.path(), &mock).await;
    let status = b
        .eng
        .begin_evolve_home_move("eng", HOME, ShareActor::Owner, "owner")
        .await
        .unwrap();
    assert_eq!(status["step"], "changing_home", "{status}");
    assert_eq!(status["home"], HOME, "{status}");
    for _ in 0..600 {
        if b.move_status().await["step"] == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_moved(&b, &b.move_status().await);
}

#[tokio::test]
async fn a_move_by_pull_request_is_done_after_the_merge() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let status = b.move_home().await;
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(status["number"], 1);
    assert!(status["url"].is_string(), "{status}");
    assert_eq!(status["home"], HOME, "{status}");
    assert!(status["next_try"].is_string(), "{status}");
    assert_eq!(status["can_cancel"], true, "{status}");
    let branch = move_branch(&b);
    assert!(branch.starts_with("crystalline/evolve-home-eng-"));
    assert_eq!(b.move_pass().await["step"], "waiting_merge");

    // The ordinary pull sees the merge, and the next tick shows it.
    merge(&mock, 1, &branch);
    b.pull().await;
    assert_moved(&b, &b.move_pass_at(Instant::now()).await);
    b.move_pass_at(later() + Duration::from_secs(3600)).await;
    assert_eq!(mock.branch_commit(&branch), None, "our branch is tidied up");
}

/// Nobody pulls: the pass asks GitHub itself.
#[tokio::test]
async fn the_pass_sees_a_merge_and_pulls_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    b.move_home().await;
    let branch = move_branch(&b);
    merge(&mock, 1, &branch);
    let soon = b.move_pass_at(Instant::now()).await;
    assert_eq!(soon["step"], "waiting_merge", "asked every five minutes");
    assert_moved(&b, &b.move_pass().await);
    assert_eq!(mock.branch_commit(&branch), None);
}

#[tokio::test]
async fn a_refused_direct_commit_becomes_a_pull_request() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    mock.protect_branch("main", "Changes must be made through a pull request.");
    let b = connected(tmp.path(), &mock).await;
    let status = b.move_home().await;
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(status["number"], 1);
}

#[tokio::test]
async fn a_closed_pull_request_ends_the_move() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let before = b.local_manifest();
    b.move_home().await;
    let branch = move_branch(&b);
    mock.set_proposal_state(1, ProposalState::Declined);
    let status = b.move_pass().await;
    assert_eq!(status["step"], "declined", "{status}");
    assert_eq!(status["home"], HOME, "it is offered again");
    assert_eq!(status["refusal"], Value::Null, "{status}");
    assert_eq!(status["last_error"], Value::Null, "{status}");
    assert_eq!(b.local_manifest(), before);
    assert_eq!(mock.branch_commit(&branch), None);

    let again = b.move_home().await;
    assert_eq!(again["step"], "waiting_merge", "{again}");
    assert_ne!(move_branch(&b), branch);
}

#[tokio::test]
async fn a_change_made_by_hand_is_done_and_closes_ours() {
    for (declined, close_fails) in [(false, false), (false, true), (true, false)] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_off("");
        let b = connected(tmp.path(), &mock).await;
        b.move_home().await;
        put_manifest(&mock, off(OTHER, ""));
        if declined {
            mock.set_proposal_state(1, ProposalState::Declined);
        } else {
            b.pull().await;
        }
        if close_fails {
            mock.fail_close_proposal(1);
        }
        let (logs, _capture) = crate::support::capture_logs();
        assert_moved(&b, &b.move_pass().await);
        let closed = mock.calls().contains(&"close_proposal:1".to_string());
        assert_eq!(closed, !declined, "{:?}", mock.calls());
        assert_eq!(
            logs.any_contains("pull request #1 for eng may still be open"),
            close_fails,
            "{:?}",
            logs.lines()
        );
    }
}

/// The branches this server remembers to delete later.
fn noted_branches(b: &Instance) -> PathBuf {
    b.state_dir().join("reflections-takeover-branches.json")
}

/// A move whose pull request was opened and whose answer was lost. Answers the
/// branch.
async fn lost_answer(b: &Instance, step: &str) -> String {
    assert_eq!(b.move_home().await["number"], 1);
    std::fs::remove_file(noted_branches(b)).unwrap();
    patch_step(b, json!({"name": step}));
    move_branch(b)
}

/// An ordinary pull brings the change somebody made by hand, before this
/// server knows of its pull request.
#[tokio::test]
async fn a_pull_request_whose_answer_was_lost_is_closed_too() {
    for (step, close_fails) in [
        ("sending_home", false),
        ("sending_home", true),
        ("home_landed", false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_off("");
        let b = connected(tmp.path(), &mock).await;
        let branch = lost_answer(&b, step).await;
        put_manifest(&mock, off(OTHER, ""));
        b.pull().await;
        if close_fails {
            mock.fail_close_proposal(1);
        }
        let (logs, _capture) = crate::support::capture_logs();
        assert_moved(&b, &b.move_pass_at(Instant::now()).await);
        assert!(
            mock.calls().contains(&"close_proposal:1".to_string()),
            "{step}"
        );
        assert_eq!(
            logs.any_contains("pull request #1 for eng may still be open"),
            close_fails,
            "{step}: {:?}",
            logs.lines()
        );
        if close_fails {
            // A person closes it, and the branch still goes.
            mock.set_proposal_state(1, ProposalState::Declined);
        }
        b.move_pass_at(later() + Duration::from_secs(3600)).await;
        assert_eq!(mock.branch_commit(&branch), None, "{step}");
    }
}

#[tokio::test]
async fn a_merged_pull_request_whose_answer_was_lost_leaves_no_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let branch = lost_answer(&b, "sending_home").await;
    merge(&mock, 1, &branch);
    b.pull().await;
    assert_moved(&b, &b.move_pass_at(Instant::now()).await);
    b.move_pass_at(later() + Duration::from_secs(3600)).await;
    assert_eq!(mock.branch_commit(&branch), None);
    let calls = mock.calls();
    assert!(
        !calls.iter().any(|c| c.starts_with("close_proposal")),
        "{calls:?}"
    );
}

/// GitHub cannot say whether there is one: the log names the branch.
#[tokio::test]
async fn a_failed_look_for_the_pull_request_does_not_keep_the_move() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let branch = lost_answer(&b, "sending_home").await;
    put_manifest(&mock, off(OTHER, ""));
    b.pull().await;
    mock.fail_open_proposals();
    let (logs, _capture) = crate::support::capture_logs();
    assert_moved(&b, &b.move_pass_at(Instant::now()).await);
    let says = format!("a pull request from the branch {branch} for eng may still be open");
    assert!(logs.any_contains(&says), "{:?}", logs.lines());
}

/// The pull request waits while somebody made its change by hand and an
/// ordinary pull brought it.
async fn changed_by_hand(tmp: &Path, mock: &Arc<MockProvider>) -> Instance {
    let b = connected(tmp, mock).await;
    b.move_home().await;
    put_manifest(mock, off(OTHER, ""));
    b.pull().await;
    b
}

/// The server stops right before the pull request is closed, or right after.
#[tokio::test]
async fn a_crash_around_the_close_leaves_no_pull_request_open() {
    for call in ["proposal_state", "close_proposal"] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_off("");
        let b = changed_by_hand(tmp.path(), &mock).await;
        let hold = mock.hold_next(call);
        let eng = b.eng.clone();
        let pass = tokio::spawn(async move { eng.reflection_restore_tick(Instant::now()).await });
        hold.reached.notified().await;
        pass.abort();
        let _ = pass.await;
        assert_eq!(move_record(&b)["step"]["name"], "waiting_merge", "{call}");
        let b = restarted(b, &mock).await;
        assert_moved(&b, &b.move_pass().await);
        let closes = mock.calls();
        let closes = closes.iter().filter(|c| *c == "close_proposal:1").count();
        assert_eq!(closes, 1, "{call}");
    }
}

/// GitHub takes the question and never answers it.
#[tokio::test]
async fn a_github_that_hangs_does_not_keep_the_move() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = changed_by_hand(tmp.path(), &mock).await;
    let _hold = mock.hold_next("proposal_state");
    let (logs, _capture) = crate::support::capture_logs();
    tokio::time::pause();
    let pass = b.eng.reflection_restore_tick(Instant::now());
    tokio::time::timeout(Duration::from_secs(60), pass)
        .await
        .expect("the pass hangs behind GitHub");
    tokio::time::resume();
    assert_moved(&b, &b.move_status().await);
    assert!(
        logs.any_contains("pull request #1 for eng may still be open"),
        "{:?}",
        logs.lines()
    );
}

#[tokio::test]
async fn a_waiting_move_is_cancelled_until_it_is_merged() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let refused = b.cancel_move("ada").await.unwrap_err();
    assert!(refused.contains("nothing to cancel"), "{refused}");

    b.move_home().await;
    let branch = move_branch(&b);
    let status = b.cancel_move("ada").await.unwrap();
    assert_eq!(status["step"], "declined", "{status}");
    assert_eq!(status["can_cancel"], false, "{status}");
    assert_eq!(status["home"], HOME, "{status}");
    assert_eq!(mock.branch_commit(&branch), None);
    assert!(mock.calls().contains(&"close_proposal:1".to_string()));

    b.move_home().await;
    merge(&mock, 2, &move_branch(&b));
    let refused = b.cancel_move("ada").await.unwrap_err();
    assert_eq!(
        refused,
        "the new evolve home of 'eng' is on GitHub already, so the move cannot be cancelled"
    );
    assert_moved(&b, &b.move_pass().await);
}

#[tokio::test]
async fn a_third_server_is_not_robbed() {
    for third in [Some(THIRD), None] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_off("sharing: direct\n");
        let b = connected(tmp.path(), &mock).await;
        let theirs = match third {
            Some(home) => off(home, "sharing: direct\n"),
            None => manifest("sharing: direct\n").into_bytes(),
        };
        let ours = text(&mock, "main", "MANIFEST.md").into_bytes();

        // Before the start.
        put_manifest(&mock, theirs.clone());
        let names = match third {
            Some(_) => "names https://third.example.com as the evolve home of 'eng' now",
            None => "names no evolve home for 'eng' now",
        };
        assert_eq!(
            b.try_move(HOME).await.unwrap_err(),
            format!(
                "MANIFEST.md on GitHub {names}; that is not what you confirmed, so nothing was started. Sync the domain, then look again"
            )
        );
        assert!(!move_file(&b).exists());

        // After it: the change was sent, and no answer came.
        put_manifest(&mock, ours);
        mock.set_offline_writes(true);
        b.move_home().await;
        assert_eq!(move_record(&b)["step"]["name"], "sending_home");
        mock.set_offline_writes(false);
        let moved = put_manifest(&mock, theirs);
        let status = b.move_pass().await;
        assert_eq!(mock.branch_commit("main"), Some(moved));
        assert_eq!(status["step"], "declined", "{status}");
        let named = third.unwrap_or("no server");
        assert_eq!(
            said(&status),
            format!(
                "MANIFEST.md on GitHub names {named} as the evolve home of 'eng' now, so the move ended and nothing was changed here; start it again if this server should be the home"
            )
        );
    }
}

/// A confirmed home that is this server's own is nothing to move, also while
/// the MANIFEST here is older than the one on GitHub.
#[tokio::test]
async fn this_server_is_no_home_to_move_from() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    put_manifest(&mock, off(OTHER, ""));
    let refused = b.try_move(OTHER).await.unwrap_err();
    assert!(refused.contains("nothing to move"), "{refused}");
    let refused = b.try_move(HOME).await.unwrap_err();
    assert!(refused.contains("not what you confirmed"), "{refused}");
    assert!(!move_file(&b).exists());
}

/// An ended move leaves no failure count behind: the first failure of the
/// next one is a new one in the log.
#[tokio::test]
async fn an_ended_move_forgets_its_failures() {
    for end in ["superseded", "cancelled", "done"] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_off("sharing: direct\n");
        let b = connected(tmp.path(), &mock).await;
        let (logs, _capture) = crate::support::capture_logs();
        mock.set_offline_writes(true);
        let status = b.move_home().await;
        assert!(status["last_error"].is_string(), "{status}");
        assert!(status["next_try"].is_string(), "{status}");
        mock.set_offline_writes(false);
        let ends = match end {
            "superseded" => {
                put_manifest(&mock, off(THIRD, "sharing: direct\n"));
                b.move_pass().await
            }
            "cancelled" => b.cancel_move("ada").await.unwrap(),
            _ => b.move_pass().await,
        };
        let step = if end == "done" { "done" } else { "declined" };
        assert_eq!(ends["step"], step, "{ends}");
        assert_eq!(ends["next_try"], Value::Null, "{ends}");

        put_manifest(&mock, off(HOME, "sharing: direct\n"));
        b.pull().await;
        mock.set_offline_writes(true);
        b.move_home().await;
        let lines = logs.lines();
        let first = lines
            .iter()
            .filter(|line| line.starts_with("WARN") && line.contains("evolve home move failing"));
        assert_eq!(first.count(), 2, "{end}: {lines:?}");
    }
}

#[tokio::test]
async fn a_manifest_conflict_waits_for_a_person() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let b = connected(tmp.path(), &mock).await;
    write_manifest(
        &b,
        b.local_manifest().replace(HOME, "https://mine.example.com"),
    );
    let status = b.move_home().await;
    assert_eq!(status["step"], "changing_home", "{status}");
    assert_eq!(
        said(&status),
        "MANIFEST.md of 'eng' has a sync conflict; resolve it with this server as the evolve_home, then the move goes on"
    );
    assert_eq!(status["can_cancel"], false, "{status}");
    assert_eq!(b.move_pass().await["step"], "changing_home");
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
    assert_moved(&b, &b.move_pass_at(Instant::now()).await);
}

/// The record says where the move stood; the memory of the old process is
/// gone.
#[tokio::test]
async fn a_restart_goes_on_at_every_step() {
    // By pull request.
    for step in [
        "changing_home",
        "sending_home",
        "waiting_merge",
        "home_landed",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_off("");
        let b = connected(tmp.path(), &mock).await;
        b.move_home().await;
        let branch = move_branch(&b);
        if step == "home_landed" {
            merge(&mock, 1, &branch);
        }
        if step != "waiting_merge" {
            patch_step(&b, json!({"name": step}));
        }
        let b = restarted(b, &mock).await;
        let mut status = b.move_pass().await;
        if step != "home_landed" {
            assert_eq!(status["step"], "waiting_merge", "{step}: {status}");
            assert_eq!(status["number"], 1, "{step}");
            merge(&mock, 1, &branch);
            let b = restarted(b, &mock).await;
            status = b.move_pass().await;
            assert_moved(&b, &status);
        } else {
            assert_moved(&b, &status);
        }
        assert_eq!(mock.proposal_body(2), None, "{step}: one pull request");
    }
    // Direct, stopped before the commit and after it.
    for (step, landed) in [
        ("changing_home", false),
        ("sending_home", false),
        ("sending_home", true),
        ("home_landed", true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_off("sharing: direct\n");
        let b = connected(tmp.path(), &mock).await;
        let before = mock.branch_commit("main").unwrap();
        mock.set_offline_writes(true);
        b.move_home().await;
        mock.set_offline_writes(false);
        patch_step(&b, json!({"name": step}));
        if landed {
            put_manifest(&mock, off(OTHER, "sharing: direct\n"));
        }
        let b = restarted(b, &mock).await;
        assert_moved(&b, &b.move_pass().await);
        let head = mock.branch_commit("main").unwrap();
        assert_eq!(
            mock.commit_parents(&head),
            Some(vec![before]),
            "{step}, landed {landed}: one commit"
        );
        assert_eq!(mock.proposal_body(1), None);
    }
}

#[tokio::test]
async fn a_mark_of_a_declined_claim_goes_with_the_move() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    std::fs::write(mark(&b), OTHER).unwrap();
    b.move_home().await;
    mock.set_proposal_state(1, ProposalState::Declined);
    assert_eq!(b.move_pass().await["step"], "declined");
    assert!(mark(&b).exists(), "nothing moved");

    b.move_home().await;
    merge(&mock, 2, &move_branch(&b));
    assert_moved(&b, &b.move_pass().await);
    assert!(!mark(&b).exists());

    // Stopped after the pull, before the end was saved.
    std::fs::write(mark(&b), OTHER).unwrap();
    patch_step(&b, json!({"name": "home_landed"}));
    let b = restarted(b, &mock).await;
    assert_moved(&b, &b.move_pass().await);
    assert!(!mark(&b).exists());
}

/// A takeover takes the evolve home along when both were the old server.
#[tokio::test]
async fn a_mark_of_a_declined_claim_goes_with_a_takeover_that_brings_the_evolve_home() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, &format!("evolve_home: {HOME}\n"));
    let b = new_server(tmp.path(), &mock).await;
    std::fs::write(mark(&b), OTHER).unwrap();
    b.start().await;
    mock.set_proposal_state(1, ProposalState::Declined);
    assert_eq!(b.pass().await["step"], "declined");
    assert!(mark(&b).exists(), "nothing moved");
    b.start().await;
    assert_eq!(b.cancel("ada").await.unwrap()["step"], "declined");
    assert!(mark(&b).exists(), "cancelled");

    b.start().await;
    assert!(mark(&b).exists(), "not merged yet");
    merge(&mock, 3, &takeover_branch(&b));
    b.pull().await;
    assert_taken_over(&b).await;
    assert!(b.local_manifest().contains(MOVED));
    assert!(!mark(&b).exists());

    // Stopped after the pull, before the next step was saved.
    std::fs::write(mark(&b), OTHER).unwrap();
    patch_record(&b, json!({"step": {"name": "home_landed"}}));
    let b = restarted(b, &mock).await;
    assert_eq!(b.pass().await["step"], "done");
    assert!(!mark(&b).exists());
}

#[tokio::test]
async fn a_mark_of_a_declined_claim_stays_when_the_evolve_home_does_not_come_along() {
    for line in [format!("evolve_home: {THIRD}\n"), String::new()] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, &format!("sharing: direct\n{line}"));
        let b = new_server(tmp.path(), &mock).await;
        std::fs::write(mark(&b), OTHER).unwrap();
        b.start().await;
        assert_taken_over(&b).await;
        assert!(mark(&b).exists(), "{line:?}");
    }
}

#[tokio::test]
async fn a_backup_on_hold_stays_on_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, &format!("sharing: direct\nevolve_home: {HOME}\n"));
    let b = connected(tmp.path(), &mock).await;
    let held = json!({
        "v": 1, "step": {"name": "backup_held", "head": "abc"},
        "old_home": HOME, "new_home": OTHER, "by": "ada",
        "started_at": "2026-12-21T14:02:00Z",
    })
    .to_string();
    std::fs::write(record_file(&b), &held).unwrap();
    assert_eq!(b.move_status().await["refusal"], Value::Null);
    assert_moved(&b, &b.move_home().await);
    b.move_pass().await;
    assert_eq!(std::fs::read_to_string(record_file(&b)).unwrap(), held);
}

const TAKEOVER_RUNS: &str = "a takeover or restore of the Reflection of 'eng' runs; wait until it is done, or cancel it, then move the evolve home";
const MOVE_RUNS: &str = "the evolve home of 'eng' is moving to this server, which changes the same file; wait until it is done, or cancel it, then take the Reflection over";

#[tokio::test]
async fn one_home_change_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, &format!("evolve_home: {HOME}\n"));
    let b = new_server(tmp.path(), &mock).await;
    b.start().await;
    assert_eq!(b.try_move(HOME).await.unwrap_err(), TAKEOVER_RUNS);
    assert_eq!(b.move_status().await["refusal"], TAKEOVER_RUNS);
    assert_eq!(b.move_rows().await[0]["refusal"], TAKEOVER_RUNS);
    assert!(!move_file(&b).exists());
    b.cancel("ada").await.unwrap();

    let status = b.move_home().await;
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(b.try_start().await.unwrap_err(), MOVE_RUNS);
    assert_eq!(b.status().await["refusal"], MOVE_RUNS);
    let preview = b.eng.reflection_takeover_preview("eng").await;
    assert_eq!(preview.unwrap_err().to_string(), MOVE_RUNS);
    let list = b.eng.reflection_takeovers().await.unwrap();
    assert_eq!(list["domains"][0]["refusal"], MOVE_RUNS, "{list}");
    assert_eq!(b.status().await["step"], "declined", "none was started");
}

/// The Reflection is at home here, and only the evolve home is elsewhere.
async fn home_with_a_waiting_move(tmp: &Path, mock: &Arc<MockProvider>) -> Instance {
    let b = home_with_other_pages(tmp, mock).await;
    let status = b.try_move(THIRD).await.unwrap();
    assert_eq!(status["step"], "waiting_merge", "{status}");
    b
}

#[tokio::test]
async fn a_restore_on_the_home_starts_while_a_move_waits() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, &format!("evolve_home: {THIRD}\n"));
    let b = home_with_a_waiting_move(tmp.path(), &mock).await;
    let status = b.status().await;
    assert_eq!(status["mode"], "restore", "{status}");
    assert_eq!(status["refusal"], Value::Null, "{status}");
    b.eng.reflection_takeover_preview("eng").await.unwrap();
    b.start().await;
    assert_taken_over(&b).await;
    assert_eq!(b.move_status().await["step"], "waiting_merge");
}

/// A restore holds the lock of the domain's steps for as long as it takes.
#[tokio::test]
async fn neither_a_start_nor_a_cancel_hangs_behind_a_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, &format!("evolve_home: {THIRD}\n"));
    let b = home_with_a_waiting_move(tmp.path(), &mock).await;
    let hold = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let restore = tokio::spawn(async move {
        eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .unwrap()
    });
    hold.reached().await;
    let status = b.move_status().await;
    assert_eq!(status["can_cancel"], false, "{status}");
    assert_eq!(b.move_rows().await[0]["can_cancel"], false);
    let at_once = Duration::from_secs(10);
    let refused = tokio::time::timeout(at_once, b.cancel_move("ada")).await;
    assert_eq!(
        refused.expect("the cancel hangs").unwrap_err(),
        "a restore of the Reflection of 'eng' runs; wait until it is done, then cancel the move"
    );
    let refused = tokio::time::timeout(at_once, b.try_move(THIRD)).await;
    assert_eq!(
        refused.expect("the start hangs").unwrap_err(),
        TAKEOVER_RUNS
    );
    assert_eq!(b.move_status().await["step"], "waiting_merge");
    hold.release();
    restore.await.unwrap();
    assert_taken_over(&b).await;
    assert_eq!(b.move_status().await["can_cancel"], true);
    let status = b.cancel_move("ada").await.unwrap();
    assert_eq!(status["step"], "declined", "{status}");
}

/// The restore starts while the move already waits for the lock: it still does
/// not hang.
#[tokio::test]
async fn a_start_that_waits_gives_up_when_a_takeover_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, &format!("sharing: direct\nevolve_home: {HOME}\n"));
    let b = new_server(tmp.path(), &mock).await;
    let downloads = mock.tarball_calls();
    let gate = mock.block_tarball();
    let swap = b.eng.hold_next_reflection_swap();
    let eng = b.eng.clone();
    let takeover = tokio::spawn(async move {
        eng.start_reflection_takeover("eng", ShareActor::Owner, "owner")
            .await
            .unwrap()
    });
    while mock.tarball_calls() == downloads {
        tokio::task::yield_now().await;
    }
    assert!(!record_file(&b).exists(), "the takeover saved nothing yet");
    let start = async {
        tokio::time::timeout(Duration::from_secs(10), b.try_move(HOME))
            .await
            .expect("the start hangs")
    };
    let open = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.send(true).unwrap();
    };
    let (refused, ()) = tokio::join!(start, open);
    assert_eq!(refused.unwrap_err(), TAKEOVER_RUNS);
    swap.reached().await;
    swap.release();
    takeover.await.unwrap();
    assert_taken_over(&b).await;
}

/// A move and a takeover that both wait, which no start makes. Answers the
/// branch of the takeover (pull request 1) and the one of the move (2).
async fn both_waiting(b: &Instance) -> (String, String) {
    b.start().await;
    let takeover = std::fs::read(record_file(b)).unwrap();
    std::fs::remove_file(record_file(b)).unwrap();
    let status = b.move_home().await;
    assert_eq!(status["number"], 2, "{status}");
    std::fs::write(record_file(b), takeover).unwrap();
    assert_eq!(b.status().await["step"], "waiting_merge");
    (takeover_branch(b), move_branch(b))
}

#[tokio::test]
async fn both_records_waiting_end_on_their_own() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_with(HOME, &format!("evolve_home: {HOME}\n"));
    let b = new_server(tmp.path(), &mock).await;
    let (takeover, moved) = both_waiting(&b).await;
    let waiting = b.pass().await;
    assert_eq!(waiting["step"], "waiting_merge", "{waiting}");
    assert_eq!(b.move_status().await["step"], "waiting_merge");

    put_manifest(
        &mock,
        manifest_of(OTHER, &format!("evolve_home: {OTHER}\n")),
    );
    mock.set_proposal_state(1, ProposalState::Merged);
    mock.set_proposal_state(2, ProposalState::Merged);
    let hours = Duration::from_secs(3 * 3600);
    b.move_pass_at(later() + hours).await;
    assert_moved(&b, &b.move_pass_at(later() + hours * 2).await);
    assert_taken_over(&b).await;
    b.move_pass_at(later() + hours * 3).await;
    for branch in [takeover, moved] {
        assert_eq!(mock.branch_commit(&branch), None, "{branch}");
    }
}

/// The branches of both are in one file.
#[tokio::test]
async fn no_branch_goes_while_either_change_waits() {
    for first in [1, 2] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = forge_with(HOME, &format!("evolve_home: {HOME}\n"));
        let b = new_server(tmp.path(), &mock).await;
        let branches = both_waiting(&b).await;
        let there =
            || [&branches.0, &branches.1].map(|branch| mock.branch_commit(branch).is_some());
        mock.set_proposal_state(first, ProposalState::Declined);
        let hours = Duration::from_secs(3 * 3600);
        for n in 1..3 {
            b.move_pass_at(later() + hours * n).await;
            assert_eq!(there(), [true, true], "pull request {first} was closed");
        }
        let ended =
            [b.status().await, b.move_status().await].map(|status| status["step"] == "declined");
        assert_eq!(ended, [first == 1, first == 2]);

        mock.set_proposal_state(3 - first, ProposalState::Declined);
        for n in 3..5 {
            b.move_pass_at(later() + hours * n).await;
        }
        assert_eq!(there(), [false, false]);
    }
}

#[tokio::test]
async fn an_unshared_line_here_is_no_finished_move() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    b.move_home().await;
    write_manifest(&b, off(OTHER, ""));
    let status = b.move_pass().await;
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(status["home"], HOME, "{status}");
    merge(&mock, 1, &move_branch(&b));
    b.move_pass_at(later() + Duration::from_secs(3600)).await;
    assert_moved(&b, &b.move_status().await);
}

/// The MANIFEST drafts of the owner on `eng`.
async fn manifest_drafts(b: &Instance) -> Vec<String> {
    let store = b.eng.store();
    let store = store.lock().await;
    let id = store.domain_id("eng").await.unwrap().unwrap();
    let drafts = store.overlay_entries(id, "owner").await.unwrap();
    drafts
        .into_iter()
        .filter(|draft| draft.path == "MANIFEST.md")
        .map(|draft| draft.content)
        .collect()
}

#[tokio::test]
async fn a_domain_that_reviews_changes_moves_too() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    b.eng
        .set_review_mode(
            "eng",
            Some(crystalline_core::config::ReviewMode::Overlay),
            crystalline_service::ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let answer = b
        .eng
        .change_domain_settings(
            "eng",
            &BTreeMap::new(),
            &["evolve_home".to_string()],
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(answer["draft"], true, "{answer}");
    let draft = manifest_drafts(&b).await;
    assert_eq!(draft.len(), 1);
    assert!(!draft[0].contains("evolve_home"), "{draft:?}");

    let status = b.move_home().await;
    assert_eq!(status["step"], "waiting_merge", "{status}");
    merge(&mock, 1, &move_branch(&b));
    b.pull().await;
    assert_moved(&b, &b.move_pass_at(Instant::now()).await);
    assert_eq!(manifest_drafts(&b).await, draft, "the draft is not lost");
    // Both changed the line, so its author decides.
    let conflicts = b.eng.draft_conflicts("eng", "owner").await.unwrap();
    let paths: Vec<&str> = conflicts.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, ["MANIFEST.md"]);
}

#[tokio::test]
async fn a_read_only_domain_or_server_moves_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let whole = b.local_manifest();
    write_manifest(&b, off(HOME, "read_only: on\n"));
    let rows = b.move_rows().await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["home"], HOME);
    let refusal = rows[0]["refusal"].as_str().unwrap();
    assert!(refusal.contains("'eng' is read-only"), "{refusal}");
    assert_eq!(b.try_move(HOME).await.unwrap_err(), refusal);
    assert!(!move_file(&b).exists());

    write_manifest(&b, whole);
    b.move_home().await;
    let b = read_only(b, &mock).await;
    let calls = mock.calls();
    let status = b.move_pass().await;
    assert_eq!(mock.calls(), calls, "nothing is asked");
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(status["can_cancel"], false, "{status}");
    assert!(said(&status).contains("read-only"), "{status}");
    assert_eq!(status["next_try"], Value::Null, "{status}");
    assert!(b.cancel_move("ada").await.is_err());
    // Merged and pulled, it still ends only where something may be written.
    merge(&mock, 1, &move_branch(&b));
    assert_eq!(b.move_pass().await["step"], "waiting_merge");
    let b = restarted(b, &mock).await;
    assert_moved(&b, &b.move_pass().await);
}

/// The status, the list and the start refuse with the same sentence, and
/// nothing is written.
async fn assert_move_refused(b: &Instance, says: &str) {
    let status = b.move_status().await;
    let refusal = status["refusal"].as_str().unwrap_or_default();
    assert!(refusal.contains(says), "{says}: {status}");
    assert_eq!(b.move_rows().await[0]["refusal"], refusal);
    assert_eq!(b.try_move(HOME).await.unwrap_err(), refusal);
    assert!(!move_file(b).exists());
}

/// The same folders with the config changed by `edit`.
async fn reconfigured(
    b: &Instance,
    mock: &Arc<MockProvider>,
    edit: impl Fn(&mut GlobalConfig),
) -> Instance {
    let mut cfg: GlobalConfig = load_yaml(&b.dir.join("config.yaml")).unwrap();
    edit(&mut cfg);
    let store = TursoStore::open_in_memory().await.unwrap();
    let eng = Engine::new(Arc::new(StoreLock::new(store)), cfg, None, None)
        .with_origin_provider(mock.clone())
        .with_origins_dir(b.dir.join("origins"))
        .with_state_dir(b.dir.clone());
    eng.sync(None).await.unwrap();
    Instance {
        eng: Arc::new(eng),
        dir: b.dir.clone(),
    }
}

#[tokio::test]
async fn every_reason_against_a_move_is_a_sentence() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let b = connected(tmp.path(), &mock).await;
    let main = mock.branch_commit("main");
    let off_github = reconfigured(&b, &mock, |cfg| {
        cfg.github.as_mut().unwrap().enabled = Some(false);
    })
    .await;
    assert_move_refused(&off_github, "GitHub").await;
    let no_url = reconfigured(&b, &mock, |cfg| {
        cfg.service.as_mut().unwrap().public_url = None;
    })
    .await;
    assert_move_refused(&no_url, "set service.public_url").await;

    // Not connected to GitHub at all.
    let local = reconfigured(&b, &mock, |cfg| {
        cfg.domains.get_mut("eng").unwrap().origin = None;
    })
    .await;
    let status = local.move_status().await;
    assert_eq!(status["home"], Value::Null, "{status}");
    assert_eq!(status["refusal"], Value::Null, "{status}");
    assert!(local.move_rows().await.is_empty());
    assert_eq!(
        local.try_move(HOME).await.unwrap_err(),
        "no other server is the evolve home of 'eng', so there is nothing to move"
    );
    assert!(
        local
            .cancel_move("ada")
            .await
            .unwrap_err()
            .contains("nothing to cancel")
    );

    // While it is renamed.
    let hold = b.eng.hold_rename_after(RenameStep::IndexRow);
    let eng = b.eng.clone();
    let rename = tokio::spawn(async move {
        eng.rename_domain("eng", "ops", true, &Scope::Unrestricted)
            .await
            .map(|_| ())
    });
    hold.reached().await;
    let status = b.move_status().await;
    let refusal = status["refusal"].as_str().unwrap_or_default();
    assert!(refusal.contains("being renamed"), "{status}");
    assert_eq!(b.try_move(HOME).await.unwrap_err(), refusal);
    assert!(!move_file(&b).exists());
    hold.release();
    rename.await.unwrap().unwrap();
    b.eng
        .rename_domain("ops", "eng", true, &Scope::Unrestricted)
        .await
        .unwrap();

    // The folder is not there.
    let root = b.root();
    let away = b.dir.join("away");
    std::fs::rename(&root, &away).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let refused = b.try_move(HOME).await.unwrap_err();
    assert!(refused.contains("holds no MANIFEST.md"), "{refused}");
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::rename(&away, &root).unwrap();
    assert_eq!(mock.branch_commit("main"), main);

    // An open sync conflict.
    let deploy = |at: &str| engram("Deploy", "runbooks/deploy", &format!("- [fact] at {at}"));
    let head = mock.add_commit(BTreeMap::from([
        ("MANIFEST.md".to_string(), off(HOME, "sharing: direct\n")),
        (
            "runbooks/deploy.md".to_string(),
            deploy("noon").into_bytes(),
        ),
    ]));
    mock.set_branch("main", &head);
    std::fs::write(b.root().join("runbooks/deploy.md"), deploy("dawn")).unwrap();
    b.pull().await;
    assert_move_refused(
        &b,
        "open sync conflicts; resolve them first: runbooks/deploy.md",
    )
    .await;
    assert_eq!(mock.branch_commit("main"), Some(head));
    assert_eq!(mock.proposal_body(1), None);
}

/// On a shared database the instance that holds the domain does it.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn an_instance_that_does_not_hold_the_domain_moves_nothing_on_postgres() {
    let Some(scratch) = crate::fixture::scratch_schema() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let b = connected(tmp.path(), &mock).await;
    let mut both = Vec::new();
    for id in ["alpha", "beta"] {
        let store = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
            .await
            .unwrap();
        let store: Arc<StoreLock<dyn crystalline_index::Store>> = Arc::new(StoreLock::new(store));
        let eng = Engine::new(
            store,
            load_yaml(&b.dir.join("config.yaml")).unwrap(),
            None,
            Some(b.dir.join("config.yaml")),
        )
        .with_origin_provider(mock.clone())
        .with_origins_dir(b.dir.join("origins"))
        .with_state_dir(b.dir.clone())
        .with_instance_id(id.to_string());
        eng.sync(None).await.unwrap();
        both.push(Instance {
            eng: Arc::new(eng),
            dir: b.dir.clone(),
        });
    }
    let free = both[0].move_status().await;
    assert_eq!(free["refusal"], Value::Null, "{free}");
    assert_move_refused(&both[1], "is served by another instance").await;
    // The host took the domain over from another machine, and files of that
    // machine are still missing.
    {
        let store = both[0].eng.store();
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
    assert_move_refused(&both[0], "are still missing here").await;
}

#[tokio::test]
async fn the_list_names_only_homes_elsewhere() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let dir = tmp.path().join("b");
    let elsewhere = format!("evolve_home: {HOME}\n");
    let with_reflection = format!("reflection: on\nreflection_home: {HOME}\n{elsewhere}");
    let waits = json!({
        "v": 1, "step": {"name": "waiting_merge", "number": 7, "url": "https://github.test/7"},
        "old_home": HOME, "new_home": OTHER, "by": "ada",
        "started_at": "2026-12-28T10:00:00Z", "key": "evolve",
    })
    .to_string();
    let domains = [
        ("waits", elsewhere.as_str(), true, Some(waits.as_str())),
        ("bad-record", &elsewhere, true, Some("{ half")),
        ("plain", &elsewhere, true, None),
        ("reflects", &with_reflection, true, None),
        ("here", MOVED, true, None),
        ("homeless", "", true, None),
        ("local", &elsewhere, false, None),
    ];
    let mut files = Tree::new();
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = GlobalConfig {
        github: Some(crystalline_core::config::GitHubConfig {
            enabled: Some(true),
            ..Default::default()
        }),
        service: Some(crystalline_core::config::ServiceConfig {
            public_url: Some(OTHER.into()),
            ..Default::default()
        }),
        domains_root: Some(dir.join("domains")),
        ..GlobalConfig::default()
    };
    for (name, lines, connected, record) in domains {
        let root = dir.join("domains").join(name);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("MANIFEST.md"), manifest(lines)).unwrap();
        files.insert(format!("{name}/MANIFEST.md"), manifest(lines).into_bytes());
        let mut entry = DomainEntry::file(root);
        entry.origin = connected.then(|| OriginConfig {
            repo: REPO.into(),
            path: Some(name.to_string()),
            branch: None,
            poll_secs: None,
        });
        cfg.domains.insert(name.to_string(), entry);
        if let Some(record) = record {
            let state = dir.join("origins").join(name);
            std::fs::create_dir_all(&state).unwrap();
            std::fs::write(state.join("evolve-home-move.json"), record).unwrap();
        }
    }
    mock.set_branch("main", &mock.add_commit(files));
    save_yaml(&dir.join("config.yaml"), &cfg).unwrap();
    let b = instance(&dir, mock.clone(), OTHER).await;
    b.eng.domain_add_virtual("cloud").await.unwrap();

    let asked = || {
        (
            mock.calls().len(),
            mock.branch_head_calls(),
            mock.read_file_calls().len(),
        )
    };
    let before = asked();
    let rows = b.move_rows().await;
    assert_eq!(asked(), before, "no call to GitHub");
    let names: Vec<&str> = rows.iter().filter_map(|r| r["domain"].as_str()).collect();
    assert_eq!(names, ["bad-record", "plain", "reflects", "waits"]);
    assert!(rows.iter().all(|row| row["home"] == HOME), "{rows:?}");
    let offered = |name: &str| {
        json!({
            "domain": name, "home": HOME, "step": "none", "refusal": null,
            "number": null, "url": null, "last_error": null, "next_try": null,
            "can_cancel": false,
        })
    };
    assert_eq!(rows[1], offered("plain"));
    assert_eq!(rows[2], offered("reflects"));
    assert_eq!(rows[0]["step"], Value::Null, "{rows:?}");
    assert!(said(&rows[0]).contains("move of the evolve home cannot be read"));
    assert_eq!(
        rows[0]["refusal"],
        Value::Null,
        "a new start is the way out"
    );
    assert_eq!(rows[3]["step"], "waiting_merge", "{rows:?}");
    assert_eq!(rows[3]["number"], 7);
    assert_eq!(rows[3]["url"], "https://github.test/7");
    assert_eq!(rows[3]["can_cancel"], true);
    assert_eq!(
        b.eng.evolve_home_move_status("cloud").await.unwrap()["home"],
        Value::Null
    );
}

#[tokio::test]
async fn a_start_writes_over_a_record_that_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let b = connected(tmp.path(), &mock).await;
    std::fs::write(move_file(&b), "{ half").unwrap();
    assert_moved(&b, &b.move_home().await);
}

#[tokio::test]
async fn done_is_not_said_of_a_home_that_moved_on() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let b = connected(tmp.path(), &mock).await;
    assert_moved(&b, &b.move_home().await);
    assert!(b.move_rows().await.is_empty());
    put_manifest(&mock, off(THIRD, "sharing: direct\n"));
    b.pull().await;
    let status = b.move_status().await;
    assert_eq!(status["step"], "none", "{status}");
    assert_eq!(status["home"], THIRD, "{status}");
    assert_eq!(status["old_home"], Value::Null, "{status}");
    assert_eq!(b.try_move(THIRD).await.unwrap()["step"], "done");
}

#[tokio::test]
async fn a_rename_carries_the_move_and_unregistering_drops_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    b.move_home().await;
    let branch = move_branch(&b);
    b.eng
        .rename_domain("eng", "ops", true, &Scope::Unrestricted)
        .await
        .unwrap();
    let status = async || b.eng.evolve_home_move_status("ops").await.unwrap();
    assert_eq!(status().await["step"], "waiting_merge");
    assert!(
        status().await["next_try"].is_string(),
        "the wait goes along"
    );
    merge(&mock, 1, &branch);
    b.eng.reflection_restore_tick(later()).await;
    assert_eq!(status().await["step"], "done");
    let record = b.dir.join("origins/ops/evolve-home-move.json");
    assert!(record.exists());
    b.eng
        .unregister_domain("ops", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert!(!record.exists());
}

/// A start without a usable credential saves nothing, and one whose change
/// failed is taken over by the next admin.
#[tokio::test]
async fn a_failed_start_by_one_admin_goes_on_with_another() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    b.eng.refuse_next_personal_credential();
    b.try_move(HOME).await.unwrap_err();
    assert!(!move_file(&b).exists(), "a credential that cannot write");
    mock.set_offline_writes(true);
    b.move_home().await;
    let branch = move_branch(&b);
    mock.set_offline_writes(false);
    let status = b
        .eng
        .start_evolve_home_move("eng", HOME, guest("ada"), "ada")
        .await
        .unwrap();
    assert_eq!(status["step"], "waiting_merge", "{status}");
    assert_eq!(move_record(&b)["by"], "ada");
    assert_eq!(move_branch(&b), branch);
}

#[tokio::test]
async fn two_admins_at_once_make_one_pull_request() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("");
    let b = connected(tmp.path(), &mock).await;
    let (one, two) = tokio::join!(b.move_home(), b.move_home());
    for status in [&one, &two, &b.move_home().await] {
        assert_eq!(status["step"], "waiting_merge", "{status}");
        assert_eq!(status["number"], 1);
    }
    assert_eq!(mock.proposal_body(2), None);
}

#[tokio::test]
async fn the_old_server_refuses_a_scheduled_run_after_its_pull() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = forge_off("sharing: direct\n");
    let a = instance(&tmp.path().join("a"), mock.clone(), HOME).await;
    a.connect().await;
    let take = async || {
        a.eng
            .automation_lease_take(Loop::Evolve, "eng", "k8s", &Scope::Unrestricted)
            .await
    };
    let taken = take().await.unwrap();
    a.eng
        .automation_lease_release(
            Loop::Evolve,
            "eng",
            taken["token"].as_str().unwrap(),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let b = connected(tmp.path(), &mock).await;
    assert_moved(&b, &b.move_home().await);
    a.pull().await;
    assert_eq!(
        take().await.unwrap_err().to_string(),
        "runs on https://other.example.com"
    );
}
