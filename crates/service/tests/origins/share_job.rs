//! A share runs as a job of its own (`Engine::start_share`): a caller that
//! goes away does not stop it, one domain runs one share at a time, and what
//! the job did is kept in memory until the next share of that domain starts.
//!
//! Every test runs against `crate::support::MockProvider`, whose commit gate
//! holds a share between its file upload and its commit.

use std::sync::Arc;
use std::time::Duration;

use crate::origin::{direct_team, engine_with};
use crate::support::MockProvider;
use crystalline_service::engine::{
    EngineError, SHARE_SHUTDOWN_WAIT, ShareActor, ShareJob, ShareJobState, ShareRequest, ShareRun,
    ShareStep,
};

/// Waits until the domain's job matches `done`, or fails after ten seconds.
async fn wait_for(
    eng: &crystalline_service::Engine,
    domain: &str,
    what: &str,
    done: impl Fn(&ShareJob) -> bool,
) -> ShareJob {
    for _ in 0..1000 {
        if let Some(job) = eng.share_job(domain)
            && done(&job)
        {
            return job;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "the share of '{domain}' never got to {what}: {:?}",
        eng.share_job(domain)
    );
}

fn at_the_commit(job: &ShareJob) -> bool {
    matches!(
        job.state,
        ShareJobState::Running {
            step: ShareStep::Committing,
            ..
        }
    )
}

fn finished(job: &ShareJob) -> bool {
    !matches!(job.state, ShareJobState::Running { .. })
}

/// The MCP tool and the CLI wait for the share, and a session that closes
/// while they wait drops that wait. The share goes on: the commit still
/// reaches the forge, and the job records it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_survives_its_caller_going_away() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, _origins) = direct_team(&tmp, mock.clone()).await;
    let eng = Arc::new(eng);
    let gate = mock.block_commit();

    let caller = tokio::spawn({
        let eng = eng.clone();
        async move {
            eng.run_share("brand", ShareRequest::default(), ShareActor::Owner, None)
                .await
        }
    });
    let running = wait_for(&eng, "brand", "its commit", at_the_commit).await;
    assert_eq!(
        running.state,
        ShareJobState::Running {
            files_total: 1,
            files_sent: 1,
            step: ShareStep::Committing,
        },
        "the one new file went up before the commit: {running:?}"
    );
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());

    gate.send(true).unwrap();
    let job = wait_for(&eng, "brand", "its end", finished).await;
    let ShareJobState::Done(result) = &job.state else {
        panic!("the share ended without its result: {job:?}");
    };
    assert_eq!(result["outcome"], "committed", "{result}");
    assert_eq!(
        mock.branch_commit("main").unwrap(),
        result["sha"].as_str().unwrap(),
        "the commit reached the forge after its caller left"
    );
}

/// One share per domain at a time: a second one is refused and the refusal
/// says who started the running one and when. Once it ends, the next share
/// starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_share_of_a_running_domain_is_refused_with_who_and_when() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, _origins) = direct_team(&tmp, mock.clone()).await;
    let eng = Arc::new(eng);
    let gate = mock.block_commit();

    let first = eng
        .start_share(
            "brand",
            ShareRequest::default(),
            ShareActor::Account("ada".to_string()),
        )
        .await
        .unwrap();
    assert_eq!(first.actor, "ada");
    assert_eq!(first.domain, "brand");
    wait_for(&eng, "brand", "its commit", at_the_commit).await;

    let refused = eng
        .start_share("brand", ShareRequest::default(), ShareActor::Owner)
        .await
        .unwrap_err();
    let EngineError::Conflict(message) = refused else {
        panic!("a conflict, not {refused:?}");
    };
    assert_eq!(
        message,
        format!(
            "A share of 'brand' is already running, started by ada at {}. Wait for it to finish.",
            first.started.rfc3339_secs_z()
        )
    );
    assert_eq!(
        eng.share_job("brand").unwrap().id,
        first.id,
        "the refusal left the running job alone"
    );

    gate.send(true).unwrap();
    wait_for(&eng, "brand", "its end", finished).await;
    let next = eng
        .run_share("brand", ShareRequest::default(), ShareActor::Owner, None)
        .await
        .unwrap();
    let ShareRun::Finished(next) = next else {
        panic!("a share with no wait always finishes: {next:?}");
    };
    assert_eq!(next["outcome"], "nothing_to_share", "{next}");
}

/// The jobs live in memory: an engine that starts over the same state knows
/// of no share, whatever the one before it ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_restart_the_status_route_says_no_share_ran() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, origins) = direct_team(&tmp, mock.clone()).await;
    let eng = Arc::new(eng);
    eng.run_share("brand", ShareRequest::default(), ShareActor::Owner, None)
        .await
        .unwrap();
    assert!(eng.share_job("brand").is_some());

    let restarted = engine_with(
        &tmp.path().join("config.yaml"),
        &origins,
        mock.clone(),
        true,
        false,
    )
    .await
    .with_origin_provider_login("instance-gh");
    assert!(
        restarted.share_job("brand").is_none(),
        "{:?}",
        restarted.share_job("brand")
    );
}

/// A stopping server waits for a running share: the share held at its
/// commit keeps the wait open, and the commit lands before the wait ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_waits_for_a_running_share_to_land() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, _origins) = direct_team(&tmp, mock.clone()).await;
    let eng = Arc::new(eng);
    let before = mock.branch_commit("main").unwrap();
    let gate = mock.block_commit();
    eng.start_share("brand", ShareRequest::default(), ShareActor::Owner)
        .await
        .unwrap();
    wait_for(&eng, "brand", "its commit", at_the_commit).await;
    assert!(eng.share_running());

    let shutdown = tokio::spawn({
        let eng = eng.clone();
        async move { eng.wait_for_running_shares(SHARE_SHUTDOWN_WAIT).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !shutdown.is_finished(),
        "the stop waits while the share runs"
    );
    assert_eq!(mock.branch_commit("main").unwrap(), before);

    gate.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), shutdown)
        .await
        .expect("the stop ends once the share has")
        .unwrap();
    assert!(!eng.share_running());
    let job = eng.share_job("brand").unwrap();
    let ShareJobState::Done(result) = &job.state else {
        panic!("the share ended without its result: {job:?}");
    };
    assert_eq!(
        mock.branch_commit("main").unwrap(),
        result["sha"].as_str().unwrap(),
        "the commit landed before the stop finished"
    );
}

/// The wait is bounded: a share still running when the limit runs out is
/// named in a warning, and the stop goes on.
#[tokio::test]
async fn a_shutdown_cuts_a_share_that_outlasts_its_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, _origins) = direct_team(&tmp, mock.clone()).await;
    let eng = Arc::new(eng);
    let _gate = mock.block_commit();
    let (logs, _guard) = crate::support::capture_logs();
    eng.start_share("brand", ShareRequest::default(), ShareActor::Owner)
        .await
        .unwrap();
    wait_for(&eng, "brand", "its commit", at_the_commit).await;

    eng.wait_for_running_shares(Duration::from_millis(200))
        .await;
    assert!(eng.share_running(), "the share was not waited out");
    let lines = logs.lines();
    assert!(
        lines.iter().any(|l| l.starts_with("INFO")
            && l.contains("waiting for a running share")
            && l.contains("brand")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("WARN")
            && l.contains("share cut by shutdown")
            && l.contains("brand")),
        "{lines:#?}"
    );
}

/// A share the caller can act on is refused at WARN `share refused`, never
/// at ERROR; a fault of the forge is ERROR `share failed`.
#[tokio::test]
async fn a_refused_share_logs_a_warning_and_a_fault_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, _origins) = direct_team(&tmp, mock.clone()).await;
    let eng = Arc::new(eng);
    let (logs, _guard) = crate::support::capture_logs();

    // The amend refusal: a direct domain has no proposal to amend.
    let refused = eng
        .run_share(
            "brand",
            ShareRequest {
                proposal: Some(12),
                ..ShareRequest::default()
            },
            ShareActor::Owner,
            None,
        )
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("no proposal to amend"),
        "{refused}"
    );
    let lines = logs.lines();
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("WARN") && l.contains("share refused")),
        "{lines:#?}"
    );
    assert!(
        !lines.iter().any(|l| l.starts_with("ERROR")),
        "a refusal is no error: {lines:#?}"
    );

    // Moving the branch fails as GitHub out of reach would.
    mock.set_offline_writes(true);
    eng.run_share("brand", ShareRequest::default(), ShareActor::Owner, None)
        .await
        .unwrap_err();
    assert!(
        logs.lines()
            .iter()
            .any(|l| l.starts_with("ERROR") && l.contains("share failed")),
        "{:#?}",
        logs.lines()
    );
}

/// A share whose provider panics ends `Failed` and does not keep the domain
/// locked: the next share starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_that_panics_ends_failed_and_frees_the_domain() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, _origins) = direct_team(&tmp, mock.clone()).await;
    let eng = Arc::new(eng);
    mock.panic_on_commit(true);

    let first = eng
        .start_share("brand", ShareRequest::default(), ShareActor::Owner)
        .await
        .unwrap();
    let ended = wait_for(&eng, "brand", "its end", finished).await;
    assert_eq!(ended.id, first.id);
    let ShareJobState::Failed { message, .. } = &ended.state else {
        panic!("a panicked share fails: {ended:?}");
    };
    // The person reads the same sentence a quick failure gets, naming the
    // job when no request started it; the panic text stays in the log.
    assert_eq!(
        message,
        &format!(
            "Something went wrong on the server. Report this job id to your administrator: {}.",
            first.id
        )
    );
    assert!(!message.contains("panicked"), "{message}");
    assert!(!message.contains("stopped unexpectedly"), "{message}");

    mock.panic_on_commit(false);
    let next = eng
        .run_share("brand", ShareRequest::default(), ShareActor::Owner, None)
        .await
        .unwrap();
    let ShareRun::Finished(next) = next else {
        panic!("a share with no wait always finishes: {next:?}");
    };
    assert_eq!(next["outcome"], "committed", "{next}");
}

/// A share that GitHub's rate limit stops says when to try again and does
/// not promise a retry nobody makes.
#[tokio::test]
async fn a_rate_limited_share_says_when_to_try_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, _origins) = direct_team(&tmp, mock.clone()).await;
    let eng = Arc::new(eng);
    let reset = crystalline_core::time::Stamp::from_ymd_hms(2026, 12, 15, 14, 5, 0).unwrap();
    mock.fail_branch_head_rate_limited("main", Some(reset));

    let err = eng
        .run_share("brand", ShareRequest::default(), ShareActor::Owner, None)
        .await
        .unwrap_err();
    let job = eng.share_job("brand").expect("the job is kept");
    let ShareJobState::Failed { message, .. } = &job.state else {
        panic!("a rate-limited share fails: {job:?}");
    };
    for text in [message.as_str(), &err.to_string()] {
        assert!(text.contains("2026-12-15 14:05:00 UTC"), "{text}");
        assert!(text.contains("Try again after"), "{text}");
        assert!(!text.contains("trying again later"), "{text}");
    }
}

/// A share outlives the request that started it, so its span is no child of
/// that request's; it copies the request id instead, and every line of the
/// job is found by the id the person reports.
#[tokio::test]
async fn a_share_job_carries_the_request_id_that_started_it() {
    use crystalline_engine::request_id::{RequestFacts, within};

    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, _origins) = direct_team(&tmp, mock.clone()).await;
    let eng = Arc::new(eng);
    let written = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let sink = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || SharedSink(sink.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let facts = RequestFacts::new("ingress-4711".to_string(), "POST", tracing::Span::none());
    within(
        Some(facts),
        eng.run_share(
            "brand",
            ShareRequest {
                proposal: Some(12),
                ..ShareRequest::default()
            },
            ShareActor::Owner,
            None,
        ),
    )
    .await
    .unwrap_err();
    let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
    let line = text
        .lines()
        .find(|line| line.contains("share refused"))
        .unwrap_or_else(|| panic!("no share line: {text}"));
    assert!(line.contains("share_job{"), "{line}");
    assert!(line.contains("request_id=\"ingress-4711\""), "{line}");
    // The line carries both as its own fields too, not only in the span.
    let (_, fields) = line
        .split_once("share refused")
        .unwrap_or_else(|| panic!("{line}"));
    assert!(fields.contains("request_id=\"ingress-4711\""), "{line}");
    let job_id = eng.share_job("brand").expect("the job is kept").id;
    assert!(
        fields.contains(&format!("job={job_id}")) || fields.contains(&format!("job=\"{job_id}\"")),
        "{line}"
    );
    // And the job itself, so the status read hands it to the person too.
    let job = eng.share_job("brand").expect("the job is kept");
    assert_eq!(job.request_id.as_deref(), Some("ingress-4711"));
    assert_eq!(job.view()["request_id"], "ingress-4711");
}

/// A share that waits (here at its commit, in production on a GitHub
/// limit) holds its domain's origin lock. The poll tick skips that domain
/// instead of waiting on it, so another domain is still pulled, and an
/// origin status of the shared domain answers from local state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_share_stops_neither_another_domains_pull_nor_its_status() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let (eng, _root, _origins) = direct_team(&tmp, mock.clone()).await;
    let token_dir = tmp.path().join("token");
    let eng = Arc::new(eng.with_token_store_dir(token_dir.clone()));
    crystalline_remote::TokenStore::File {
        path: token_dir.join("github-token.json"),
    }
    .save(&crystalline_remote::StoredToken {
        access_token: "test-token".to_string(),
        host: "github.com".to_string(),
        user: "mock-user".to_string(),
        created_at: crystalline_core::time::now(),
        refresh_token: None,
        expires_at: None,
        refresh_expires_at: None,
    })
    .unwrap();
    // A second domain, polled after "brand" in name order.
    let zeta = tmp.path().join("zeta-knowledge");
    eng.origin_add(
        "acme/zeta-knowledge",
        Some("zeta"),
        None,
        None,
        Some(zeta.to_str().unwrap()),
        None,
    )
    .await
    .unwrap();

    let gate = mock.block_commit();
    eng.start_share("brand", ShareRequest::default(), ShareActor::Owner)
        .await
        .unwrap();
    wait_for(&eng, "brand", "its commit", at_the_commit).await;

    let probes_before = mock.branch_head_calls();
    tokio::time::timeout(
        Duration::from_secs(10),
        eng.origin_poll_tick(std::time::Instant::now(), crystalline_core::time::now()),
    )
    .await
    .expect("the tick does not wait for the share");
    assert!(
        mock.branch_head_calls() > probes_before,
        "the other domain was pulled"
    );
    let report = eng.status_report().await.unwrap();
    let domains = report["origins"]["domains"].as_array().unwrap();
    let zeta_row = domains
        .iter()
        .find(|d| d["domain"] == "zeta")
        .unwrap_or_else(|| panic!("{report}"));
    assert!(!zeta_row["last_result"].is_null(), "{zeta_row}");

    let status = tokio::time::timeout(
        Duration::from_secs(10),
        eng.origin_status(
            Some("brand"),
            false,
            false,
            &crystalline_service::scope::Scope::Unrestricted,
        ),
    )
    .await
    .expect("the status does not wait for the share")
    .unwrap();
    assert!(
        status.to_string().contains("\"share_running\":true"),
        "{status}"
    );

    gate.send(true).unwrap();
    wait_for(&eng, "brand", "its end", finished).await;
}

/// A writer into a shared buffer, for a scoped `fmt` subscriber.
struct SharedSink(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for SharedSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
