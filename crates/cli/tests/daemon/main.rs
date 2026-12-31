//! One test binary for the daemon suites: the service lifecycle on unix and on
//! Windows and the MCP stub.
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
mod automation;
// The number every daemon there records is a seam of debug builds.
#[cfg(all(unix, debug_assertions))]
mod metrics;
#[cfg(all(unix, debug_assertions))]
#[path = "../common/otlp.rs"]
mod otlp;

// The package and task seams are read only in debug builds, so a release test
// build of these would ask the real package check and the real Task Scheduler.
#[cfg(debug_assertions)]
mod bridge;
#[cfg(unix)]
mod mcp_stub;
// The owner lock on Postgres: the standby phase of `serve`. Reaches the
// `Env` and `PgScratch` helpers of `service`.
#[cfg(unix)]
mod pg_owner;
// A redeploy on Postgres keeps every account, setting, domain and sealed
// secret; on Turso the state folder is the instance. Reaches the `Serve`
// helpers of `pg_owner`.
#[cfg(unix)]
mod pg_redeploy;
// A Crystalline server inside the test process, for a server sign-in made
// beside the daemon on Postgres (`pg_owner`).
#[cfg(all(unix, feature = "postgres"))]
#[path = "../common/remote_server.rs"]
mod remote_server;
// A stand-in for GitHub, for a team domain connected on Postgres.
#[cfg(all(unix, feature = "postgres"))]
#[path = "../common/stand_in_forge.rs"]
mod stand_in_forge;
// The same two seams as bridge above.
#[cfg(debug_assertions)]
mod packaged;
#[cfg(unix)]
mod service;
// The task seam is read only in debug builds, so a release test build would
// start the real daemon through the real Task Scheduler.
#[cfg(all(windows, debug_assertions))]
mod service_windows;
