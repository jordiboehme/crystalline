//! Who a caller is and what they may touch: the account store with its
//! roles, sessions, tokens and grants, the per-domain access rules, and the
//! joins into somebody else's draft. When asked to, it also counts how many
//! people use this server ([`usage`]). No HTTP surface and no engine live
//! here; the engine and the JSON API both read these types.

// A failed print is a panic, and these crates run in the daemon: use
// `crystalline_core::say_err!` or a log line.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod account_match;
pub mod auth_store;
pub mod join;
pub mod scope;
pub mod usage;

pub use scope::OWNER_IDENTITY_NAME;
