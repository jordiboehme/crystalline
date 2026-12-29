//! A share runs as a job of its own.
//!
//! A share of a few thousand files takes minutes. Run inside the request that
//! asked for it, a proxy in front of the server cut it at its idle timeout and
//! the person saw only "request failed". So a share is spawned on the runtime
//! ([`Engine::start_share`]): a closed request, a proxy timeout, a closed
//! browser or a dropped MCP session no longer stops it. Whoever started it
//! may wait for it ([`Engine::run_share`]): the JSON API for
//! [`SHARE_WAIT`], the MCP tool and the CLI until it ends.
//!
//! One share per domain runs at a time in this process; a second is refused
//! with who started the first and when. The last share of each domain is
//! kept in memory, running or ended, until the next one of that domain
//! starts ([`Engine::share_job`]), so a client that stopped waiting can ask
//! how it went. A restart forgets them.
//!
//! The guard is per process. On a shared database the host lock decides
//! which instance writes a file domain at all (`Engine::require_file_host`,
//! inside `Engine::refuse_read_only_domain`), so a second instance is
//! refused before its share starts.

use std::time::Duration;

use tracing::Instrument;

use super::*;
use crystalline_remote::progress::ShareProgress;
pub use crystalline_remote::progress::ShareStep;

/// How long `POST /domains/{domain}/sync/share` waits for its share before
/// it answers 202 with the running job: well inside the idle timeout of a
/// proxy in front of the server (an AWS load balancer cuts at 60 s).
pub const SHARE_WAIT: Duration = Duration::from_secs(20);

/// How long a stopping server waits for a running share before it ends
/// anyway (`Engine::wait_for_running_shares`). Before shares ran as jobs, a
/// graceful stop waited for the request that carried one; a share that is
/// still sending after a minute is cut, and its next try picks up where the
/// forge's state says it stopped.
pub const SHARE_SHUTDOWN_WAIT: Duration = Duration::from_secs(60);

/// What a share carries besides its domain and its actor: the arguments of
/// [`Engine::origin_share_with`], owned, so the job's own task can hold them.
#[derive(Debug, Clone, Default)]
pub struct ShareRequest {
    /// The proposal's title, or the commit's.
    pub title: Option<String>,
    /// The proposal's description.
    pub description: Option<String>,
    /// An open proposal to amend.
    pub proposal: Option<u64>,
    /// Only these domain-relative paths.
    pub files: Option<Vec<String>>,
    /// How a share on a `sharing: direct` domain goes.
    pub as_proposal: Option<bool>,
}

/// One share of one domain, as whoever asks about it sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct ShareJob {
    /// The job's id, new for every share.
    pub id: String,
    /// The domain it shares.
    pub domain: String,
    /// Who started it, in words: the account, the agent or the owner.
    pub actor: String,
    /// When it started.
    pub started: Stamp,
    /// The id of the request that started it, when there was one: the id its
    /// log lines carry and the one a person reports.
    pub request_id: Option<String>,
    /// Where it stands.
    pub state: ShareJobState,
}

/// Where a share stands.
#[derive(Debug, Clone, PartialEq)]
pub enum ShareJobState {
    /// Still going: the step it is in and how many of its files reached the
    /// forge (`crystalline_remote::progress`).
    Running {
        /// The added and modified files it sends.
        files_total: usize,
        /// How many of them reached the forge.
        files_sent: usize,
        /// The step it is in.
        step: ShareStep,
    },
    /// Ended with this answer, the body a share that ended in time answers.
    Done(Value),
    /// Ended with an error.
    Failed {
        /// The error, as the share's caller was told it.
        message: String,
        /// The step it failed in.
        step: ShareStep,
        /// How many files had reached the forge by then.
        files_sent: usize,
        /// The added and modified files it was sending.
        files_total: usize,
    },
}

impl ShareJob {
    /// The job as the JSON API answers it: `state` is `running` with the
    /// step and the counts, `done` with `result`, or `failed` with
    /// `message`, `step`, `files_sent` and `files_total`. `request_id` is
    /// there when a request started the job.
    pub fn view(&self) -> Value {
        let mut view = json!({
            "id": self.id,
            "domain": self.domain,
            "actor": self.actor,
            "started": self.started.rfc3339_secs_z(),
        });
        if let Some(request_id) = &self.request_id {
            view["request_id"] = json!(request_id);
        }
        match &self.state {
            ShareJobState::Running {
                files_total,
                files_sent,
                step,
            } => {
                view["state"] = json!("running");
                view["files_total"] = json!(files_total);
                view["files_sent"] = json!(files_sent);
                view["step"] = json!(step.as_str());
            }
            ShareJobState::Done(result) => {
                view["state"] = json!("done");
                view["result"] = result.clone();
            }
            ShareJobState::Failed {
                message,
                step,
                files_sent,
                files_total,
            } => {
                view["state"] = json!("failed");
                view["message"] = json!(message);
                view["step"] = json!(step.as_str());
                view["files_sent"] = json!(files_sent);
                view["files_total"] = json!(files_total);
            }
        }
        view
    }
}

/// What [`Engine::run_share`] answers: the share's own answer when it ended
/// within the wait, else the running job.
#[derive(Debug)]
pub enum ShareRun {
    /// It ended with this answer.
    Finished(Value),
    /// It is still running.
    Running(ShareJob),
}

/// The engine's record of one domain's last share.
pub(crate) struct JobSlot {
    id: String,
    domain: String,
    actor: String,
    started: Stamp,
    request_id: Option<String>,
    progress: Arc<ShareProgress>,
    /// `None` while it runs.
    end: Option<ShareJobState>,
}

impl JobSlot {
    fn job(&self) -> ShareJob {
        ShareJob {
            id: self.id.clone(),
            domain: self.domain.clone(),
            actor: self.actor.clone(),
            started: self.started,
            request_id: self.request_id.clone(),
            state: self.end.clone().unwrap_or_else(|| ShareJobState::Running {
                files_total: self.progress.files_total(),
                files_sent: self.progress.files_sent(),
                step: self.progress.step(),
            }),
        }
    }
}

/// A new job id: the start time and a count of this process's jobs, so no
/// two jobs share one, a job of an earlier run of the server included.
fn job_id(started: Stamp) -> String {
    static JOBS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = JOBS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    format!("{}-{n}", started.unix_millis())
}

/// Who started a share, in the words the job and its refusal use.
fn actor_words(actor: &ShareActor) -> String {
    match actor {
        ShareActor::Owner => "the machine owner".to_string(),
        ShareActor::Account(name) | ShareActor::Agent(name) => name.clone(),
        ShareActor::HttpAgent => "an agent".to_string(),
        ShareActor::Machine => "this machine".to_string(),
    }
}

/// The error and every cause under it, for the log line: a GitHub error
/// carries its status and message in its own text.
fn cause_chain(error: &EngineError) -> String {
    let mut chain = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let text = cause.to_string();
        if !chain.ends_with(&text) {
            chain.push_str(": ");
            chain.push_str(&text);
        }
        source = cause.source();
    }
    chain
}

/// Whether a share that ended with `error` failed through a fault of the
/// server or the forge (logged at ERROR) rather than being refused for a
/// reason its caller can act on (logged at WARN).
///
/// Faults: GitHub unreachable, rate limited (any 429 too) or answering 5xx,
/// a local file, store or state error, an internal error, a panic.
/// Refusals: everything the caller can change, such as a refused or invalid
/// request, a running share, a GitHub 4xx permission or policy answer, a
/// missing connection.
/// Every variant is named, so a new one has to be put on one side.
pub(crate) fn is_fault(error: &EngineError) -> bool {
    match error {
        EngineError::Io { .. }
        | EngineError::Internal(_)
        | EngineError::Busy(_)
        | EngineError::ConfigMaybeStored(_) => true,
        EngineError::Remote(remote) => remote_is_fault(remote),
        EngineError::UnknownDomain { .. }
        | EngineError::NotFound(_)
        | EngineError::Ambiguous(_)
        | EngineError::Conflict(_)
        | EngineError::Invalid(_)
        | EngineError::ConfigUnreadable(_)
        | EngineError::ReadOnly
        | EngineError::DomainReadOnly(_)
        | EngineError::Forbidden(_)
        | EngineError::ConfirmationRequired(_)
        | EngineError::EnvTokenConnect
        | EngineError::ConnectInProgress
        | EngineError::Refused(_) => false,
    }
}

/// [`is_fault`] for a forge error.
fn remote_is_fault(error: &RemoteError) -> bool {
    match error {
        RemoteError::Offline { .. }
        | RemoteError::RateLimited { .. }
        | RemoteError::BaseUnavailable
        | RemoteError::Io(_)
        | RemoteError::WorkingTree { .. }
        | RemoteError::State(_)
        | RemoteError::AppCredential(_)
        | RemoteError::VaultUnavailable
        | RemoteError::VaultKeyMismatch { .. } => true,
        // Status 0 is this client's own word for an answer it could not use.
        // A 429 is GitHub asking to slow down, even without rate-limit
        // headers.
        RemoteError::Api { status, .. } => *status >= 500 || *status == 0 || *status == 429,
        RemoteError::NotEnabled
        | RemoteError::NotConnected
        | RemoteError::AuthPending
        | RemoteError::AuthExpired { .. }
        | RemoteError::SsoAuthorizationRequired { .. }
        | RemoteError::OauthAppRestricted { .. }
        | RemoteError::UserNotFound { .. }
        | RemoteError::RepoNotFound { .. }
        | RemoteError::NotADomain { .. }
        | RemoteError::ConflictsPending { .. }
        | RemoteError::ProposalNotFound { .. }
        | RemoteError::NoWithdrawTarget { .. }
        | RemoteError::ConflictNotFound { .. }
        | RemoteError::StacksUnsupported
        | RemoteError::Refused(_)
        | RemoteError::NotFastForward { .. }
        | RemoteError::BranchProtected { .. }
        | RemoteError::Credential { .. }
        | RemoteError::ServerCredential { .. }
        | RemoteError::AppNotInstalled { .. }
        | RemoteError::EndpointMissing { .. } => false,
    }
}

/// The span a share job runs in. Every field the job is found by in the log
/// is declared here. `request_id` is the id of the request that started it,
/// copied and not a parent span: the job outlives that request.
fn job_span(domain: &str, actor: &ShareActor, id: &str) -> tracing::Span {
    let account = match actor {
        ShareActor::Account(name) => Some(name.as_str()),
        _ => None,
    };
    let request_id = crate::request_id::current_id();
    // At ERROR, so the span is on whenever an error line is: under
    // `RUST_LOG=warn` an INFO span would be off and `share failed` would
    // lose its job and request id.
    tracing::error_span!(
        parent: None,
        "share_job",
        job = id,
        domain,
        actor = %actor_words(actor),
        account,
        request_id,
    )
}

impl Engine {
    /// Starts a share of `domain` as a job of its own and answers the job.
    ///
    /// The share runs on the runtime, so a caller that goes away does not
    /// stop it. The refusals that need no forge (GitHub switched off, a
    /// read-only instance or domain, an unknown domain) come back here and
    /// start no job. A share while another one of `domain` runs is refused
    /// with who started that one and when.
    pub async fn start_share(
        self: &Arc<Self>,
        domain: &str,
        request: ShareRequest,
        actor: ShareActor,
    ) -> Result<ShareJob> {
        Ok(self.spawn_share(domain, request, actor).await?.0)
    }

    /// [`Engine::start_share`], then waits for the share: up to `wait`, or
    /// until it ends when `wait` is `None`. A share that ended answers what
    /// [`Engine::origin_share_with`] answers, its error included; one still
    /// running answers the job. Dropping the wait does not stop the share.
    pub async fn run_share(
        self: &Arc<Self>,
        domain: &str,
        request: ShareRequest,
        actor: ShareActor,
        wait: Option<Duration>,
    ) -> Result<ShareRun> {
        let (job, ended) = self.spawn_share(domain, request, actor).await?;
        let ended = match wait {
            Some(wait) => match tokio::time::timeout(wait, ended).await {
                Ok(ended) => ended,
                Err(_) => {
                    return Ok(ShareRun::Running(
                        self.share_job(domain)
                            .filter(|now| now.id == job.id)
                            .unwrap_or(job),
                    ));
                }
            },
            None => ended.await,
        };
        match ended {
            Ok(answer) => answer.map(ShareRun::Finished),
            // The job's task is gone without a word: it panicked, and the
            // job says so.
            Err(_) => Err(EngineError::Internal(format!(
                "the share of '{domain}' stopped unexpectedly"
            ))),
        }
    }

    /// The last share of `domain` this process started, running or ended,
    /// or `None` when none ran since it started.
    pub fn share_job(&self, domain: &str) -> Option<ShareJob> {
        self.share_jobs
            .lock()
            .unwrap()
            .get(domain)
            .map(JobSlot::job)
    }

    /// Whether a share job of `domain` runs now.
    pub(crate) fn share_running_of(&self, domain: &str) -> bool {
        self.share_jobs
            .lock()
            .unwrap()
            .get(domain)
            .is_some_and(|slot| slot.end.is_none())
    }

    /// Whether a share job runs now, of any domain. The idle exit waits
    /// while one does.
    pub fn share_running(&self) -> bool {
        self.running_share_domains().next().is_some()
    }

    fn running_share_domains(&self) -> std::vec::IntoIter<String> {
        self.share_jobs
            .lock()
            .unwrap()
            .values()
            .filter(|slot| slot.end.is_none())
            .map(|slot| slot.domain.clone())
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// Waits for every running share job to end, for at most `limit`: a
    /// stopping server calls this before it lets go of the index, so a
    /// share is not cut in the middle. Logs each share it waits for, and
    /// each one still running when `limit` runs out.
    pub async fn wait_for_running_shares(&self, limit: Duration) {
        let running: Vec<String> = self.running_share_domains().collect();
        if running.is_empty() {
            return;
        }
        for domain in &running {
            tracing::info!(domain, "waiting for a running share");
        }
        let deadline = tokio::time::Instant::now() + limit;
        while self.share_running() {
            if tokio::time::Instant::now() >= deadline {
                for domain in self.running_share_domains() {
                    tracing::warn!(
                        domain,
                        limit_secs = limit.as_secs(),
                        "share cut by shutdown"
                    );
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// How long `POST /sync/share` waits for its share: [`SHARE_WAIT`].
    pub fn share_wait(&self) -> Duration {
        self.share_wait
    }

    /// Chooses how long `POST /sync/share` waits, so a test can see a share
    /// outlast the wait without waiting [`SHARE_WAIT`].
    #[doc(hidden)]
    pub fn with_share_wait(mut self, wait: Duration) -> Engine {
        self.share_wait = wait;
        self
    }

    /// Checks what refuses a share without the forge, records the job and
    /// spawns it. The answer channel is the caller's to wait on or to drop.
    async fn spawn_share(
        self: &Arc<Self>,
        domain: &str,
        request: ShareRequest,
        actor: ShareActor,
    ) -> Result<(ShareJob, tokio::sync::oneshot::Receiver<Result<Value>>)> {
        if !self.github_enabled() {
            return Err(RemoteError::NotEnabled.into());
        }
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        self.domain_entry(domain)?;
        self.refuse_shadowed(domain)?;
        self.refuse_read_only_domain(domain, &crate::scope::Scope::Unrestricted)
            .await?;

        let progress = Arc::new(ShareProgress::default());
        let started = time::now();
        let slot = JobSlot {
            id: job_id(started),
            domain: domain.to_string(),
            actor: actor_words(&actor),
            started,
            request_id: crate::request_id::current_id(),
            progress: progress.clone(),
            end: None,
        };
        let job = {
            let mut jobs = self.share_jobs.lock().unwrap();
            if let Some(running) = jobs.get(domain).filter(|slot| slot.end.is_none()) {
                return Err(EngineError::Conflict(format!(
                    "A share of '{domain}' is already running, started by {} at {}. Wait for \
                     it to finish.",
                    running.actor,
                    running.started.rfc3339_secs_z()
                )));
            }
            let job = slot.job();
            jobs.insert(domain.to_string(), slot);
            job
        };

        let (answer, ended) = tokio::sync::oneshot::channel();
        let span = job_span(domain, &actor, &job.id);
        // What the request's task carries that the share reads, carried into
        // the job's task: a task local does not cross a spawn.
        let limit = crate::read_limit::current();
        let reached = crate::hidden_pick::reached();
        let mcp_call = github_access::in_mcp_call();
        let engine = self.clone();
        let domain_owned = domain.to_string();
        let id = job.id.clone();
        let share = async move {
            let work = crystalline_remote::progress::reporting(
                progress,
                engine.origin_share_with(
                    &domain_owned,
                    request.title.as_deref(),
                    request.description.as_deref(),
                    request.proposal,
                    request.files.as_deref(),
                    request.as_proposal,
                    actor,
                ),
            );
            let work = crate::read_limit::within_shared(limit, work);
            match (reached, mcp_call) {
                (Some(picked), true) => {
                    crate::hidden_pick::reaching(&picked, github_access::as_mcp_call(work)).await
                }
                (Some(picked), false) => crate::hidden_pick::reaching(&picked, work).await,
                (None, true) => github_access::as_mcp_call(work).await,
                (None, false) => work.await,
            }
        };
        let engine = self.clone();
        let domain_owned = domain.to_string();
        tokio::spawn(
            async move {
                // The share runs in a task of its own, so a panic in it ends
                // that task and is told here, instead of leaving the job
                // running for ever and refusing every later share.
                let answer_of = match tokio::spawn(share.in_current_span()).await {
                    Ok(answer) => answer,
                    Err(e) => Err(EngineError::Internal(format!(
                        "the share of '{domain_owned}' stopped unexpectedly: {e}"
                    ))),
                };
                engine.end_share(&domain_owned, &id, &answer_of);
                // Nobody waiting is fine: the job keeps the answer.
                let _ = answer.send(answer_of);
            }
            .instrument(span),
        );
        Ok((job, ended))
    }

    /// Records how the share `id` of `domain` ended, and logs a failure.
    fn end_share(&self, domain: &str, id: &str, answer: &Result<Value>) {
        let mut jobs = self.share_jobs.lock().unwrap();
        let Some(slot) = jobs.get_mut(domain).filter(|slot| slot.id == id) else {
            return;
        };
        slot.end = Some(match answer {
            Ok(result) => ShareJobState::Done(result.clone()),
            Err(e) => {
                let step = slot.progress.step();
                let files_sent = slot.progress.files_sent();
                let files_total = slot.progress.files_total();
                let actor = slot.actor.as_str();
                let request_id = slot.request_id.as_deref();
                let error = cause_chain(e);
                // A refusal the caller can act on is no fault of the server,
                // and an operator alerting on ERROR is not paged for it.
                if is_fault(e) {
                    tracing::error!(
                        job = id,
                        request_id,
                        domain,
                        actor,
                        step = step.as_str(),
                        files_sent,
                        files_total,
                        error,
                        "share failed"
                    );
                } else {
                    tracing::warn!(
                        job = id,
                        request_id,
                        domain,
                        actor,
                        step = step.as_str(),
                        files_sent,
                        files_total,
                        error,
                        "share refused"
                    );
                }
                let message = failure_message(e, request_id, id);
                ShareJobState::Failed {
                    message,
                    step,
                    files_sent,
                    files_total,
                }
            }
        });
    }
}

/// What a failed share job says to the person. A fault inside the server (a
/// path, a store error, the server's own origin files, a panic) reads as the
/// same sentence a quick share's answer gets, with the id of the request
/// that started it, or else the job's; its text is in the `share failed`
/// line. Anything else is a refusal the person can act on, said as it is.
fn failure_message(e: &EngineError, request_id: Option<&str>, job: &str) -> String {
    match e {
        EngineError::Io { .. }
        | EngineError::Internal(_)
        | EngineError::Remote(
            crystalline_remote::RemoteError::Io(_) | crystalline_remote::RemoteError::State(_),
        ) => match request_id {
            Some(id) => crate::request_id::sentence(id),
            None => format!(
                "Something went wrong on the server. Report this job id to your administrator: {job}."
            ),
        },
        _ => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fault inside the server reads as the fixed sentence on a long
    /// share, as on a quick one: the server's own origin files (a path, the
    /// state file) too. It names the request that started the share, or
    /// else the job, and calls each by what it is.
    #[test]
    fn a_server_fault_is_the_sentence_with_the_request_or_job_id() {
        use crystalline_remote::RemoteError;
        let io = EngineError::Remote(RemoteError::Io(std::io::Error::other(
            "/var/lib/crystalline/origins/kb.json: denied",
        )));
        let state = EngineError::Remote(RemoteError::State(
            "/var/lib/crystalline/origins/kb.json is damaged".to_string(),
        ));
        for e in [&io, &state] {
            assert_eq!(
                failure_message(e, Some("req-7"), "1-1"),
                "Something went wrong on the server. Report this request id to your administrator: req-7."
            );
            assert_eq!(
                failure_message(e, None, "1-1"),
                "Something went wrong on the server. Report this job id to your administrator: 1-1."
            );
        }
        let refusal = EngineError::Invalid("no changes to share".to_string());
        assert_eq!(
            failure_message(&refusal, None, "1-1"),
            "no changes to share"
        );
    }

    #[test]
    fn the_view_of_each_state_names_what_a_client_reads() {
        let job = |state| ShareJob {
            id: "j1".to_string(),
            domain: "kb".to_string(),
            actor: "ada".to_string(),
            started: Stamp::default(),
            request_id: None,
            state,
        };
        let running = job(ShareJobState::Running {
            files_total: 3,
            files_sent: 2,
            step: ShareStep::Uploading,
        })
        .view();
        assert_eq!(
            running,
            json!({
                "id": "j1",
                "domain": "kb",
                "actor": "ada",
                "started": "1970-01-01T00:00:00Z",
                "state": "running",
                "files_total": 3,
                "files_sent": 2,
                "step": "uploading",
            })
        );
        let done = job(ShareJobState::Done(json!({"outcome": "committed"}))).view();
        assert_eq!(done["state"], "done");
        assert_eq!(done["result"]["outcome"], "committed");
        let failed = job(ShareJobState::Failed {
            message: "GitHub is down".to_string(),
            step: ShareStep::Committing,
            files_sent: 3,
            files_total: 5,
        })
        .view();
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["message"], "GitHub is down");
        assert_eq!(failed["step"], "committing");
        assert_eq!(failed["files_sent"], 3);
        assert_eq!(failed["files_total"], 5);
        assert!(failed.get("request_id").is_none(), "{failed}");
        let mut started = job(ShareJobState::Done(json!({})));
        started.request_id = Some("req-7".to_string());
        assert_eq!(started.view()["request_id"], "req-7");
    }

    #[test]
    fn only_a_fault_logs_at_error_and_a_refusal_logs_a_warning() {
        let faults = [
            EngineError::Internal("the share stopped unexpectedly".to_string()),
            EngineError::Io {
                path: "/x".to_string(),
                source: std::io::Error::other("disk full"),
            },
            EngineError::Remote(RemoteError::offline("api.github.com", "connection refused")),
            EngineError::Remote(RemoteError::api(502, "Bad Gateway".to_string())),
            EngineError::Remote(RemoteError::api(0, "no tree was written".to_string())),
            EngineError::Remote(RemoteError::State("unreadable".to_string())),
        ];
        for fault in &faults {
            assert!(is_fault(fault), "a fault: {fault:?}");
        }
        let refusals = [
            EngineError::Refused("connect your GitHub account".to_string()),
            EngineError::Conflict("A share of 'kb' is already running".to_string()),
            EngineError::Invalid("bad files".to_string()),
            EngineError::ReadOnly,
            EngineError::Forbidden("only admins".to_string()),
            EngineError::Remote(RemoteError::Refused(
                "there is no proposal to amend".to_string(),
            )),
            EngineError::Remote(RemoteError::api(403, "Resource not accessible".to_string())),
            EngineError::Remote(RemoteError::api(422, "Validation Failed".to_string())),
            EngineError::Remote(RemoteError::NotConnected),
            EngineError::Remote(RemoteError::BranchProtected {
                branch: "main".to_string(),
                message: "Changes must be made through a pull request.".to_string(),
            }),
        ];
        for refusal in &refusals {
            assert!(!is_fault(refusal), "a refusal: {refusal:?}");
        }
    }

    /// A 429 is GitHub asking this server to slow down, with or without
    /// rate-limit headers, so it is a fault and never the caller's to fix.
    #[test]
    fn a_bare_429_is_a_fault() {
        let bare = EngineError::Remote(RemoteError::api(429, "Too Many Requests"));
        assert!(is_fault(&bare), "{bare:?}");
    }

    /// A secondary limit that GitHub kept sending after the waits is a
    /// rate limit, so a share that ends on it is a fault.
    #[test]
    fn a_secondary_limit_is_a_fault() {
        let limited = EngineError::Remote(RemoteError::RateLimited {
            reset: None,
            answer: Some(crystalline_remote::error::GitHubAnswer {
                status: 403,
                message: "You have exceeded a secondary rate limit.".to_string(),
                request_id: None,
            }),
        });
        assert!(is_fault(&limited), "{limited:?}");
    }

    #[test]
    fn the_log_line_carries_the_whole_cause_chain() {
        let io = EngineError::Io {
            path: "/x".to_string(),
            source: std::io::Error::other("disk full"),
        };
        let chain = cause_chain(&io);
        assert!(chain.contains("disk full"), "{chain}");
        let api = EngineError::Remote(RemoteError::api(502, "Bad Gateway".to_string()));
        assert_eq!(
            cause_chain(&api),
            "GitHub returned an unexpected answer (status 502): Bad Gateway"
        );
    }
}
