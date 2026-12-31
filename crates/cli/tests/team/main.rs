//! One test binary for the team suites: origins, users, domain members, domain
//! review, domain rename, connect and the environment token.
//!
//! Each module below was a test binary of its own. The files are unchanged
//! apart from reaching the shared helpers as `crate::common`, so a test is
//! named `<module>::<test>` and an edit upstream relinks one binary here
//! instead of one per file.

#[path = "../common/mod.rs"]
mod common;
#[cfg(unix)]
#[path = "../common/daemon_env.rs"]
mod daemon_env;
#[cfg(unix)]
#[path = "../common/forge.rs"]
mod forge;
#[path = "../common/remote_server.rs"]
mod remote_server;
#[path = "../common/stand_in_forge.rs"]
mod stand_in_forge;

mod agents;
mod connect;
mod connect_app;
mod domain_members;
mod domain_rename;
mod domain_review;
mod env_token;
mod github_app;
mod origin;
mod reflection_reach;
#[cfg(unix)]
mod remote_run;
mod sources;
mod users;
