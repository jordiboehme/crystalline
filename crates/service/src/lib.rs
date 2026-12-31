//! `crystalline-service` owns the single running instance of Crystalline for a
//! machine: the advisory lock and socket that guarantee exactly one process
//! holds the derived index, the daemon that watches Domains and runs the
//! embedding queue, the ctl control protocol, the rmcp tool router and the
//! JSON API the HTTP endpoint mounts at `/api/v1`.
//!
//! The CLI is a thin dispatcher over this crate. Data operations run through one
//! shared [`engine::Engine`], reached either over the socket (when a daemon owns
//! the index) or in-process (a brief standalone open). The MCP tools, the ctl
//! commands and the CLI data commands all funnel through that one engine.

// A failed print is a panic, and these crates run in the daemon: use
// `crystalline_core::say_err!` or a log line.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub(crate) mod agent_gate;
pub(crate) mod automation_ctl;
pub use automation_ctl::SKIP_RESTORE_COMMAND;
pub mod automation_trigger;
pub mod claim;
pub mod client;
pub mod control;
pub mod daemon;
pub mod daemon_task;
pub mod desktop_offer;
pub mod desktop_open;
pub mod desktop_state;
pub mod desktop_update;
#[cfg(feature = "postgres")]
pub mod durable;
mod first_admin;
pub mod instance;
pub use crystalline_identity::join;
mod line_limit;
pub mod logging;
pub mod mcp;
pub mod mcp_gate;
pub(crate) mod mcp_skills;
pub mod metrics;
pub mod remote_ctl;
pub mod route;
pub mod runs_in;
mod secret_start;
mod server_lag;
mod session_end;
#[cfg(windows)]
mod session_end_windows;
pub mod shaping;
#[doc(hidden)]
pub mod skills_seen;
mod standby;
pub use crystalline_identity::scope;
pub use crystalline_rest as rest;
pub mod stub;
mod tool_schema;
mod tool_usage;
#[cfg(feature = "fluid-ui")]
pub mod ui;
pub mod update;

pub use crystalline_engine::{PendingRename, RenameOwner, pending_rename};
pub use crystalline_engine::{
    changes, draft_start, engine, harness_cli, maintenance, nudge, overlay, overlay_journal,
    params, read_limit, settings, similar, subscribers, temp_store, web_url,
};
// Were crate-private modules of this crate; still only this crate's business.
pub(crate) use crystalline_engine::{domain_view, review, serving, toon};
pub use crystalline_rest::collab;

/// The name the consolidation sweep is advertised and dispatched under.
///
/// The router literal in [`mcp`], the `dispatch_engine` arm behind the ctl
/// `tool` command and the CLI's `evolve` verb all resolve through this one
/// constant, and a test in `crates/service/tests/mcp_tools.rs` asserts the
/// router advertises exactly it. A rename that misses the `#[tool(name = ...)]`
/// literal therefore fails CI instead of silently leaving the tool unrouted.
pub const EVOLVE_TOOL_NAME: &str = "evolve_engrams";

pub use claim::{
    CommandDbOwner, DatabaseOwned, SecretRoute, claim_database_for_command,
    existing_accounts_for_cli, keep_secrets_off_local_stores,
    keep_secrets_off_local_stores_for_command, open_accounts_for_cli, open_store_for_command,
    refuse_fix_when_owned, release_command_database, route_sealing_command, route_secret_command,
    route_server_sign_in, set_command_line,
};
pub use client::{
    ROUTING_READ_ONLY_KEY, VirtualRouting, adopt_domain_names_direct, collect_orphaned_domains,
    config_for_hint, config_for_report, config_with_document, configure, ctl_if_running,
    ctl_if_running_passive, ctl_required, ctl_routed, ctl_routed_waiting, discard_rename_journal,
    domain_export, domain_export_from_copy, domain_import, domain_remove, domain_rename,
    domain_review, machine_rename_owner, name_report, origin_add, origin_changes, origin_discard,
    origin_resolve, origin_share, origin_status, origin_update, origin_withdraw,
    register_in_document, run_mcp, run_tool, scaffold_virtual_manifest, served_skills,
    skill_sightings, tags_retag, use_daemon, virtual_routing_bullets, virtual_routing_from_daemon,
};
pub use crystalline_core::reflection::{ReflectionHome, ReflectionState};
pub use crystalline_engine::config_read::load_yaml_without_values;
pub use crystalline_engine::engine::{
    BackupChoice, ConfirmedTakeover, ConvergenceReport, Engine, EngineError, HistoryPage,
    OVERLAY_NEEDS_IDENTITY, REMOTE_APPLY_REFUSAL, REVIEW_NO_STACKING, RenameStep, SectionAuthors,
    ShareActor, TakeoverMode, WriteBlock, WrittenAttachment, WrittenReflectionAsset,
};
pub use crystalline_engine::harness_cli::{
    CliCapture, CliRun, SystemMcpRunner, run_harness_cli, run_harness_cli_capture,
};
pub use crystalline_engine::origin::{
    MAX_DIFF_TEXT_BYTES, UnsharedWork, default_domain_folder, parse_origin_spec, unshared_work,
};
pub use crystalline_engine::overlay::{EnvDomain, EnvOverlay, LoadedConfig};
pub use crystalline_engine::reflection_backup;
pub use crystalline_engine::registration;
pub use crystalline_engine::review::{FoldChoice, ReviewModeConfirm};
pub use crystalline_engine::similar::{SIMILAR_GUIDANCE, SimilarEngram, SimilarProbe};
pub use crystalline_identity::join::{Holder, Join, Joins};
pub use crystalline_identity::scope::{
    DecisionHolder, DomainAccess, DomainRight, DomainScreen, DomainVisibility, ReflectionCaller,
    ReflectionRight, Scope, WriteRights, overlay_actor, parse_write_list, reflection_right_word,
    write_list_matches,
};
pub use crystalline_remote::ops::DiscardTarget;
pub use daemon::EXIT_FENCED;
pub use daemon::{begin_task_start, run_serve};
pub use instance::{EXIT_LOCK_HELD, HttpBinding, LockHeld, ServeIntent, StartMode};
pub use mcp::McpServer;
pub use mcp_gate::{
    MCP_AUTH_REQUIRED, MCP_SESSION_IDENTITY_MISMATCH, McpGate, McpIdentity, SessionOwners,
};
pub use stub::{DegradedServer, StubStatus};
