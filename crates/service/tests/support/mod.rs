//! A minimal in-memory forge implementing `crystalline_remote::Provider`, for
//! the engine-level origin tests in `tests/origins/origin.rs`.
//!
//! Lifted from `crystalline_remote`'s own `tests/it/mock/mod.rs` (a test-only
//! module of that crate, not reachable from here) and trimmed to what the
//! origin engine methods exercise: a single branch's commit history, tarball
//! download for `subscribe`, a diff-based compare for `pull`, a conditional
//! branch probe for `status`, and a working write side
//! (`create_blob`/`create_tree`/`create_commit`/`create_branch`/
//! `create_proposal`) against the same in-memory graph for `origin_share`,
//! plus a minimal stack registry so a stacked share can publish a second
//! layer here (see [`MockProvider::enable_stacks`] for what that model does
//! and does not cover). The write side also refuses a non-fast-forward
//! `update_branch` and a protected branch, so a direct share can be driven
//! through the engine. Production code never depends on this; it exists only
//! under `tests/`.
//!
//! [`mcp_session`] beside it holds the server half of the in-memory MCP
//! connections the stdio tests drive.

#![allow(dead_code)]

pub mod mcp_session;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::sync::{Arc, Mutex};

use crystalline_index::EmbeddingProvider;
use crystalline_remote::provider::{
    ChangeKind, CompareResult, Feedback, FileCommit, HeadProbe, OpenProposalRef, OriginSpec,
    ProposalHandle, ProposalRequest, ProposalState, Provider, StackInfo, StackMember, TreeContent,
    TreeWrite, UpstreamChange,
};
use crystalline_remote::{DeviceFlowStart, RemoteError, git_blob_sha};
use crystalline_service::engine::ConnectAuth;
use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};
use tar::Header;

/// The Postgres URL the parity legs run against, or `None` with a note when
/// `CRYSTALLINE_TEST_POSTGRES_URL` is unset.
#[cfg(feature = "postgres")]
pub fn pg_url() -> Option<String> {
    use std::sync::Once;
    static NOTE: Once = Once::new();
    match std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") {
        Ok(u) if !u.is_empty() => Some(u),
        _ => {
            NOTE.call_once(|| {
                eprintln!(
                    "note: skipping the postgres legs (CRYSTALLINE_TEST_POSTGRES_URL is unset); turso only"
                )
            });
            None
        }
    }
}

/// A scratch schema named from `prefix`, dropped when it goes out of scope
/// even if the test fails, or `None` without a URL. Declare it before any
/// store opened in it, so it drops last.
#[cfg(feature = "postgres")]
pub fn scratch_schema(prefix: &str) -> Option<crystalline_index::ScratchSchema> {
    pg_url().map(|url| crystalline_index::ScratchSchema::new(&url, prefix))
}

/// The instance id every engine of one test takes on a shared database,
/// as one machine's daemon and its commands share theirs. An engine with no
/// instance id walks no file domain there (`REFUSED_ANONYMOUS_WALK`), so a
/// test that runs one engine as "the daemon" on Postgres gives it this id.
pub const THIS_MACHINE: &str = "this-machine";

/// `engine` with [`THIS_MACHINE`] as its instance id when `store` is shared
/// by several instances (Postgres), else unchanged.
pub async fn as_this_machine(
    engine: crystalline_service::Engine,
    store: &Arc<crystalline_index::StoreLock<dyn crystalline_index::Store>>,
) -> crystalline_service::Engine {
    if store.lock().await.shares_database() {
        engine.with_instance_id(THIS_MACHINE.to_string())
    } else {
        engine
    }
}

/// Every operation the `/api/v1` router mounts, as `METHOD path`, spelled the
/// way the OpenAPI document spells it (the engram wildcard becomes an ordinary
/// `{permalink}` template, which is the only notation OpenAPI has for it).
///
/// This list is the contract rather than a convenience, and it is shared
/// rather than duplicated on purpose: `openapi_snapshot.rs`'s
/// `the_document_covers_every_mounted_path` compares it against the served
/// OpenAPI document in *both* directions, so a route the router mounts but
/// nobody annotated, and an annotation for a route nobody mounts, each fail
/// there; `rest_write_api.rs`'s `write_ops_covers_every_mutating_route_mounted`
/// filters it down to the unsafe methods and checks that list against the
/// auth/CSRF matrix's own route set, so a write route mounted without a
/// matching matrix row fails there too. One list feeding two checks is the
/// point: a hand-kept second copy is exactly the kind of thing that drifts
/// unnoticed (Task 13 shipped three routes uncovered by the matrix this way).
/// The method is part of the string because a documented method the router
/// does not serve would generate a client function that compiles and then
/// answers 405.
pub const MOUNTED_OPERATIONS: &[&str] = &[
    "GET /api/v1/openapi.json",
    "POST /api/v1/auth/login",
    "POST /api/v1/auth/logout",
    "GET /api/v1/auth/me",
    "POST /api/v1/auth/setup",
    "GET /api/v1/auth/oidc/login",
    "POST /api/v1/auth/oidc/login",
    "GET /api/v1/auth/oidc/callback",
    "GET /api/v1/auth/providers",
    "POST /api/v1/oauth/register",
    "GET /api/v1/oauth/authorize",
    "GET /api/v1/oauth/authorizations/{id}",
    "POST /api/v1/oauth/authorizations/{id}",
    "POST /api/v1/oauth/token",
    "POST /api/v1/oauth/revoke",
    "GET /api/v1/me/identity-links",
    "DELETE /api/v1/me/identity-links/{issuer}",
    "GET /api/v1/domains",
    "POST /api/v1/domains",
    "DELETE /api/v1/domains/{domain}",
    "POST /api/v1/domains/{domain}/rename",
    "POST /api/v1/domains/{domain}/rename/finish",
    "POST /api/v1/domains/{domain}/rename/keep",
    "PUT /api/v1/domains/{domain}/review",
    "GET /api/v1/domains/{domain}/drafts",
    "PUT /api/v1/domains/{domain}/visibility",
    "GET /api/v1/domains/{domain}/members",
    "PUT /api/v1/domains/{domain}/members/{principal}",
    "DELETE /api/v1/domains/{domain}/members/{principal}",
    "GET /api/v1/domains/{domain}/reflection-collaborators",
    "PUT /api/v1/domains/{domain}/reflection-collaborators/{account}",
    "DELETE /api/v1/domains/{domain}/reflection-collaborators/{account}",
    "PUT /api/v1/domains/{domain}/owner",
    "GET /api/v1/domains/{domain}/kept",
    "GET /api/v1/domains/{domain}/kept/{id}",
    "GET /api/v1/domains/{domain}/kept/{id}/file",
    "DELETE /api/v1/domains/{domain}/kept/{id}",
    "GET /api/v1/domains/{domain}/sync",
    "POST /api/v1/domains/{domain}/sync",
    "GET /api/v1/domains/{domain}/sync/changes",
    "GET /api/v1/domains/{domain}/sync/share",
    "POST /api/v1/domains/{domain}/sync/share",
    "POST /api/v1/domains/{domain}/sync/proposals/{number}/withdraw",
    "GET /api/v1/domains/{domain}/sync/conflicts/{id}",
    "POST /api/v1/domains/{domain}/sync/conflicts/{id}/resolve",
    "GET /api/v1/domains/{domain}/drafts/conflicts",
    "GET /api/v1/domains/{domain}/drafts/conflicts/{id}",
    "POST /api/v1/domains/{domain}/drafts/conflicts/{id}/resolve",
    "GET /api/v1/domains/{domain}/changes",
    "POST /api/v1/domains/{domain}/changes/discard",
    "GET /api/v1/domains/{domain}/changes/{path}",
    "GET /api/v1/domains/{domain}/archive",
    "POST /api/v1/domains/{domain}/archive/preview",
    "POST /api/v1/domains/{domain}/archive/import",
    "GET /api/v1/domains/{domain}/attachments",
    "GET /api/v1/domains/{domain}/files/{path}",
    "PUT /api/v1/domains/{domain}/files/{path}",
    "DELETE /api/v1/domains/{domain}/files/{path}",
    "GET /api/v1/domains/{domain}/tree",
    "GET /api/v1/domains/{domain}/manifest",
    "PUT /api/v1/domains/{domain}/manifest",
    "PATCH /api/v1/domains/{domain}/manifest",
    "GET /api/v1/domains/{domain}/engrams",
    "POST /api/v1/domains/{domain}/engrams",
    "GET /api/v1/domains/{domain}/engrams/{permalink}",
    "GET /api/v1/domains/{domain}/inbound/{permalink}",
    "GET /api/v1/domains/{domain}/history",
    "GET /api/v1/domains/{domain}/history/version",
    "POST /api/v1/domains/{domain}/history/restore",
    "PUT /api/v1/domains/{domain}/engrams/{permalink}",
    "DELETE /api/v1/domains/{domain}/engrams/{permalink}",
    "POST /api/v1/domains/{domain}/retire",
    "POST /api/v1/domains/{domain}/move",
    "POST /api/v1/validate",
    "GET /api/v1/sync",
    "GET /api/v1/events",
    "GET /api/v1/collab/{domain}/{permalink}",
    "GET /api/v1/collab-reflection/{domain}/{path}",
    "GET /api/v1/search",
    "GET /api/v1/vocabulary",
    "GET /api/v1/context",
    "GET /api/v1/activity",
    "GET /api/v1/graph",
    "GET /api/v1/domains/{domain}/automation",
    "GET /api/v1/evolve",
    "POST /api/v1/domains/{domain}/evolve/ack",
    "DELETE /api/v1/domains/{domain}/evolve/ack",
    "GET /api/v1/evolve-home/moves",
    "GET /api/v1/domains/{domain}/evolve-home/move",
    "POST /api/v1/domains/{domain}/evolve-home/move",
    "DELETE /api/v1/domains/{domain}/evolve-home/move",
    "GET /api/v1/reflection/domains",
    "GET /api/v1/reflection/missed",
    "GET /api/v1/reflection/takeovers",
    "GET /api/v1/domains/{domain}/reflection",
    "POST /api/v1/domains/{domain}/reflection/restore/skip",
    "GET /api/v1/domains/{domain}/reflection/takeover",
    "POST /api/v1/domains/{domain}/reflection/takeover",
    "DELETE /api/v1/domains/{domain}/reflection/takeover",
    "POST /api/v1/domains/{domain}/reflection/takeover/resolve",
    "GET /api/v1/domains/{domain}/reflection/tree",
    "POST /api/v1/domains/{domain}/reflection/move",
    "POST /api/v1/domains/{domain}/reflection/disclose",
    "PATCH /api/v1/domains/{domain}/reflection/settings",
    "POST /api/v1/domains/{domain}/reflection/retire",
    "POST /api/v1/domains/{domain}/reflection/restore",
    "POST /api/v1/domains/{domain}/reflection/mark-stale",
    "GET /api/v1/domains/{domain}/reflection/clock",
    "GET /api/v1/domains/{domain}/reflection/threads",
    "POST /api/v1/domains/{domain}/reflection/threads",
    "POST /api/v1/domains/{domain}/reflection/threads/{id}/{action}",
    "GET /api/v1/domains/{domain}/reflection/queue",
    "GET /api/v1/domains/{domain}/reflection/review",
    "GET /api/v1/domains/{domain}/reflection/summary",
    "GET /api/v1/domains/{domain}/reflection/search",
    "GET /api/v1/domains/{domain}/reflection/assets",
    "GET /api/v1/domains/{domain}/reflection/assets/{path}",
    "PUT /api/v1/domains/{domain}/reflection/assets/{path}",
    "DELETE /api/v1/domains/{domain}/reflection/assets/{path}",
    "POST /api/v1/domains/{domain}/reflection/move-asset",
    "GET /api/v1/domains/{domain}/reflections/{path}",
    "PUT /api/v1/domains/{domain}/reflections/{path}",
    "DELETE /api/v1/domains/{domain}/reflections/{path}",
    "GET /api/v1/accounts/search",
    "GET /api/v1/users",
    "POST /api/v1/users",
    "POST /api/v1/users/bulk",
    "GET /api/v1/users/{name}",
    "PATCH /api/v1/users/{name}",
    "DELETE /api/v1/users/{name}",
    "DELETE /api/v1/users/{name}/drafts",
    "GET /api/v1/users/{name}/writes",
    "PUT /api/v1/users/{name}/writes",
    "POST /api/v1/users/{name}/password",
    "DELETE /api/v1/users/{name}/github-link",
    "GET /api/v1/agents",
    "POST /api/v1/agents",
    "DELETE /api/v1/agents/{name}",
    "POST /api/v1/agents/{name}/tokens",
    "DELETE /api/v1/agents/{name}/tokens/{id}",
    "GET /api/v1/invites",
    "POST /api/v1/invites",
    "DELETE /api/v1/invites/{id}",
    "POST /api/v1/invites/confirm",
    "POST /api/v1/invites/redeem",
    "GET /api/v1/settings/github",
    "GET /api/v1/github/access",
    "DELETE /api/v1/settings/github",
    "POST /api/v1/settings/github/connect",
    "POST /api/v1/settings/github/token",
    "POST /api/v1/settings/github/app/manifest",
    "GET /api/v1/github/app/created",
    "GET /api/v1/github/app/setup",
    "GET /api/v1/github/domain-name",
    "GET /api/v1/me/github-identity",
    "DELETE /api/v1/me/github-identity",
    "POST /api/v1/me/github-identity/connect",
    "PUT /api/v1/me/github-identity/token",
    "GET /api/v1/me/github-link",
    "DELETE /api/v1/me/github-link",
    "POST /api/v1/me/github-link/start",
    "GET /api/v1/github/link/callback",
    "GET /api/v1/github/link/go",
    "POST /api/v1/github/webhook",
    "PATCH /api/v1/me",
    "GET /api/v1/me/mcp-tokens",
    "POST /api/v1/me/mcp-tokens",
    "POST /api/v1/me/mcp-tokens/{id}/rotate",
    "DELETE /api/v1/me/mcp-tokens/{id}",
    "GET /api/v1/me/oauth-grants",
    "DELETE /api/v1/me/oauth-grants/{id}",
    "GET /api/v1/domains/{domain}/draft-links",
    "POST /api/v1/domains/{domain}/draft-links",
    "DELETE /api/v1/draft-links/{id}",
    "POST /api/v1/draft-links/accept",
    "POST /api/v1/draft-links/join",
    "POST /api/v1/draft-links/leave",
];

/// The actions of people that `engine` counts, as with the usage metrics on.
pub struct CountedUse {
    recording: crystalline_core::metrics::testing::Recording,
    engine: Arc<crystalline_service::Engine>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl CountedUse {
    pub fn start(
        engine: &Arc<crystalline_service::Engine>,
        auth: &Arc<crystalline_service::rest::AuthStore>,
    ) -> CountedUse {
        CountedUse::start_at(engine, auth, || {
            crystalline_core::time::now().unix_seconds()
        })
    }

    /// [`CountedUse::start`] with a clock of Unix seconds.
    pub fn start_at(
        engine: &Arc<crystalline_service::Engine>,
        auth: &Arc<crystalline_service::rest::AuthStore>,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> CountedUse {
        use crystalline_core::metrics;
        let recording = metrics::testing::record_all(metrics::Options { domains: false });
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        engine.set_usage(crystalline_identity::usage::Usage::start_at(
            auth.clone(),
            clock,
            shutdown,
        ));
        CountedUse {
            recording,
            engine: engine.clone(),
            stop,
        }
    }

    /// End the counting and answer every action as `action access`, in the
    /// order they were counted in. What was told before is all in it.
    pub async fn actions(self) -> Vec<String> {
        self.counts("crystalline.users.actions").await
    }

    /// [`CountedUse::actions`], every visit as its `access`.
    pub async fn visits(self) -> Vec<String> {
        self.counts("crystalline.users.visits").await
    }

    async fn counts(self, metric: &str) -> Vec<String> {
        self.stop.send(true).unwrap();
        self.engine.usage().unwrap().finished().await;
        self.recording
            .points(metric)
            .into_iter()
            .map(|point| {
                assert_eq!(point.value, 1.0);
                let values: Vec<String> = point.tags.into_iter().map(|(_, v)| v).collect();
                values.join(" ")
            })
            .collect()
    }
}

/// Install an accounts store at `db` on `engine` in which each of `accounts`
/// is an editor holding `decisions` as its own provisioning rows. A member
/// goes by its own decision, never config.yaml's, so a test about what else
/// decides a member's skills (read access, review mode, the root rule)
/// gives the member the machine's decision first.
pub async fn accounts_deciding(
    engine: &crystalline_service::Engine,
    db: &std::path::Path,
    accounts: &[&str],
    decisions: &[(&str, crystalline_core::config::Provision)],
) -> Arc<crystalline_service::rest::AuthStore> {
    let auth = Arc::new(
        crystalline_service::rest::AuthStore::open(db)
            .await
            .unwrap(),
    );
    for account in accounts {
        auth.add_user(
            account,
            account,
            None,
            crystalline_service::rest::Role::Editor,
            "pw12345678",
        )
        .await
        .unwrap();
        for (domain, decision) in decisions {
            auth.set_account_provision(account, domain, decision)
                .await
                .unwrap();
        }
    }
    engine.set_domain_access(Arc::new(crystalline_service::DomainAccess::new(
        auth.clone(),
    )));
    auth
}

/// Write the folder skill `name` into the domain at `domain_root`: each
/// `(path, bytes)` lands at `skills/<name>/<path>`, and the domain's
/// MANIFEST gains a `## Provisioning` section declaring `- skills: skills`
/// when it has none yet. Every test that needs a folder skill writes it
/// through here, so the declaration and the layout stay in one place.
pub fn write_provisioned_skill(domain_root: &std::path::Path, name: &str, files: &[(&str, &[u8])]) {
    let manifest = domain_root.join("MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap_or_default();
    if !text.contains("## Provisioning") {
        let sep = if text.is_empty() || text.ends_with("\n\n") {
            ""
        } else if text.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        std::fs::write(
            &manifest,
            format!("{text}{sep}## Provisioning\n\n- skills: skills\n"),
        )
        .unwrap();
    }
    let skill_dir = domain_root.join("skills").join(name);
    for (path, bytes) in files {
        let target = skill_dir.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, bytes).unwrap();
    }
}

/// A subscription sink that counts what it is told, for the engine-level
/// tests of the list-changed announcements: every notification is
/// [`crystalline_service::subscribers::SinkDelivery::Delivered`].
#[derive(Debug, Default)]
pub struct Recording {
    tools: std::sync::atomic::AtomicUsize,
    resources: std::sync::atomic::AtomicUsize,
}

impl Recording {
    /// How many `notifications/tools/list_changed` it was sent.
    pub fn tools(&self) -> usize {
        self.tools.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many `notifications/resources/list_changed` it was sent.
    pub fn resources(&self) -> usize {
        self.resources.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl crystalline_service::subscribers::ToolListSink for Recording {
    async fn notify_tool_list_changed(&self) -> crystalline_service::subscribers::SinkDelivery {
        self.tools.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        crystalline_service::subscribers::SinkDelivery::Delivered
    }

    async fn notify_resource_list_changed(&self) -> crystalline_service::subscribers::SinkDelivery {
        self.resources
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        crystalline_service::subscribers::SinkDelivery::Delivered
    }
}

/// The lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut s = String::with_capacity(digest.len() * 2);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// A commit in the fake graph: its full tree, its parent links and the
/// message it was created with (empty for a commit a test seeded).
struct Commit {
    files: BTreeMap<String, Vec<u8>>,
    parents: Vec<String>,
    message: String,
}

#[derive(Default)]
struct Inner {
    commits: HashMap<String, Commit>,
    branches: HashMap<String, String>,
    etags: HashMap<String, String>,
    blobs: HashMap<String, Vec<u8>>,
    /// Blob shas whose `blob` read answers a 500. Set through
    /// `MockProvider::fail_blob`.
    failing_blobs: HashSet<String>,
    /// Bytes a `blob` read serves in place of the stored content. Set through
    /// `MockProvider::replace_blob`; kept apart from `blobs` so a later
    /// `create_blob` of the same content does not undo it.
    replaced_blobs: HashMap<String, Vec<u8>>,
    /// The blob shas `blob` was asked for, in call order. Kept apart from
    /// `calls`, whose exact sequences other tests compare.
    blob_reads: Vec<String>,
    etag_counter: u64,
    commit_counter: u64,
    current_user: String,
    /// What `default_branch` answers; `None` answers `main`, the branch every
    /// fixture in this suite seeds. Set through `MockProvider::set_default_branch`.
    default_branch: Option<String>,
    /// Whether `default_branch` fails with `RemoteError::Offline`. Set through
    /// `MockProvider::fail_default_branch`.
    default_branch_fails: bool,
    /// Whether `read_file` fails with `RemoteError::Offline`. Set through
    /// `MockProvider::fail_read_file`.
    read_file_fails: bool,
    /// Every `read_file` call as `(reference, path)`, in order.
    read_file_calls: Vec<(String, String)>,
    /// What `file_commits` lists per path, newest first.
    file_commits: HashMap<String, Vec<FileCommit>>,
    /// Every `file_commits` call as `(reference, path, page, per_page)`, in
    /// order. Kept apart from `calls`, which holds the write calls.
    file_commits_calls: Vec<(String, String, u32, u32)>,
    /// What `file_commits` fails with instead of answering. Set through
    /// `MockProvider::fail_file_commits`.
    file_commits_error: Option<fn() -> RemoteError>,
    /// Branches whose `branch_head` probe should fail with
    /// `RemoteError::Offline`, simulating a live network outage. Set through
    /// `MockProvider::fail_branch_head_offline`.
    offline_branches: HashSet<String>,
    /// Branches whose `branch_head` probe should fail with
    /// `RemoteError::RateLimited`, simulating GitHub throttling this
    /// machine. Set through `MockProvider::fail_branch_head_rate_limited`,
    /// cleared through `MockProvider::clear_branch_head_rate_limited`.
    rate_limited_branches: HashMap<String, Option<crystalline_core::time::Stamp>>,
    /// Branches whose `branch_head` probe should fail with
    /// `RemoteError::AuthExpired`, the mapped GitHub 401, simulating a token
    /// revoked or rotated out from under this machine while a connection was
    /// still on file. Set through `MockProvider::fail_branch_head_auth_expired`,
    /// cleared through `MockProvider::clear_branch_head_auth_expired`.
    auth_expired_branches: HashSet<String>,
    /// The lifecycle state `proposal_state` reports for a given proposal
    /// number, set through `MockProvider::set_proposal_state`. A number with
    /// no entry here errors as unknown, matching a genuinely nonexistent
    /// proposal.
    proposal_states: HashMap<u64, ProposalState>,
    /// Trees built by `create_tree`, keyed by a generated tree id: the parent
    /// commit's files with every write applied, ready for `create_commit` to
    /// snapshot into a new [`Commit`].
    trees: HashMap<String, BTreeMap<String, Vec<u8>>>,
    tree_counter: u64,
    /// Whether every branch write (`create_branch`, `update_branch`) fails
    /// with `RemoteError::Offline`. Set through
    /// `MockProvider::set_offline_writes`.
    offline_writes: bool,
    /// The commit time a tarball's files carry. Set through
    /// `MockProvider::set_commit_time`.
    commit_time: Option<u64>,
    /// Whether `create_tree` refuses a delete (`sha: null`) of a path its
    /// base does not hold, with a 422, instead of ignoring it. Set through
    /// `MockProvider::refuse_deletes_of_nothing`.
    refuse_missing_deletes: bool,
    /// When set, `branch_ref` answers `RemoteError::RateLimited` with this
    /// reset. Set through `MockProvider::rate_limit_branch_ref`.
    branch_ref_rate_limited: Option<crystalline_core::time::Stamp>,
    proposal_counter: u64,
    /// How many times `branch_head` has been called, for the daemon poller
    /// tests: it is always the first call any `origin_update`/`origin_status`
    /// makes, so a count of zero after a tick proves the poller made no
    /// provider call at all (disabled, unauthenticated, or paused for a rate
    /// limit).
    branch_head_calls: usize,
    /// A branch move armed to happen right AFTER the nth `branch_head` probe
    /// answers: `(n, branch, commit)`. Set through
    /// `MockProvider::move_branch_after_head_probes`, and the only way a test
    /// can put an upstream advance in the middle of one engine call - which is
    /// the window a share of a reviewing domain has to be safe across.
    branch_move_after_probe: Option<(usize, String, String)>,
    /// A proposal the armed move above merges as it fires, set through
    /// `MockProvider::merge_after_head_probes`.
    merge_with_the_move: Option<u64>,
    /// How many times `tarball` has been called, for the connect-race test:
    /// a first connect parks mid-download while an identical retry queues on
    /// the origin lock, so a count of exactly one proves the retry answered
    /// idempotently under the lock instead of re-downloading the whole repo.
    tarball_calls: usize,
    /// An optional gate every `tarball` download waits on until its sender
    /// flips it open. Set through `MockProvider::block_tarball`; unset (the
    /// default) means downloads never block. A `watch` channel is used so the
    /// gate stays open once released - a second, racing download proceeds
    /// too, rather than hanging.
    tarball_gate: Option<tokio::sync::watch::Receiver<bool>>,
    /// Commits whose `tarball` download fails with `RemoteError::Offline`.
    /// Set through `MockProvider::fail_tarball_of`.
    failing_tarballs: HashSet<String>,
    /// The same kind of gate for `create_commit`, set through
    /// `MockProvider::block_commit`: a share waits on it after its files went
    /// up and before its commit is made.
    commit_gate: Option<tokio::sync::watch::Receiver<bool>>,
    /// Makes `create_commit` panic, as a bug in a provider would. Set
    /// through `MockProvider::panic_on_commit`.
    panic_on_commit: bool,
    /// The branch each proposal carries, filled by `create_proposal` and by
    /// `MockProvider::register_proposal_branch` for a proposal a test seeded
    /// straight into origin state.
    proposal_branches: HashMap<u64, String>,
    /// The branch each proposal targets, filled by `create_proposal` and moved
    /// by a retargeting `update_proposal`. This is the base half of the
    /// branch-head bookkeeping a stacked chain is read off.
    proposal_bases: HashMap<u64, String>,
    /// The body each proposal carries, filled by `create_proposal` and
    /// replaced by an `update_proposal` that sends one.
    proposal_bodies: HashMap<u64, String>,
    /// The stack registry: stack number to its members, bottom layer first.
    /// Numbers come off `proposal_counter`, the way the forge hands stack and
    /// pull-request numbers out of one series.
    stacks: HashMap<u64, Vec<u64>>,
    /// The feedback `proposal_feedback` reports per proposal number, set
    /// through `MockProvider::set_feedback`.
    feedback: HashMap<u64, Feedback>,
    /// Proposal numbers whose `proposal_feedback` call fails with a 500.
    feedback_failures: HashSet<u64>,
    /// Proposal numbers whose `close_proposal` call fails with a 500.
    close_failures: HashSet<u64>,
    /// Whether `list_open_proposals` answers `RemoteError::Offline`.
    open_list_fails: bool,
    /// Branches whose `update_branch` answers the forge's protected-branch
    /// refusal, by the message the rule comes back with. Set through
    /// `MockProvider::protect_branch`.
    protected: HashMap<String, String>,
    /// Whether every WRITE to the forge answers GitHub's 403, the shape a
    /// token that authenticates fine but may not push to this repository comes
    /// back as. Set through `MockProvider::forbid_writes`.
    forbid_writes: bool,
    /// Whether this forge answers the stack probe at all. Off by default, so
    /// every test that does not ask for stacking keeps the single living
    /// proposal this mock has always modelled.
    stacks_enabled: bool,
    /// Every provider call made so far, in order, for tests asserting on the
    /// exact sequence a share-update or withdraw drives.
    calls: Vec<String>,
    /// The path of every file a tree write put content at, in call order,
    /// inline text and blobs alike. Kept apart from `calls`, whose exact
    /// sequences other tests compare.
    sent_files: Vec<String>,
}

impl Inner {
    /// The 403 [`MockProvider::forbid_writes`] arms, for a tree write: with
    /// text sent inline, a share's first write is often the tree itself.
    /// Logged first, like every other injected failure here.
    fn refuse_forbidden_tree_write(&mut self) -> Result<(), RemoteError> {
        if self.forbid_writes {
            self.calls.push("create_tree:forbidden".to_string());
            return Err(RemoteError::api(
                403,
                "Resource not accessible by personal access token".to_string(),
            ));
        }
        Ok(())
    }

    /// Applies `writes` to `files` the way GitHub's tree API does. Inline
    /// text becomes a blob named by the sha this forge works out from the
    /// text itself; a blob entry must name a blob this forge holds; a delete
    /// of a path the tree does not hold is refused when
    /// `refuse_missing_deletes` is on. Each written file is noted in
    /// `sent_files`.
    fn apply_writes(
        &mut self,
        files: &mut BTreeMap<String, Vec<u8>>,
        writes: &[TreeWrite],
        refuse_missing_deletes: bool,
    ) -> Result<(), RemoteError> {
        for write in writes {
            match &write.write {
                TreeContent::Text { content, .. } => {
                    let bytes = content.as_bytes().to_vec();
                    self.blobs.insert(git_blob_sha(&bytes), bytes.clone());
                    files.insert(write.path.clone(), bytes);
                    self.sent_files.push(write.path.clone());
                }
                TreeContent::Blob { blob_sha } => {
                    let content = self
                        .blobs
                        .get(blob_sha)
                        .cloned()
                        .ok_or_else(|| RemoteError::api(404, format!("no blob {blob_sha}")))?;
                    files.insert(write.path.clone(), content);
                    self.sent_files.push(write.path.clone());
                }
                TreeContent::Delete => {
                    if files.remove(&write.path).is_none() && refuse_missing_deletes {
                        return Err(RemoteError::api(
                            422,
                            format!("cannot delete {}: not in the tree", write.path),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether `ancestor` is reachable from `commit` through parent links.
    fn is_ancestor(&self, ancestor: &str, commit: &str) -> bool {
        let mut stack = vec![commit.to_string()];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if id == ancestor {
                return true;
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(c) = self.commits.get(&id) {
                stack.extend(c.parents.iter().cloned());
            }
        }
        false
    }

    /// One stack as the forge reports it: the stored member order, each
    /// member's state and head sha read live, and `open` true while any member
    /// is still open.
    fn stack_info(&self, number: u64, members: &[u64]) -> StackInfo {
        let members: Vec<StackMember> = members
            .iter()
            .map(|member| StackMember {
                number: *member,
                state: match self.proposal_states.get(member) {
                    Some(ProposalState::Open) => "open",
                    Some(ProposalState::Merged) => "merged",
                    Some(ProposalState::Declined) => "closed",
                    None => "unknown",
                }
                .to_string(),
                head_sha: self
                    .proposal_branches
                    .get(member)
                    .and_then(|branch| self.branches.get(branch))
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect();
        StackInfo {
            number,
            open: members.iter().any(|member| member.state == "open"),
            members,
        }
    }
}

/// A member list in the `[6,8]` shape the call log records stack writes in,
/// matching the remote crate's mock so an assertion reads the same in both.
fn number_list(numbers: &[u64]) -> String {
    let joined: Vec<String> = numbers.iter().map(u64::to_string).collect();
    format!("[{}]", joined.join(","))
}

/// An in-memory forge implementing [`Provider`] for the origin engine tests.
pub struct MockProvider {
    inner: Mutex<Inner>,
    /// Set through `MockProvider::before_next`.
    before: Mutex<Option<(&'static str, Hook)>>,
    /// Set through `MockProvider::hold_next`.
    held: Mutex<Option<(&'static str, Arc<CallHold>)>>,
}

/// A call of a `MockProvider` that waits in the middle.
#[derive(Default)]
pub struct CallHold {
    /// The call waits.
    pub reached: tokio::sync::Notify,
    /// Let it go on.
    pub release: tokio::sync::Notify,
}

type Hook = Box<dyn FnOnce(&MockProvider) + Send>;

impl Default for MockProvider {
    fn default() -> Self {
        MockProvider::new()
    }
}

impl MockProvider {
    /// A forge with no commits or branches yet, reporting `mock-user` as the
    /// signed-in login.
    pub fn new() -> Self {
        MockProvider {
            inner: Mutex::new(Inner {
                current_user: "mock-user".to_string(),
                ..Inner::default()
            }),
            before: Mutex::new(None),
            held: Mutex::new(None),
        }
    }

    /// Makes every `blob` read of `sha` answer a 500, the way a forge that is
    /// down or a network that is gone fails a fetch.
    pub fn fail_blob(&self, sha: &str) {
        self.inner
            .lock()
            .unwrap()
            .failing_blobs
            .insert(sha.to_string());
    }

    /// Makes every `blob` read of `sha` answer `bytes`, content that does not
    /// hash to what was shared under that sha.
    pub fn replace_blob(&self, sha: &str, bytes: &[u8]) {
        self.inner
            .lock()
            .unwrap()
            .replaced_blobs
            .insert(sha.to_string(), bytes.to_vec());
    }

    /// The blob shas `blob` was asked for so far, in call order.
    pub fn blob_reads(&self) -> Vec<String> {
        self.inner.lock().unwrap().blob_reads.clone()
    }

    /// Makes `default_branch` answer `branch`, for a repository whose default
    /// is not `main`.
    pub fn set_default_branch(&self, branch: &str) {
        self.inner.lock().unwrap().default_branch = Some(branch.to_string());
    }

    /// Makes every `default_branch` call fail with `RemoteError::Offline`.
    pub fn fail_default_branch(&self) {
        self.inner.lock().unwrap().default_branch_fails = true;
    }

    /// Makes every `read_file` call fail with `RemoteError::Offline`.
    pub fn fail_read_file(&self) {
        self.inner.lock().unwrap().read_file_fails = true;
    }

    /// Every `read_file` call so far as `(reference, path)`, in order.
    pub fn read_file_calls(&self) -> Vec<(String, String)> {
        self.inner.lock().unwrap().read_file_calls.clone()
    }

    /// Makes `file_commits` answer `commits`, newest first, for `path`,
    /// whatever the reference.
    pub fn set_file_commits(&self, path: &str, commits: Vec<FileCommit>) {
        self.inner
            .lock()
            .unwrap()
            .file_commits
            .insert(path.to_string(), commits);
    }

    /// Makes every `file_commits` call fail with what `error` makes, or
    /// answer again with `None`.
    pub fn fail_file_commits(&self, error: Option<fn() -> RemoteError>) {
        self.inner.lock().unwrap().file_commits_error = error;
    }

    /// Every `file_commits` call so far as `(reference, path, page,
    /// per_page)`, in order.
    pub fn file_commits_calls(&self) -> Vec<(String, String, u32, u32)> {
        self.inner.lock().unwrap().file_commits_calls.clone()
    }

    /// Adds a commit built from repo-relative path to content pairs and
    /// returns its generated commit id. Every file's content is registered as
    /// a retrievable blob.
    pub fn add_commit(&self, files: BTreeMap<String, Vec<u8>>) -> String {
        self.add_commit_on(files, None)
    }

    /// Adds a commit the way [`MockProvider::add_commit`] does and links it
    /// to `parent`, for a fixture that needs a real history: an update of a
    /// branch is a fast-forward or it is refused, and only parent links say
    /// which one a commit is.
    pub fn add_commit_on(&self, files: BTreeMap<String, Vec<u8>>, parent: Option<&str>) -> String {
        let mut inner = self.inner.lock().unwrap();
        inner.commit_counter += 1;
        let id = format!("commit{}", inner.commit_counter);
        for content in files.values() {
            let sha = git_blob_sha(content);
            inner.blobs.insert(sha, content.clone());
        }
        inner.commits.insert(
            id.clone(),
            Commit {
                files,
                parents: parent.map(str::to_string).into_iter().collect(),
                message: String::new(),
            },
        );
        id
    }

    /// Makes `update_branch` on `name` answer the forge's protected-branch
    /// refusal carrying `message`, whatever commit is offered.
    pub fn protect_branch(&self, name: &str, message: &str) {
        self.inner
            .lock()
            .unwrap()
            .protected
            .insert(name.to_string(), message.to_string());
    }

    /// Lifts [`MockProvider::protect_branch`]: `update_branch` on `name` takes
    /// commits again.
    pub fn unprotect_branch(&self, name: &str) {
        self.inner.lock().unwrap().protected.remove(name);
    }

    /// The message `create_commit` was given for `commit`.
    pub fn commit_message(&self, commit: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .commits
            .get(commit)
            .map(|c| c.message.clone())
    }

    /// The parent commits of `commit`, for asserting what a direct share
    /// built its commit on.
    pub fn commit_parents(&self, commit: &str) -> Option<Vec<String>> {
        self.inner
            .lock()
            .unwrap()
            .commits
            .get(commit)
            .map(|c| c.parents.clone())
    }

    /// Points `branch` at `commit`, bumping the branch ETag so the next
    /// conditional probe reports the branch as moved.
    pub fn set_branch(&self, branch: &str, commit: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.etag_counter += 1;
        let etag = format!("etag{}", inner.etag_counter);
        inner
            .branches
            .insert(branch.to_string(), commit.to_string());
        inner.etags.insert(branch.to_string(), etag);
    }

    /// Marks `branch` as unreachable: every subsequent `branch_head` probe
    /// against it returns `Err(RemoteError::Offline)`, simulating a live
    /// network outage while a saved GitHub connection still exists (as
    /// opposed to no connection at all, which the engine already handles by
    /// never resolving a provider in the first place).
    pub fn fail_branch_head_offline(&self, branch: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.offline_branches.insert(branch.to_string());
    }

    /// Clears a previously injected outage for `branch`: GitHub answers
    /// again.
    pub fn clear_branch_head_offline(&self, branch: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.offline_branches.remove(branch);
    }

    /// Marks `branch` as rate limited: every subsequent `branch_head` probe
    /// against it returns `Err(RemoteError::RateLimited { reset })`,
    /// simulating GitHub throttling this machine. `reset` is the reported
    /// reset instant, `None` when the mock forge reports no reset (the
    /// poller then falls back to its own default pause).
    pub fn fail_branch_head_rate_limited(
        &self,
        branch: &str,
        reset: Option<crystalline_core::time::Stamp>,
    ) {
        let mut inner = self.inner.lock().unwrap();
        inner
            .rate_limited_branches
            .insert(branch.to_string(), reset);
    }

    /// Clears a previously injected rate limit for `branch`, simulating
    /// GitHub's rate limit window resetting.
    pub fn clear_branch_head_rate_limited(&self, branch: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.rate_limited_branches.remove(branch);
    }

    /// Marks `branch` as authenticating with a revoked or rotated token:
    /// every subsequent `branch_head` probe against it returns
    /// `Err(RemoteError::AuthExpired)`, simulating a token that stopped
    /// working while a connection was still on file, so a pull or status
    /// probe trips the engine's auth-invalidation path.
    pub fn fail_branch_head_auth_expired(&self, branch: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.auth_expired_branches.insert(branch.to_string());
    }

    /// Clears a previously injected auth-expired failure for `branch`,
    /// simulating a fresh token being connected in its place.
    pub fn clear_branch_head_auth_expired(&self, branch: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.auth_expired_branches.remove(branch);
    }

    /// How many times `branch_head` has been called so far.
    pub fn branch_head_calls(&self) -> usize {
        self.inner.lock().unwrap().branch_head_calls
    }

    /// Moves `branch` to `commit` right after the `probe`th `branch_head` call
    /// answers, counting from the first call this provider ever served.
    ///
    /// The one way a test can advance the remote in the middle of a single
    /// engine call: a share of a domain that reviews changes pulls the folder
    /// and then proposes, and what happens when the team's copy moves between
    /// those two steps is a behaviour rather than a race to be hoped away. The
    /// probe that triggers it still answers with the head as it stood, so the
    /// move is strictly after it.
    pub fn move_branch_after_head_probes(&self, probe: usize, branch: &str, commit: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.branch_move_after_probe = Some((probe, branch.to_string(), commit.to_string()));
    }

    /// [`MockProvider::move_branch_after_head_probes`] that also marks proposal
    /// `number` merged as the move fires: the team merges it in the middle of
    /// one engine call, after that call read the head. The proposal's branch
    /// stays, as a forge keeps a merged branch unless told to delete it.
    pub fn merge_after_head_probes(&self, probe: usize, number: u64, branch: &str, commit: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.branch_move_after_probe = Some((probe, branch.to_string(), commit.to_string()));
        inner.merge_with_the_move = Some(number);
    }

    /// Makes the `tarball` download of `commit` fail as a network outage
    /// would, or work again with `fails` false.
    pub fn fail_tarball_of(&self, commit: &str, fails: bool) {
        let mut inner = self.inner.lock().unwrap();
        if fails {
            inner.failing_tarballs.insert(commit.to_string());
        } else {
            inner.failing_tarballs.remove(commit);
        }
    }

    /// Arms a gate that blocks every `tarball` download until the returned
    /// sender flips it open, and starts counting `tarball` calls. The
    /// connect-race test uses it to park a first connect mid-download while
    /// an identical retry races in behind it; `send(true)` on the sender
    /// releases the download. The gate stays open once released, so a second
    /// download never hangs.
    pub fn block_tarball(&self) -> tokio::sync::watch::Sender<bool> {
        let (tx, rx) = tokio::sync::watch::channel(false);
        self.inner.lock().unwrap().tarball_gate = Some(rx);
        tx
    }

    /// Arms a gate that holds every `create_commit` until the returned
    /// sender flips it open, so a test can catch a share in the middle. The
    /// gate stays open once released.
    pub fn block_commit(&self) -> tokio::sync::watch::Sender<bool> {
        let (tx, rx) = tokio::sync::watch::channel(false);
        self.inner.lock().unwrap().commit_gate = Some(rx);
        tx
    }

    /// Makes every `create_commit` panic, so a test can see what a share
    /// does when its provider has a bug.
    pub fn panic_on_commit(&self, panics: bool) {
        self.inner.lock().unwrap().panic_on_commit = panics;
    }

    /// How many times `tarball` has been called so far.
    pub fn tarball_calls(&self) -> usize {
        self.inner.lock().unwrap().tarball_calls
    }

    /// Sets the lifecycle state `proposal_state` reports for `number`, so a
    /// `pull`'s open-proposal refresh can observe a proposal moving to
    /// merged or declined.
    pub fn set_proposal_state(&self, number: u64, state: ProposalState) {
        let mut inner = self.inner.lock().unwrap();
        inner.proposal_states.insert(number, state);
        if state != ProposalState::Merged {
            return;
        }
        // The forge moves the stack members above a merged layer, as the
        // remote crate's mock does.
        let (Some(branch), Some(base)) = (
            inner.proposal_branches.get(&number).cloned(),
            inner.proposal_bases.get(&number).cloned(),
        ) else {
            return;
        };
        let members: Vec<u64> = inner
            .stacks
            .values()
            .filter(|members| members.contains(&number))
            .flatten()
            .copied()
            .collect();
        for member in members {
            if member != number && inner.proposal_bases.get(&member) == Some(&branch) {
                inner.proposal_bases.insert(member, base.clone());
            }
        }
    }

    /// The commit `branch` currently points at, or `None` if it was never
    /// set. Lets a test fast-forward `main` onto exactly the commit an
    /// `origin_share` call created, simulating GitHub merging its pull
    /// request.
    pub fn branch_commit(&self, branch: &str) -> Option<String> {
        self.inner.lock().unwrap().branches.get(branch).cloned()
    }

    /// One file's bytes as `commit` holds them, or `None` when that commit
    /// holds nothing at that path.
    ///
    /// What a proposal actually carries, read off the tree the share built:
    /// a receipt naming a path says the share decided to carry it, and this
    /// says the bytes travelled with the decision.
    pub fn commit_file(&self, commit: &str, path: &str) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .unwrap()
            .commits
            .get(commit)
            .and_then(|c| c.files.get(path).cloned())
    }

    /// Makes every branch write (creating or moving a branch) answer as
    /// though the forge could not be reached, until turned off again. Blobs,
    /// trees and commits still land.
    pub fn set_offline_writes(&self, offline: bool) {
        self.inner.lock().unwrap().offline_writes = offline;
    }

    /// Every tarball's files carry `secs` (unix time) from now on, as git
    /// writes the commit's time into an archive.
    pub fn set_commit_time(&self, secs: Option<u64>) {
        self.inner.lock().unwrap().commit_time = secs;
    }

    /// Makes `create_tree` answer a delete of a path its base does not hold
    /// with a 422, so a test proves no such delete is ever sent.
    pub fn refuse_deletes_of_nothing(&self) {
        self.inner.lock().unwrap().refuse_missing_deletes = true;
    }

    /// Makes `branch_ref` answer a rate limit that resets at `reset`, or
    /// answer normally again with `None`.
    pub fn rate_limit_branch_ref(&self, reset: Option<crystalline_core::time::Stamp>) {
        self.inner.lock().unwrap().branch_ref_rate_limited = reset;
    }

    /// Every path a commit's tree holds, sorted.
    pub fn commit_paths(&self, commit: &str) -> Vec<String> {
        self.inner
            .lock()
            .unwrap()
            .commits
            .get(commit)
            .map(|c| c.files.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The provider calls made so far, in order, for asserting the exact
    /// sequence a share-update or withdraw drives.
    pub fn calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().calls.clone()
    }

    /// The path of every file a tree write put content at, in call order.
    pub fn sent_files(&self) -> Vec<String> {
        self.inner.lock().unwrap().sent_files.clone()
    }

    /// Sets the review standing and feedback items a later
    /// `proposal_feedback` call reports for `number`.
    pub fn set_feedback(&self, number: u64, feedback: Feedback) {
        self.inner.lock().unwrap().feedback.insert(number, feedback);
    }

    /// Records which branch proposal `number` carries, for a proposal a test
    /// seeded straight into origin state rather than opening through the
    /// provider.
    pub fn register_proposal_branch(&self, number: u64, branch: &str) {
        self.inner
            .lock()
            .unwrap()
            .proposal_branches
            .insert(number, branch.to_string());
    }

    /// Makes every subsequent `list_open_proposals` call fail with
    /// `RemoteError::Offline`.
    pub fn fail_open_proposals(&self) {
        self.inner.lock().unwrap().open_list_fails = true;
    }

    /// Makes every write to this forge answer GitHub's 403 - the shape a
    /// credential that authenticated fine but cannot push to this repository
    /// comes back as. Checked on the blob and tree writes, one of which is
    /// the first write a share makes, which is enough: the share never
    /// reaches the second one.
    pub fn forbid_writes(&self) {
        self.inner.lock().unwrap().forbid_writes = true;
    }

    /// Runs `hook` once, right before the next `call` is answered: what
    /// somebody else does on the forge between two calls. Known calls:
    /// `proposal_state`, `close_proposal`, `list_open_proposals` and
    /// `update_branch:<name>`.
    pub fn before_next(
        &self,
        call: &'static str,
        hook: impl FnOnce(&MockProvider) + Send + 'static,
    ) {
        *self.before.lock().unwrap() = Some((call, Box::new(hook)));
    }

    /// Holds the next `call`: `branch_head` and `proposal_state` before it is answered,
    /// `close_proposal` after the pull request is closed. A test drops its
    /// caller there, as a crash would, or lets GitHub never answer.
    pub fn hold_next(&self, call: &'static str) -> Arc<CallHold> {
        let hold = Arc::new(CallHold::default());
        *self.held.lock().unwrap() = Some((call, hold.clone()));
        hold
    }

    async fn holding(&self, call: &str) {
        let held = self
            .held
            .lock()
            .unwrap()
            .take_if(|(wanted, _)| *wanted == call);
        if let Some((_, hold)) = held {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }

    fn answering(&self, call: &str) {
        let hook = self
            .before
            .lock()
            .unwrap()
            .take_if(|(wanted, _)| *wanted == call);
        if let Some((_, hook)) = hook {
            hook(self);
        }
    }

    /// Makes `close_proposal` fail with a 500 for `number`.
    pub fn fail_close_proposal(&self, number: u64) {
        self.inner.lock().unwrap().close_failures.insert(number);
    }

    /// Makes `proposal_feedback` fail with a 500 for `number`.
    pub fn fail_feedback(&self, number: u64) {
        self.inner.lock().unwrap().feedback_failures.insert(number);
    }

    /// Makes this forge answer the stack probe and the three stack writes, so
    /// a share takes the stacked path instead of updating one living proposal
    /// and can actually publish a second layer.
    ///
    /// The chain model here is deliberately minimal: a registry of member
    /// lists with the branch bookkeeping needed to report each member's state
    /// and head, and no chain validation at all. The forge's own rules - a
    /// member's base ref must be the layer below's head ref, a closed top
    /// blocks an extend, a stacked proposal cannot be retargeted - are
    /// modelled and exercised end to end in `crates/remote/tests/it/mock`, where
    /// the stacked lifecycle lives. What these tests need from a forge is that
    /// a stacked share reaches the wire and comes back with populated chain
    /// values, and that is what this covers.
    pub fn enable_stacks(&self) {
        self.inner.lock().unwrap().stacks_enabled = true;
    }

    /// The branch proposal `number` targets, as its opening request or a later
    /// retarget left it. This is how a test reads which layer a stacked
    /// proposal was actually opened against.
    pub fn proposal_body(&self, number: u64) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .proposal_bodies
            .get(&number)
            .cloned()
    }

    pub fn proposal_base(&self, number: u64) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .proposal_bases
            .get(&number)
            .cloned()
    }

    /// Every stack in the registry, lowest number first.
    pub fn stacks(&self) -> Vec<StackInfo> {
        let inner = self.inner.lock().unwrap();
        let mut numbers: Vec<u64> = inner.stacks.keys().copied().collect();
        numbers.sort_unstable();
        numbers
            .into_iter()
            .map(|number| inner.stack_info(number, &inner.stacks[&number]))
            .collect()
    }

    /// One stack as the forge reports it, or `None` once it is dissolved.
    pub fn stack(&self, number: u64) -> Option<StackInfo> {
        let inner = self.inner.lock().unwrap();
        inner
            .stacks
            .get(&number)
            .map(|members| inner.stack_info(number, members))
    }
}

#[async_trait::async_trait]
impl Provider for MockProvider {
    async fn branch_head(
        &self,
        origin: &OriginSpec,
        etag: Option<&str>,
    ) -> Result<HeadProbe, RemoteError> {
        self.holding("branch_head").await;
        let mut inner = self.inner.lock().unwrap();
        inner.branch_head_calls += 1;
        if inner.offline_branches.contains(&origin.branch) {
            return Err(RemoteError::offline("api.github.com", "connection refused"));
        }
        if inner.auth_expired_branches.contains(&origin.branch) {
            return Err(RemoteError::auth_expired());
        }
        if let Some(reset) = inner.rate_limited_branches.get(&origin.branch) {
            return Err(RemoteError::RateLimited {
                reset: *reset,
                answer: None,
            });
        }
        let commit = inner.branches.get(&origin.branch).cloned().ok_or_else(|| {
            RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            }
        })?;
        let current = inner.etags.get(&origin.branch).cloned();
        let answer = if etag.is_some() && etag == current.as_deref() {
            HeadProbe::Unchanged
        } else {
            HeadProbe::Changed {
                head: commit,
                etag: current,
            }
        };
        // Armed moves fire after the answer is fixed, so this probe reports the
        // head as it stood and the next one sees the advance.
        if let Some((probe, branch, target)) = inner.branch_move_after_probe.clone()
            && inner.branch_head_calls == probe
        {
            inner.branch_move_after_probe = None;
            inner.etag_counter += 1;
            let etag = format!("etag{}", inner.etag_counter);
            inner.branches.insert(branch.clone(), target);
            inner.etags.insert(branch, etag);
            if let Some(number) = inner.merge_with_the_move.take() {
                inner.proposal_states.insert(number, ProposalState::Merged);
            }
        }
        Ok(answer)
    }

    async fn compare(
        &self,
        origin: &OriginSpec,
        base: &str,
        head: &str,
    ) -> Result<CompareResult, RemoteError> {
        let inner = self.inner.lock().unwrap();
        let base_files = &inner
            .commits
            .get(base)
            .ok_or_else(|| RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            })?
            .files;
        let head_files = &inner
            .commits
            .get(head)
            .ok_or_else(|| RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            })?
            .files;

        let mut files = Vec::new();
        for (path, content) in head_files {
            match base_files.get(path) {
                None => files.push(UpstreamChange {
                    path: path.clone(),
                    kind: ChangeKind::Added,
                    blob_sha: Some(git_blob_sha(content)),
                }),
                Some(old) if old != content => files.push(UpstreamChange {
                    path: path.clone(),
                    kind: ChangeKind::Modified,
                    blob_sha: Some(git_blob_sha(content)),
                }),
                Some(_) => {}
            }
        }
        for path in base_files.keys() {
            if !head_files.contains_key(path) {
                files.push(UpstreamChange {
                    path: path.clone(),
                    kind: ChangeKind::Removed,
                    blob_sha: None,
                });
            }
        }
        Ok(CompareResult {
            files,
            truncated: false,
        })
    }

    async fn read_file(
        &self,
        _origin: &OriginSpec,
        reference: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        self.answering("read_file");
        // Answered from the tree the reference names (a branch, else a commit
        // id), so the file a connect reads first is the very one its download
        // then lands on disk.
        let mut inner = self.inner.lock().unwrap();
        inner
            .read_file_calls
            .push((reference.to_string(), path.to_string()));
        if inner.read_file_fails {
            return Err(RemoteError::offline("api.github.com", "connection refused"));
        }
        let commit = inner
            .branches
            .get(reference)
            .cloned()
            .unwrap_or_else(|| reference.to_string());
        Ok(inner
            .commits
            .get(&commit)
            .and_then(|c| c.files.get(path).cloned()))
    }

    async fn file_commits(
        &self,
        _origin: &OriginSpec,
        reference: &str,
        path: &str,
        page: u32,
        per_page: u32,
    ) -> Result<Vec<FileCommit>, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner
            .file_commits_calls
            .push((reference.to_string(), path.to_string(), page, per_page));
        if let Some(error) = inner.file_commits_error {
            return Err(error());
        }
        let skip = page.saturating_sub(1) as usize * per_page as usize;
        Ok(inner.file_commits.get(path).map_or_else(Vec::new, |all| {
            all.iter()
                .skip(skip)
                .take(per_page as usize)
                .cloned()
                .collect()
        }))
    }

    async fn blob(&self, _origin: &OriginSpec, sha: &str) -> Result<Vec<u8>, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.blob_reads.push(sha.to_string());
        if inner.failing_blobs.contains(sha) {
            return Err(RemoteError::api(500, format!("blob {sha} failed")));
        }
        if let Some(bytes) = inner.replaced_blobs.get(sha) {
            return Ok(bytes.clone());
        }
        inner
            .blobs
            .get(sha)
            .cloned()
            .ok_or_else(|| RemoteError::api(404, format!("no blob {sha}")))
    }

    async fn tarball(&self, origin: &OriginSpec, commit: &str) -> Result<Vec<u8>, RemoteError> {
        // Count the download, then optionally park on the gate until its
        // sender flips it open. The receiver is cloned out from under the std
        // mutex so nothing is held across the await.
        let gate = {
            let mut inner = self.inner.lock().unwrap();
            inner.tarball_calls += 1;
            inner.tarball_gate.clone()
        };
        if let Some(mut rx) = gate {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }
        let inner = self.inner.lock().unwrap();
        if inner.failing_tarballs.contains(commit) {
            return Err(RemoteError::offline("api.github.com", "connection reset"));
        }
        let c = inner
            .commits
            .get(commit)
            .ok_or_else(|| RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            })?;
        let top = format!("{}-{}", origin.repo.replace('/', "-"), commit);
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content) in &c.files {
            let mut header = Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(inner.commit_time.unwrap_or(0));
            header.set_cksum();
            builder
                .append_data(&mut header, format!("{top}/{path}"), content.as_slice())
                .unwrap();
        }
        let tar_bytes = builder.into_inner().unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        Ok(encoder.finish().unwrap())
    }

    async fn create_blob(
        &self,
        _origin: &OriginSpec,
        content: &[u8],
    ) -> Result<String, RemoteError> {
        let sha = git_blob_sha(content);
        let mut inner = self.inner.lock().unwrap();
        // Logged before the failure check, like every other injected failure
        // here, so a refused write still leaves a trace of the attempt.
        inner.calls.push(format!("create_blob:{sha}"));
        if inner.forbid_writes {
            return Err(RemoteError::api(
                403,
                "Resource not accessible by personal access token".to_string(),
            ));
        }
        inner.blobs.insert(sha.clone(), content.to_vec());
        Ok(sha)
    }

    async fn create_tree(
        &self,
        origin: &OriginSpec,
        parent_commit: &str,
        writes: &[TreeWrite],
    ) -> Result<String, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.refuse_forbidden_tree_write()?;
        // A commit, or a tree an earlier call built: GitHub's batched tree
        // writes are each built on the tree the batch before returned.
        let mut files = match inner.commits.get(parent_commit) {
            Some(commit) => commit.files.clone(),
            None => inner.trees.get(parent_commit).cloned().ok_or_else(|| {
                RemoteError::RepoNotFound {
                    repo: origin.repo.clone(),
                    answer: None,
                }
            })?,
        };
        let refuse_missing_deletes = inner.refuse_missing_deletes;
        inner.apply_writes(&mut files, writes, refuse_missing_deletes)?;
        inner.tree_counter += 1;
        let id = format!("tree{}", inner.tree_counter);
        inner.trees.insert(id.clone(), files);
        inner.calls.push(format!("create_tree:{id}"));
        Ok(id)
    }

    async fn create_root_tree(
        &self,
        _origin: &OriginSpec,
        writes: &[TreeWrite],
    ) -> Result<String, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.refuse_forbidden_tree_write()?;
        let mut files = BTreeMap::new();
        inner.apply_writes(&mut files, writes, false)?;
        inner.tree_counter += 1;
        let id = format!("tree{}", inner.tree_counter);
        inner.trees.insert(id.clone(), files);
        inner.calls.push(format!("create_root_tree:{id}"));
        Ok(id)
    }

    async fn create_commit(
        &self,
        origin: &OriginSpec,
        message: &str,
        tree: &str,
        parents: &[String],
    ) -> Result<String, RemoteError> {
        // Cloned out from under the std mutex so nothing is held across the
        // await, as `tarball` does.
        let (gate, panics) = {
            let inner = self.inner.lock().unwrap();
            (inner.commit_gate.clone(), inner.panic_on_commit)
        };
        assert!(!panics, "create_commit was told to panic");
        if let Some(mut rx) = gate {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }
        let mut inner = self.inner.lock().unwrap();
        let files = inner
            .trees
            .get(tree)
            .cloned()
            .ok_or_else(|| RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            })?;
        inner.commit_counter += 1;
        let id = format!("commit{}", inner.commit_counter);
        inner.commits.insert(
            id.clone(),
            Commit {
                files,
                parents: parents.to_vec(),
                message: message.to_string(),
            },
        );
        inner.calls.push(format!("create_commit:{id}"));
        Ok(id)
    }

    async fn create_branch(
        &self,
        _origin: &OriginSpec,
        name: &str,
        commit: &str,
    ) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.offline_writes {
            return Err(RemoteError::offline("api.github.com", "connection refused"));
        }
        inner.etag_counter += 1;
        let etag = format!("etag{}", inner.etag_counter);
        inner.branches.insert(name.to_string(), commit.to_string());
        inner.etags.insert(name.to_string(), etag);
        inner.calls.push(format!("create_branch:{name}:{commit}"));
        Ok(())
    }

    async fn delete_branch(&self, _origin: &OriginSpec, name: &str) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.branches.remove(name);
        inner.etags.remove(name);
        inner.calls.push(format!("delete_branch:{name}"));
        Ok(())
    }

    async fn branch_ref(
        &self,
        _origin: &OriginSpec,
        name: &str,
    ) -> Result<Option<String>, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(format!("branch_ref:{name}"));
        if let Some(reset) = inner.branch_ref_rate_limited {
            return Err(RemoteError::RateLimited {
                reset: Some(reset),
                answer: None,
            });
        }
        Ok(inner.branches.get(name).cloned())
    }

    async fn update_branch(
        &self,
        _origin: &OriginSpec,
        name: &str,
        commit: &str,
        force: bool,
    ) -> Result<(), RemoteError> {
        self.answering(&format!("update_branch:{name}"));
        let mut inner = self.inner.lock().unwrap();
        if inner.offline_writes {
            return Err(RemoteError::offline("api.github.com", "connection refused"));
        }
        // Extends the old `update_branch:{name}:{commit}` with the force flag
        // rather than rewording it, so `starts_with` assertions keep matching.
        // Recorded before either refusal below, so a refused update shows in
        // `calls` too.
        inner
            .calls
            .push(format!("update_branch:{name}:{commit}:force={force}"));
        if let Some(message) = inner.protected.get(name).cloned() {
            return Err(RemoteError::BranchProtected {
                branch: name.to_string(),
                message,
            });
        }
        if !force
            && let Some(current) = inner.branches.get(name).cloned()
            && !inner.is_ancestor(&current, commit)
        {
            return Err(RemoteError::NotFastForward {
                branch: name.to_string(),
            });
        }
        inner.etag_counter += 1;
        let etag = format!("etag{}", inner.etag_counter);
        inner.branches.insert(name.to_string(), commit.to_string());
        inner.etags.insert(name.to_string(), etag);
        Ok(())
    }

    async fn update_proposal(
        &self,
        _origin: &OriginSpec,
        number: u64,
        _title: Option<&str>,
        body: Option<&str>,
        base: Option<&str>,
    ) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(format!("update_proposal:{number}"));
        if let Some(body) = body {
            inner.proposal_bodies.insert(number, body.to_string());
        }
        // A retarget is recorded as its own line, mirroring the remote crate's
        // mock: an amend re-bases the layers above it, and the only evidence
        // that reached this double is the base each `update_proposal` carried.
        // Recorded beside the plain line rather than instead of it, so
        // existing `update_proposal:{number}` assertions keep matching.
        if let Some(base) = base {
            inner.proposal_bases.insert(number, base.to_string());
            inner
                .calls
                .push(format!("update_proposal_base:{number}:{base}"));
        }
        Ok(())
    }

    async fn close_proposal(&self, _origin: &OriginSpec, number: u64) -> Result<(), RemoteError> {
        self.answering("close_proposal");
        {
            let mut inner = self.inner.lock().unwrap();
            // Logged before the failure check, like every other call here, so
            // an injected failure still leaves a trace of the attempt.
            inner.calls.push(format!("close_proposal:{number}"));
            if inner.close_failures.contains(&number) {
                return Err(RemoteError::api(
                    500,
                    format!("injected close failure for {number}"),
                ));
            }
            // A merged one stays merged.
            if inner.proposal_states.get(&number) != Some(&ProposalState::Merged) {
                inner
                    .proposal_states
                    .insert(number, ProposalState::Declined);
            }
        }
        self.holding("close_proposal").await;
        Ok(())
    }

    async fn proposal_feedback(
        &self,
        _origin: &OriginSpec,
        number: u64,
    ) -> Result<Feedback, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(format!("proposal_feedback:{number}"));
        if inner.feedback_failures.contains(&number) {
            return Err(RemoteError::api(
                500,
                format!("injected feedback failure for {number}"),
            ));
        }
        Ok(inner.feedback.get(&number).cloned().unwrap_or_default())
    }

    async fn list_open_proposals(
        &self,
        origin: &OriginSpec,
    ) -> Result<Vec<OpenProposalRef>, RemoteError> {
        self.answering("list_open_proposals");
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push("list_open_proposals".to_string());
        if inner.open_list_fails {
            return Err(RemoteError::offline("api.github.com", "connection refused"));
        }
        let mut out = Vec::new();
        for (number, state) in &inner.proposal_states {
            if *state != ProposalState::Open {
                continue;
            }
            let branch = inner
                .proposal_branches
                .get(number)
                .cloned()
                .unwrap_or_default();
            let head_sha = inner.branches.get(&branch).cloned().unwrap_or_default();
            out.push(OpenProposalRef {
                number: *number,
                url: format!("https://github.test/{branch}/pull/{number}"),
                branch,
                head_sha,
                base: inner
                    .proposal_bases
                    .get(number)
                    .cloned()
                    .unwrap_or_default(),
                head_repo: Some(origin.repo.clone()),
            });
        }
        // `proposal_states` is a HashMap, so sort before returning: tests
        // assert on the order the caller then works through these in.
        out.sort_by_key(|p| p.number);
        Ok(out)
    }

    async fn create_proposal(
        &self,
        _origin: &OriginSpec,
        req: &ProposalRequest,
    ) -> Result<ProposalHandle, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.proposal_counter += 1;
        let number = inner.proposal_counter;
        inner.proposal_states.insert(number, ProposalState::Open);
        inner.proposal_branches.insert(number, req.branch.clone());
        inner.proposal_bases.insert(number, req.base_branch.clone());
        inner.proposal_bodies.insert(number, req.body.clone());
        inner.calls.push(format!("create_proposal:{}", req.branch));
        Ok(ProposalHandle {
            number,
            url: format!("https://github.test/{}/pull/{number}", req.branch),
        })
    }

    async fn proposal_state(
        &self,
        _origin: &OriginSpec,
        number: u64,
    ) -> Result<ProposalState, RemoteError> {
        self.answering("proposal_state");
        self.holding("proposal_state").await;
        let inner = self.inner.lock().unwrap();
        inner
            .proposal_states
            .get(&number)
            .copied()
            .ok_or_else(|| RemoteError::api(404, format!("no proposal {number}")))
    }

    async fn current_user(&self) -> Result<String, RemoteError> {
        Ok(self.inner.lock().unwrap().current_user.clone())
    }

    async fn default_branch(&self, _repo: &str) -> Result<String, RemoteError> {
        let inner = self.inner.lock().unwrap();
        if inner.default_branch_fails {
            return Err(RemoteError::offline("api.github.com", "connection refused"));
        }
        Ok(inner
            .default_branch
            .clone()
            .unwrap_or_else(|| "main".to_string()))
    }

    fn commit_url(&self, origin: &OriginSpec, sha: &str) -> Option<String> {
        Some(format!("https://forge.test/{}/commit/{sha}", origin.repo))
    }

    /// The capability probe and the chain listing. An enabled forge answers
    /// out of the registry, which is empty until something is grouped - what a
    /// repository that serves the endpoints and has stacked nothing looks
    /// like. A disabled one refuses exactly as the trait default does, so the
    /// single-proposal fallback stays the default here.
    async fn list_stacks(
        &self,
        _origin: &OriginSpec,
        pull_request: Option<u64>,
    ) -> Result<Vec<StackInfo>, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        match pull_request {
            Some(number) => inner.calls.push(format!("list_stacks:{number}")),
            None => inner.calls.push("list_stacks".to_string()),
        }
        if !inner.stacks_enabled {
            return Err(RemoteError::StacksUnsupported);
        }
        let mut numbers: Vec<u64> = inner.stacks.keys().copied().collect();
        numbers.sort_unstable();
        Ok(numbers
            .into_iter()
            .filter(|number| match pull_request {
                Some(wanted) => inner.stacks[number].contains(&wanted),
                None => true,
            })
            .map(|number| inner.stack_info(number, &inner.stacks[&number]))
            .collect())
    }

    async fn create_stack(
        &self,
        _origin: &OriginSpec,
        numbers: &[u64],
    ) -> Result<StackInfo, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner
            .calls
            .push(format!("create_stack:{}", number_list(numbers)));
        if !inner.stacks_enabled {
            return Err(RemoteError::StacksUnsupported);
        }
        inner.proposal_counter += 1;
        let number = inner.proposal_counter;
        inner.stacks.insert(number, numbers.to_vec());
        Ok(inner.stack_info(number, numbers))
    }

    async fn extend_stack(
        &self,
        _origin: &OriginSpec,
        stack: u64,
        numbers: &[u64],
    ) -> Result<StackInfo, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner
            .calls
            .push(format!("extend_stack:{stack}:{}", number_list(numbers)));
        if !inner.stacks_enabled {
            return Err(RemoteError::StacksUnsupported);
        }
        let Some(members) = inner.stacks.get_mut(&stack) else {
            return Err(RemoteError::api(404, format!("no stack {stack}")));
        };
        members.extend_from_slice(numbers);
        let members = members.clone();
        Ok(inner.stack_info(stack, &members))
    }

    async fn dissolve_stack(&self, _origin: &OriginSpec, stack: u64) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(format!("dissolve_stack:{stack}"));
        if !inner.stacks_enabled {
            return Err(RemoteError::StacksUnsupported);
        }
        inner
            .stacks
            .remove(&stack)
            .map(|_| ())
            .ok_or_else(|| RemoteError::api(404, format!("no stack {stack}")))
    }
}

/// An embedding provider that returns fixed small vectors and counts calls,
/// for the background embed worker tests in `tests/origins/origin.rs`.
pub struct CountingEmbedder {
    pub calls: std::sync::atomic::AtomicUsize,
}

impl CountingEmbedder {
    pub fn new() -> Self {
        Self {
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl Default for CountingEmbedder {
    fn default() -> Self {
        CountingEmbedder::new()
    }
}

#[async_trait::async_trait]
impl EmbeddingProvider for CountingEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(vec![vec![0.1_f32; 4]; texts.len()])
    }

    fn model_id(&self) -> &str {
        "test-model"
    }

    fn dims(&self) -> usize {
        4
    }

    fn max_input_tokens(&self) -> usize {
        512
    }
}

/// The marker words that decide an engram's axis under [`TopicEmbedder`].
pub const TOPICS: [&[&str]; 3] = [
    &["retry", "retries", "backoff", "queue", "dead-letter", "ttl"],
    &["docking", "clamp", "clamps", "thrust", "seats", "bay"],
    &["token", "login", "session", "auth", "cookie", "csrf"],
];

/// A deterministic provider that embeds by topic: every marker word adds to
/// its topic's axis, everything else lands on a fourth "none" axis when no
/// marker appears at all. Two texts about one topic are identical vectors;
/// texts about different topics are orthogonal; a manifest or a random note
/// is orthogonal to every topic. That is what makes "a neighbour appears" and
/// "the receipt stays quiet" both assertable, where a hash-bucket provider
/// makes unrelated prose look alike.
pub struct TopicEmbedder;

impl TopicEmbedder {
    pub fn embed_one(text: &str) -> Vec<f32> {
        let mut v = [0f32; 4];
        for word in text
            .split(|c: char| !c.is_alphanumeric() && c != '-')
            .filter(|w| !w.is_empty())
        {
            let w = word.to_lowercase();
            for (axis, words) in TOPICS.iter().enumerate() {
                if words.contains(&w.as_str()) {
                    v[axis] += 1.0;
                }
            }
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm == 0.0 {
            return vec![0.0, 0.0, 0.0, 1.0];
        }
        v.iter().map(|x| x / norm).collect()
    }
}

#[async_trait::async_trait]
impl EmbeddingProvider for TopicEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| TopicEmbedder::embed_one(t)).collect())
    }

    fn model_id(&self) -> &str {
        "topic-model"
    }

    fn dims(&self) -> usize {
        4
    }

    fn max_input_tokens(&self) -> usize {
        512
    }
}

/// A provider that embeds documents like [`TopicEmbedder`] and fails every
/// query, as Bedrock does when it is throttled past its retries.
pub struct QueryFailsEmbedder;

#[async_trait::async_trait]
impl EmbeddingProvider for QueryFailsEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| TopicEmbedder::embed_one(t)).collect())
    }

    async fn embed_queries(&self, _texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        Err(crystalline_index::IndexError::Remote(
            "Bedrock is busy or unreachable (throttled).".to_string(),
        ))
    }

    fn model_id(&self) -> &str {
        "topic-model"
    }

    fn dims(&self) -> usize {
        4
    }

    fn max_input_tokens(&self) -> usize {
        512
    }
}

/// A provider that answers like [`TopicEmbedder`] after sleeping `delay`, for
/// the probe timeout path.
pub struct SleepyEmbedder {
    pub delay: std::time::Duration,
}

#[async_trait::async_trait]
impl EmbeddingProvider for SleepyEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        tokio::time::sleep(self.delay).await;
        Ok(texts.iter().map(|t| TopicEmbedder::embed_one(t)).collect())
    }

    fn model_id(&self) -> &str {
        "topic-model"
    }

    fn dims(&self) -> usize {
        4
    }

    fn max_input_tokens(&self) -> usize {
        512
    }
}

/// A provider that answers like [`TopicEmbedder`] after blocking the calling
/// thread for `delay` via `std::thread::sleep`, unlike [`SleepyEmbedder`]'s
/// `tokio::time::sleep`. The synchronous sleep is not a cancellation point,
/// so nothing yields back to the runtime while it runs: this is what a store
/// statement that steps synchronously looks like from the caller's side (the
/// turso binding only yields on an IO status), and it is the only way this
/// suite can make a probe run well past [`crystalline_service::similar::SIMILAR_TIMEOUT`]
/// without `tokio::time::timeout` cutting it.
pub struct BlockingEmbedder {
    pub delay: std::time::Duration,
}

#[async_trait::async_trait]
impl EmbeddingProvider for BlockingEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        std::thread::sleep(self.delay);
        Ok(texts.iter().map(|t| TopicEmbedder::embed_one(t)).collect())
    }

    fn model_id(&self) -> &str {
        "topic-model"
    }

    fn dims(&self) -> usize {
        4
    }

    fn max_input_tokens(&self) -> usize {
        512
    }
}

// --- tracing capture --------------------------------------------------------

/// Every `tracing` event emitted while this is the thread's default
/// subscriber, rendered as `LEVEL message field=value ...` lines.
///
/// Held behind an `Arc` so the layer installed in the subscriber and the test
/// reading the lines are the same buffer. Thread-local rather than global on
/// purpose: `#[tokio::test]` runs its whole future, spawned tasks included, on
/// the one thread, so the guard covers a background device flow too, and two
/// tests in the same binary cannot capture each other's lines.
#[derive(Clone, Default)]
pub struct CapturedLogs(Arc<Mutex<Vec<String>>>);

impl CapturedLogs {
    /// The captured lines so far, oldest first.
    pub fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    /// Whether some captured line contains `needle`.
    pub fn any_contains(&self, needle: &str) -> bool {
        self.lines().iter().any(|l| l.contains(needle))
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapturedLogs {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        use std::fmt::Write as _;

        struct Fields<'a>(&'a mut String);
        impl tracing::field::Visit for Fields<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write as _;
                if field.name() == "message" {
                    let _ = write!(self.0, " {value:?}");
                } else {
                    let _ = write!(self.0, " {}={value:?}", field.name());
                }
            }
        }

        let mut line = String::new();
        let _ = write!(line, "{}", event.metadata().level());
        event.record(&mut Fields(&mut line));
        self.0.lock().unwrap().push(line);
    }
}

/// Installs [`CapturedLogs`] as this thread's default subscriber, returning
/// the buffer and the guard that keeps it installed. Drop the guard (or let
/// the test end) to restore the previous default.
pub fn capture_logs() -> (CapturedLogs, tracing::subscriber::DefaultGuard) {
    use tracing_subscriber::layer::SubscriberExt as _;

    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::registry().with(logs.clone());
    let guard = tracing::subscriber::set_default(subscriber);
    (logs, guard)
}

// --- GitHub connect auth: shared test double --------------------------------

/// A fake [`ConnectAuth`] for the `configure` tool's connect actions and the
/// engine-level GitHub status/ready/disconnect verbs. Lifted out of
/// `tests/collab/mcp_collab.rs` (formerly `FakeConnectAuth`) so both that suite and
/// `tests/domains/domain_admin.rs` share one double instead of keeping two: the
/// general one-shot constructor [`fake_auth`] sets all three outcomes once,
/// each consumed exactly once by its matching method, with
/// `run_device_flow` blockable on `run_gate` so a test can observe the
/// "still waiting on the user" state before letting the flow land;
/// [`StubConnectAuth::accepting`] and [`StubConnectAuth::denying`] are
/// narrower convenience constructors for tests that only need a
/// token-validate acceptor or a device flow that always fails once released.
pub struct StubConnectAuth {
    /// The device-flow starts to hand out, in order, one per call. A queue
    /// rather than a single one-shot because a restart asks the same double
    /// for a SECOND code, and the test that proves the code changed needs the
    /// two to differ (see [`StubConnectAuth::queue_start`]).
    start_results: Mutex<std::collections::VecDeque<Result<DeviceFlowStart, RemoteError>>>,
    /// Gates `run_device_flow`'s completion; a test releases it with
    /// `auth.run_gate.notify_one()` once it has observed the "still waiting
    /// on the user" state.
    pub run_gate: Arc<tokio::sync::Notify>,
    run_result: Mutex<Option<Result<String, RemoteError>>>,
    validate_result: Mutex<Option<Result<String, RemoteError>>>,
    /// When set, every `validate_token` call returns this login instead of
    /// consuming `validate_result`, so a connect in any test never panics on
    /// a used-up one-shot outcome. Backs [`StubConnectAuth::accepting`].
    accept_any: Option<String>,
    /// Set when a `run_device_flow` future is dropped before it produced an
    /// answer - which is exactly what an abandoned flow's aborted task looks
    /// like from inside the double. Read with
    /// [`StubConnectAuth::run_was_abandoned`]. A future that runs to
    /// completion disarms its witness first, so a normal landing never sets
    /// this.
    run_abandoned: Arc<std::sync::atomic::AtomicBool>,
    /// Set the moment a `run_device_flow` future is first polled, so a test
    /// that wants to abandon a flow can first wait until there is something
    /// to abandon - a spawned task that has never been polled would be
    /// aborted before it entered the double at all.
    run_entered: Arc<std::sync::atomic::AtomicBool>,
}

/// Set on drop unless disarmed: how [`StubConnectAuth`] notices that the
/// engine abandoned a device flow instead of letting it finish.
struct RunWitness {
    flag: Arc<std::sync::atomic::AtomicBool>,
    armed: bool,
}

impl Drop for RunWitness {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// The general one-shot double (the original `FakeConnectAuth` constructor):
/// each of the three outcomes is set once here and consumed exactly once by
/// its matching `ConnectAuth` method.
pub fn fake_auth(
    start: Result<DeviceFlowStart, RemoteError>,
    run: Result<String, RemoteError>,
    validate: Result<String, RemoteError>,
) -> Arc<StubConnectAuth> {
    Arc::new(StubConnectAuth {
        start_results: Mutex::new(std::collections::VecDeque::from([start])),
        run_gate: Arc::new(tokio::sync::Notify::new()),
        run_result: Mutex::new(Some(run)),
        validate_result: Mutex::new(Some(validate)),
        accept_any: None,
        run_abandoned: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        run_entered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    })
}

/// A device-flow start payload with fixed, inert field values, for a
/// `ConnectAuth` fake's `start_device_flow` outcome.
pub fn device_flow_start() -> DeviceFlowStart {
    DeviceFlowStart {
        device_code: "devcode".to_string(),
        user_code: "ABCD-1234".to_string(),
        verification_url: "https://github.com/login/device".to_string(),
        interval_secs: 0,
        expires_in_secs: 900,
    }
}

impl StubConnectAuth {
    /// Validates any token as `user`, repeatably. Device flow start always
    /// fails (`RemoteError::NotConnected`): a test built this way needs no
    /// device path.
    pub fn accepting(user: &str) -> Self {
        Self {
            start_results: Mutex::new(std::collections::VecDeque::from([Err(
                RemoteError::NotConnected,
            )])),
            run_gate: Arc::new(tokio::sync::Notify::new()),
            run_result: Mutex::new(Some(Err(RemoteError::NotConnected))),
            validate_result: Mutex::new(None),
            accept_any: Some(user.to_string()),
            run_abandoned: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            run_entered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// A device flow that starts with a canned code (`ABCD-1234` at
    /// `https://github.example/device`), blocks on the returned `Notify`
    /// until released, then fails, reporting `reason` as GitHub's own
    /// refusal (a `RemoteError::Api`, the shape a declined or expired flow
    /// arrives in).
    ///
    /// The gate is what makes a device-flow test deterministic: the engine
    /// *spawns* the task that runs the flow, so a stub that failed instantly
    /// could land - and, on the next status read, clear - its outcome before
    /// the caller has even read the body of the response that started it.
    pub fn denying(reason: &str) -> (Self, Arc<tokio::sync::Notify>) {
        let gate = Arc::new(tokio::sync::Notify::new());
        let auth = Self {
            start_results: Mutex::new(std::collections::VecDeque::from([Ok(DeviceFlowStart {
                device_code: "devcode".to_string(),
                user_code: "ABCD-1234".to_string(),
                verification_url: "https://github.example/device".to_string(),
                interval_secs: 0,
                expires_in_secs: 900,
            })])),
            run_gate: gate.clone(),
            run_result: Mutex::new(Some(Err(RemoteError::api(403, reason.to_string())))),
            validate_result: Mutex::new(None),
            accept_any: None,
            run_abandoned: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            run_entered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        (auth, gate)
    }

    /// Queues one more device-flow start, handed out after the ones already
    /// queued. What a restart test uses to give the second sign-in a code
    /// that differs from the first.
    pub fn queue_start(&self, start: Result<DeviceFlowStart, RemoteError>) {
        self.start_results.lock().unwrap().push_back(start);
    }

    /// Re-arm the one-shot run and validate outcomes.
    ///
    /// The constructors set each once, which is right for a test that drives
    /// exactly one sign-in. A test whose flow may legitimately run a second
    /// time - a restart that abandons the first and starts again - would
    /// otherwise panic inside the double on the used-up outcome, and a panic in
    /// a double reads as a bug in the code under test. Pairs with
    /// [`StubConnectAuth::queue_start`], which does the same for the code.
    pub fn rearm(&self, run: Result<String, RemoteError>, validate: Result<String, RemoteError>) {
        *self.run_result.lock().unwrap() = Some(run);
        *self.validate_result.lock().unwrap() = Some(validate);
    }

    /// Whether a `run_device_flow` future was dropped before it answered -
    /// the shape an abandoned flow's aborted task has from in here. Polled
    /// rather than awaited: an abort takes effect at the task's next poll.
    pub fn run_was_abandoned(&self) -> bool {
        self.run_abandoned.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether a `run_device_flow` future has been polled at least once.
    pub fn run_was_entered(&self) -> bool {
        self.run_entered.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl ConnectAuth for StubConnectAuth {
    async fn start_device_flow(
        &self,
        _auth_base: &str,
        _client_id: &str,
    ) -> Result<DeviceFlowStart, RemoteError> {
        if self.accept_any.is_some() {
            // The acceptor has no device path, and says so repeatably: a
            // suite that drives the connect route more than once (the write
            // matrix does) must get the same refusal every time rather than
            // panic on a used-up one-shot.
            return Err(RemoteError::NotConnected);
        }
        self.start_results
            .lock()
            .unwrap()
            .pop_front()
            .expect("start_device_flow result not set")
    }

    async fn run_device_flow(
        &self,
        _auth_base: &str,
        _client_id: &str,
        _start: &DeviceFlowStart,
    ) -> Result<String, RemoteError> {
        self.run_entered
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut witness = RunWitness {
            flag: self.run_abandoned.clone(),
            armed: true,
        };
        self.run_gate.notified().await;
        let answer = self
            .run_result
            .lock()
            .unwrap()
            .take()
            .expect("run_device_flow result not set");
        witness.armed = false;
        answer
    }

    async fn validate_token(
        &self,
        _api_url: Option<&str>,
        _token: &str,
    ) -> Result<String, RemoteError> {
        if let Some(user) = &self.accept_any {
            return Ok(user.clone());
        }
        self.validate_result
            .lock()
            .unwrap()
            .take()
            .expect("validate_token result not set")
    }
}

// --- scratch state directory -------------------------------------------------

/// The process-wide scratch redirection, reference counted. `None` until the
/// first handle is taken and again once the last one drops.
static SCRATCH: std::sync::Mutex<Option<Scratch>> = std::sync::Mutex::new(None);

struct Scratch {
    dir: tempfile::TempDir,
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
    handles: usize,
}

/// The base-directory variables both platform strategies read, the same seven
/// `crates/cli/tests/common` sets for the child processes it spawns. Setting
/// the Windows names on unix is harmless, so one list covers both.
const BASE_DIR_VARS: [&str; 7] = [
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
];

/// Points the base directories at a scratch home for as long as any handle is
/// alive, restoring the surrounding environment when the last one drops.
///
/// Needed by any in-process test that reaches code writing under
/// `crystalline_core::config::state_dir()` - the maintenance state file the
/// REST write handlers and the evolve run recorder stamp - so a test run never
/// leaves anything in the developer's real state directory.
///
/// Reference counted rather than a mutex held for the test's duration,
/// because a single test may build several servers (the write matrix builds
/// three) and a second acquisition would otherwise wait on the first for ever.
/// One redirection per process is exactly one per test under `cargo nextest`,
/// which runs each test in its own process and is what CI runs; a plain
/// `cargo test` run shares one scratch home across the tests of a binary,
/// which still keeps every write out of the developer's state directory.
pub struct ScratchStateDir {
    home: std::path::PathBuf,
}

impl ScratchStateDir {
    /// Take a handle, redirecting the base directories if this is the first.
    pub fn acquire() -> ScratchStateDir {
        let mut slot = SCRATCH.lock().unwrap();
        if let Some(scratch) = slot.as_mut() {
            scratch.handles += 1;
            return ScratchStateDir {
                home: scratch.dir.path().to_path_buf(),
            };
        }
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let previous = BASE_DIR_VARS
            .iter()
            .map(|v| (*v, std::env::var_os(v)))
            .collect();
        // SAFETY: the environment is restored when the last handle drops, and
        // every mutation happens under the SCRATCH lock.
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("XDG_CONFIG_HOME", home.join("config"));
            std::env::set_var("XDG_STATE_HOME", home.join("state"));
            std::env::set_var("XDG_CACHE_HOME", home.join("cache"));
            std::env::set_var("USERPROFILE", &home);
            std::env::set_var("APPDATA", home.join("state"));
            std::env::set_var("LOCALAPPDATA", home.join("local"));
        }
        *slot = Some(Scratch {
            dir,
            previous,
            handles: 1,
        });
        ScratchStateDir { home }
    }

    /// The scratch home itself, for a test asserting that what it wrote landed
    /// under it.
    pub fn home(&self) -> &std::path::Path {
        &self.home
    }

    /// The maintenance state file this redirection resolves.
    pub fn maintenance_path(&self) -> std::path::PathBuf {
        crystalline_service::maintenance::path().unwrap()
    }
}

/// Serializes the tests that assert over the *whole* maintenance state file.
///
/// [`ScratchStateDir`] redirects one home per process, so every test in a
/// binary shares one `maintenance.json`. Under `cargo nextest` each test owns
/// its process and that is invisible; under plain `cargo test` - this repo's
/// canonical fallback - the tests of one binary are threads, and an assertion
/// like "the file did not change" or "the backlog is empty" is only true while
/// nothing else is writing. A test that can phrase its claim as "the list
/// gained my domain" needs no lock and should not take one; a test that needs
/// exclusivity takes this and holds the guard for its duration.
///
/// A tokio mutex rather than a `std` one because the guard is held across
/// `await` points by design.
pub async fn maintenance_guard() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    LOCK.lock().await
}

impl Drop for ScratchStateDir {
    fn drop(&mut self) {
        let mut slot = SCRATCH.lock().unwrap();
        let Some(scratch) = slot.as_mut() else {
            return;
        };
        scratch.handles -= 1;
        if scratch.handles > 0 {
            return;
        }
        for (var, value) in &scratch.previous {
            // SAFETY: as above, under the SCRATCH lock.
            unsafe {
                match value {
                    Some(v) => std::env::set_var(var, v),
                    None => std::env::remove_var(var),
                }
            }
        }
        *slot = None;
    }
}

// --- one authenticated MCP conversation over the real transport ---------------
//
// Shared rather than duplicated: `mcp_auth.rs` drives the gate with it and
// `overlay_domains.rs` drives an authenticated search through it, and both need
// the identical handshake. Raw HTTP/1.1 rather than a client library for the
// reason the session's own doc gives.

/// The same handshake from a client naming itself `client`, which is the whole
/// of what a client gets to say about its own identity and therefore the input
/// the provenance composition has to be safe against.
pub fn initialize_body_as(client: &str) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": client, "version": "0.0.0" },
        },
    })
    .to_string()
}

/// One authenticated MCP conversation over the real transport: the legacy
/// handshake, the `notifications/initialized` that follows it, and the
/// `tools/call` POSTs a test drives afterwards.
///
/// Raw HTTP/1.1 over a fresh connection per request, modelled on
/// `tests/mcp/http_stream.rs`: a `tools/call` answer is a chunked SSE stream the
/// transport leaves open for the session's own use, so there is no
/// end-of-message a buffering client could wait for. Reading for a bounded
/// window and asserting on substrings is what that shape allows.
pub struct McpTestSession {
    addr: std::net::SocketAddr,
    session: String,
    token: Option<String>,
}

impl McpTestSession {
    /// Handshake at `addr` presenting `token`, then send the
    /// `notifications/initialized` a client owes the session before its first
    /// call.
    pub async fn open(addr: &std::net::SocketAddr, token: Option<&str>) -> McpTestSession {
        McpTestSession::open_as(addr, token, "mcp-auth-test").await
    }

    /// [`McpTestSession::open`] from a client that names itself `client`.
    pub async fn open_as(
        addr: &std::net::SocketAddr,
        token: Option<&str>,
        client: &str,
    ) -> McpTestSession {
        let handshake = raw_post(addr, &initialize_body_as(client), &[], token).await;
        assert!(
            handshake.starts_with("HTTP/1.1 200 "),
            "the handshake must be served:\n{handshake}"
        );
        let session = raw_session_id(&handshake);
        let ready = raw_post(
            addr,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            &[("Mcp-Session-Id", session.as_str())],
            token,
        )
        .await;
        assert!(
            ready.starts_with("HTTP/1.1 2"),
            "the initialized notification must be accepted:\n{ready}"
        );
        McpTestSession {
            addr: *addr,
            session,
            token: token.map(str::to_string),
        }
    }

    /// Call `tool` on this session, handing back the raw response bytes.
    pub async fn call_tool(&self, tool: &str, arguments: serde_json::Value) -> String {
        self.request(
            "tools/call",
            serde_json::json!({ "name": tool, "arguments": arguments }),
        )
        .await
    }

    /// Any JSON-RPC request on this session, for the surfaces that are not
    /// tool calls - `resources/read` among them.
    pub async fn request(&self, method: &str, params: serde_json::Value) -> String {
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": method,
            "params": params,
        })
        .to_string();
        raw_post(
            &self.addr,
            &body,
            &[("Mcp-Session-Id", self.session.as_str())],
            self.token.as_deref(),
        )
        .await
    }
}

/// Send one raw HTTP/1.1 POST and read back whatever arrives within a bounded
/// window (see [`McpTestSession`] for why the window is bounded rather than a
/// read to EOF). `headers` carries whatever the shape under test needs beside
/// the fixed ones - a session id for the legacy path, the era's standard
/// headers for a stateless one.
pub async fn raw_post(
    addr: &std::net::SocketAddr,
    body: &str,
    headers: &[(&str, &str)],
    token: Option<&str>,
) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut request = "POST / HTTP/1.1\r\n\
         Host: 127.0.0.1\r\n\
         Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         Connection: close\r\n"
        .to_string();
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    request.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    let _ = stream.write_all(request.as_bytes()).await;
    let _ = stream.flush().await;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(2500);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
            Ok(Err(_)) => break,
            Err(_) => break,
        }
    }
    String::from_utf8_lossy_owned(buf)
}

/// One `subscriptions/listen` stream over HTTP, read as it arrives: the POST
/// is sent with the era's `_meta` and standard headers, and the stream stays
/// open for [`ListenStream::next_within`] to read notifications off.
pub struct ListenStream {
    stream: tokio::net::TcpStream,
    seen: String,
}

impl ListenStream {
    /// Open a resources subscription at `addr` with `token` and `headers`
    /// beside the standard ones, and wait for its acknowledgment.
    pub async fn open(
        addr: &std::net::SocketAddr,
        token: &str,
        headers: &[(&str, &str)],
    ) -> ListenStream {
        use tokio::io::AsyncWriteExt;
        let era = "2026-07-28";
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": era,
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/clientInfo": { "name": "listen-test", "version": "0.0.0" },
                },
                "notifications": { "resourcesListChanged": true },
            },
        })
        .to_string();
        let mut request = format!(
            "POST / HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Content-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\n\
             Authorization: Bearer {token}\r\n\
             MCP-Protocol-Version: {era}\r\n\
             Mcp-Method: subscriptions/listen\r\n"
        );
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut listen = ListenStream {
            stream,
            seen: String::new(),
        };
        let ack = listen
            .next_within(std::time::Duration::from_secs(5))
            .await
            .unwrap_or_else(|| panic!("no acknowledgment:\n{}", listen.seen));
        assert_eq!(ack, "notifications/subscriptions/acknowledged");
        listen
    }

    /// The method of the next message on the stream, or `None` when nothing
    /// came within `wait`.
    pub async fn next_within(&mut self, wait: std::time::Duration) -> Option<String> {
        use tokio::io::AsyncReadExt;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if let Some(method) = self.take_message() {
                return Some(method);
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let mut chunk = [0u8; 8192];
            match tokio::time::timeout(remaining, self.stream.read(&mut chunk)).await {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return None,
                Ok(Ok(n)) => self.seen.push_str(&String::from_utf8_lossy(&chunk[..n])),
            }
        }
    }

    /// The method of the first whole `data:` line read so far, taken off.
    fn take_message(&mut self) -> Option<String> {
        loop {
            let start = self.seen.find("data: ")?;
            let end = start + self.seen[start..].find('\n')?;
            let line = self.seen[start + "data: ".len()..end].trim().to_string();
            self.seen.drain(..end);
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line)
                && let Some(method) = value["method"].as_str()
            {
                return Some(method.to_string());
            }
        }
    }
}

/// The `mcp-session-id` header out of a raw response head, case-insensitively.
pub fn raw_session_id(raw: &str) -> String {
    for line in raw.split("\r\n") {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("mcp-session-id")
        {
            return value.trim().to_string();
        }
    }
    panic!("no mcp-session-id header in response:\n{raw}");
}

/// A temp folder for a served fixture, removed when the process exits rather
/// than when the fixture drops.
///
/// A fixture that serves a router never stops its server: a co-editing room
/// still open when the test returns closes after the fixture is gone, and its
/// last save (a kept copy of a deleted draft, say) re-creates folders under a
/// `TempDir` that was just removed, which then stay in the temp dir. Removed
/// at exit, the folder outlives the runtime that wrote into it. The removal
/// ignores every error; a process that aborts leaves the folder behind, as a
/// `TempDir` would.
pub struct ExitTempDir(std::path::PathBuf);

impl ExitTempDir {
    pub fn new() -> ExitTempDir {
        static HOOK: std::sync::Once = std::sync::Once::new();
        let path = tempfile::tempdir().unwrap().keep();
        EXIT_DIRS.lock().unwrap().push(path.clone());
        // SAFETY: `atexit` only records the function pointer; the hook is a
        // plain `extern "C" fn` that does not unwind.
        HOOK.call_once(|| unsafe {
            libc::atexit(remove_exit_dirs);
        });
        ExitTempDir(path)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

/// Every folder an [`ExitTempDir`] made in this process.
static EXIT_DIRS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// The exit hook [`ExitTempDir::new`] registers once: remove every folder,
/// ignoring every error, since a panic here would cross the C boundary.
extern "C" fn remove_exit_dirs() {
    let dirs = match EXIT_DIRS.lock() {
        Ok(dirs) => dirs,
        Err(poisoned) => poisoned.into_inner(),
    };
    for dir in dirs.iter() {
        let _ = std::fs::remove_dir_all(dir);
    }
}
