//! The shared engine of Crystalline. Data operations run through one
//! [`engine::Engine`], reached over the socket when a daemon owns the index
//! or in-process for a brief standalone open; the MCP tools, the control
//! commands, the JSON API and the CLI data commands all funnel through it.

// A failed print is a panic, and these crates run in the daemon: use
// `crystalline_core::say_err!` or a log line.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod agent_name;
pub mod changes;
pub mod collab;
pub mod config_read;
#[doc(hidden)]
pub mod domain_view;
pub mod draft_merge;
pub mod draft_start;
mod embed_pace;
pub mod engine;
pub mod failure_watch;
pub mod harness_cli;
pub mod hidden_pick;
#[doc(hidden)]
pub mod index_files;
pub mod maintenance;
pub mod manager_write;
mod measured_provider;
pub mod nudge;
#[doc(hidden)]
pub mod origin;
pub mod overlay;
#[doc(hidden)]
pub mod overlay_files;
pub mod overlay_journal;
pub mod owner_call;
pub mod params;
pub mod pending;
pub mod persisted;
#[doc(hidden)]
pub mod poller;
mod query_embed;
pub mod read_limit;
pub mod registration;
mod rename;
pub mod request_id;
#[cfg(any(test, feature = "testing"))]
pub use rename::RenameHold;
/// A path spelled the one way both sides of a comparison spell it: canonical
/// where it exists, its nearest existing ancestor canonical plus the rest
/// where it does not. The rename journal and the daemon's config mismatch
/// check both use it.
pub use rename::canonical_text as canonical_path_text;
pub use rename::{
    MachineOwner, PendingRename, RenameOwner, RenameStep, discard_pending_rename,
    machine_rename_owner, pending_rename,
};
pub mod reflection_backup;
#[doc(hidden)]
pub mod review;
#[doc(hidden)]
pub mod run_writes;
#[doc(hidden)]
pub mod serving;
pub mod settings;
#[doc(hidden)]
pub mod share_staging;
pub mod similar;
pub mod subscribers;
pub mod temp_store;
#[cfg(test)]
pub(crate) mod test_vault;
pub mod timing;
#[doc(hidden)]
pub mod toon;
#[cfg(feature = "postgres")]
pub mod vault;
pub mod warn_once;
pub mod web_url;

// The identity crate's modules under the names the moved files already use,
// so every `crate::auth_store::`, `crate::join::` and `crate::scope::` path
// inside this crate resolves exactly as it did in crystalline-service.
pub(crate) use crystalline_identity::{auth_store, join, scope};
