//! `crystalline-remote` is the GitHub-backed team collaboration plumbing for
//! Crystalline: a forge-neutral [`Provider`] trait, the plain-text merge
//! engine and the on-disk origin state that let a Domain track a GitHub
//! repository. Every operation goes through the GitHub REST and Git Data
//! APIs behind [`Provider`]; git itself is never invoked as a binary or a
//! library, so it stays an implementation detail hidden from users and from
//! the rest of the workspace.
//!
//! Merge is three-way (base, local, upstream): the frontmatter key by key
//! through [`crystalline_core::frontmatter::merge_text`], the body and any
//! frontmatter that cannot be cut into keys line by line.
//!
//! This crate depends on `crystalline-core` only among workspace crates: it
//! reads and writes plain files (the working tree, the base snapshot, origin
//! state) and never touches the search index directly.
//! `crystalline-service` orchestrates the files this crate produces into the
//! existing sync engine.

// A failed print is a panic, and these crates run in the daemon: use
// `crystalline_core::say_err!` or a log line.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod archive;
pub mod backup_message;
pub mod changes;
pub mod digests;
pub mod error;
pub mod fanout;
pub mod github;
pub mod merge;
pub mod mounts;
pub mod ops;
pub mod progress;
pub mod provider;
pub mod provision_bundle;
pub mod reflections_backup;
pub mod reflections_restore;
pub mod reflections_takeover;
pub mod sealed;
pub mod server_client;
pub mod server_token;
pub mod sign_in;
pub mod source_cache;
pub mod source_set;
pub mod sources;
pub mod state;
pub mod text;
pub mod token;
pub mod tree;
mod unanswered;
pub mod vault;
pub mod walk;

pub use error::RemoteError;
pub use fanout::{
    Missing, Part, RRF_K, attach_row_urls, merge_evolve, merge_list_domains, merge_recent,
    merge_reflect, merge_search, missing_from, missing_from_evolve, missing_note,
    part_request_limit,
};
pub use github::GitHubProvider;
pub use github::app::{
    AppInfo, AppProbe, Collaborator, CommitIdentities, CommitIdentity, GithubApp, RepoRole,
    RepoVisibility, RepositoryFacts, token_user_identity,
};
pub use github::app_store::{AppCredentials, AppLookup, AppStore, AppStoreLock, read_marker};
pub use github::auth::{DeviceFlowStart, DevicePoll, GITHUB_CLIENT_ID, GithubUser, UserTokenGrant};
pub use github::{validate_repo, validate_repo_path};
pub use mounts::{
    Announcement, Hidden, HiddenReason, LOCAL_PLACE, LocalDomain, Mount, MountTable, NameMap,
    OriginIdentity, RemoteDomain, Route, SERVER_NOT_ROUTED, SkipReason, Skipped, ToolShape,
    Unoffered, assign, no_server_sentence, translate_address_to, translate_answer,
};
pub use ops::{
    ChangeSides, CommitReport, DIRECT_NO_AMEND, DiscardBase, DiscardRefusal, DiscardReport,
    DiscardTarget, FetchedCopies, MissingCopy, OriginStatusReport, PlannedAction, ProposeOutcome,
    ProposeReport, PullReport, SharePlan, SubscribeReport, TipSource, TipSources, Unrestorable,
    discard_local_files, fetch_proposed_copies, local_change_sides, materialise_base_paths,
    missing_proposed_copies, propose, propose_preview, pull, resolve_local_change, status,
    subscribe, tip_stamps, unshared_base, unshared_layers, unshared_sources,
};
pub use provider::{
    ChangeKind, CompareResult, Feedback, FileCommit, HeadProbe, OpenProposalRef, OriginSpec,
    ProposalHandle, ProposalRequest, ProposalState, Provider, StackInfo, StackMember, TreeContent,
    TreeWrite, UpstreamChange, git_blob_sha,
};
pub use provision_bundle::{
    BUNDLE_CAP, BUNDLE_COMMAND, BUNDLE_FAILURE_FILE, BundleLimits, BundleMeta, BundleRefresh,
    ConnectedProvision, bundle_failures, connected_provision, connected_provision_for,
    refresh_bundles, safe_relative, store_bundle, verified_bundle,
};
pub use server_client::{
    AGENT_FILES_CAPABILITY, AGENT_FILES_RELEASE, AUTOMATIC_KEY, Budget, CONNECT_TIMEOUT,
    CTL_TIMEOUT, Confirmation, Connection, CtlAnswer, DEFAULT_CONNECT_LIMIT, DOWN_WINDOW,
    FILE_ANSWER_CAP, FILE_COMMAND, ForwardedAgent, Health, INVALID_KIND, Limits, NOT_REMOTE,
    ONE_DOMAIN_LIMIT, PROGRESS_EVERY, Question, RUN_LIMIT_APPLIED_KEY, RUN_LIMIT_KEY,
    RUN_LIMIT_NOT_APPLIED, RemoteFailure, SESSION_END_COMMAND, Silence, UnansweredWrite,
    WRITE_CHECKSUM_RELEASE, form_body, http_client, run_limit_member, seconds, settle_refreshes,
    version_at_least, warm_http_client, warm_http_client_within,
};
pub use server_token::{
    CredentialKind, ServerCredential, ServerCredentialStore, server_folder, server_key,
};
pub use sign_in::{
    Connected, Disconnected, DomainChoice, Revocation, SignInError, connect_with_browser,
    connect_with_browser_choosing, connect_with_browser_within, connect_with_token,
    connect_with_token_choosing, connect_with_token_within, disconnect, disconnect_within,
    normalize_server_url,
};
pub use source_cache::{
    Cached, Fetched, HOOK_STATUS_FILE, ROUTING_FILE, STALE_AFTER, WEB_FILE, cached_offers,
    fetch_cached, read_cached, read_web_template, remote_domains, stale_line, unchecked_line,
    write_cached, write_web_template,
};
pub use source_set::{
    BackgroundRefresh, ConfigStamp, MountNote, MountedRouting, SourceSet, hidden_sentence,
};
pub use sources::{
    LOCAL_SUFFIX, MountRecord, REMOTE_DOMAINS_ENV, REMOTE_TOKEN_ENV, REMOTE_URL_ENV, SOURCES_FILE,
    SourceRecord, SourcesFile, default_source_name, env_source, load_sources, parse_domain_list,
    remote_dir, update_sources, valid_source_name,
};
pub use text::{ROUTING_BULLET_CHARS, ROUTING_BULLETS_MAX, one_line, routing_bullets};
pub use token::{
    MAX_IDENTITY_NAME_BYTES, StoredToken, TokenIdentity, TokenStore, valid_identity_name,
};
pub use vault::{SealedRow, SecretVault, VaultSummary};

/// Where a served instance answers the control protocol for a connected
/// Crystalline: the server mounts its route here and the client posts here.
pub const CTL_PATH: &str = "/api/v1/ctl";
