//! The daemon: `crystalline serve`. Owns the lock and socket, runs the file
//! watcher and the background embed queue, listens for `mcp` and `ctl`
//! connections and optionally serves the same tool router over streamable HTTP.

use std::collections::{HashMap, HashSet};
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crystalline_core::config::{self, GlobalConfig, McpAuth, bind_is_loopback};
use crystalline_identity::usage::{Usage, forget_old_uses};
use crystalline_index::{HostClaim, Store, StoreLock};
use interprocess::local_socket::tokio::Stream as IpcStream;
use notify::{RecursiveMode, Watcher};
use rmcp::transport::streamable_http_server::session::{ServerSseMessage, SessionId};
use serde_json::Value;
use tokio::sync::watch;

use crate::control::serve_ctl;
use crate::engine::{ConfigLook, Engine, WatchEvent};
use crate::instance::{acquire_ownership_after_standalone, read_mode_line};
use crate::mcp::McpServer;
use crate::overlay;
use crate::settings::DEFAULT_HTTP_ADDR;

/// How long a daemon asked to `--exit-when-idle` waits after its last socket
/// session ends before it leaves. Long enough for Claude Desktop to restart its
/// extension server and find the same daemon, short enough that nothing of the
/// extension outlives Desktop by more than a moment.
pub const IDLE_EXIT_GRACE: Duration = Duration::from_secs(5);

/// Startup banner, shown on a foreground start when stderr is a terminal.
const BANNER: &str = r"
                                             ◆───◆───◆
                                            ╱ ╲ ╱ ╲ ╱ ╲
                                           ◆───◆───◆───◇
                                          ╱ ╲ ╱ ╲ ╱ ╲ ╱ ╲
                                 ◆───◆───◆╌╌╌◆╌╌╌◆───◇───◇
                                ╱ ╲ ╱ ╲ ╱ · · · · · ╱ ╲ ╱
                               ◆───◆───◆───◇╌╌╌·╌╌╌◇───◇
                              ╱ ╲ ╱ ╲ ╱ ╲ ╱ · · · · · ╱
                             ◆╌╌╌◆╌╌╌◆───◇───◆╌╌╌◆╌╌╌◆
                              · · · · · ╱ ╲ ╱ ╲ ╱ ╲ ╱ ╲
                               ·╌╌╌·╌╌╌◇───◆───◆───◆───◇
                                · · · · · ╱ ╲ ╱ ╲ ╱ ╲ ╱ ╲
                                 ·╌╌╌·╌╌╌◆╌╌╌◆╌╌╌◆───◇───◇
                                          · · · · · ╱ ╲ ╱
                                           ·╌╌╌·╌╌╌◇───◇
                                            · · · · · ╱
                                             ·╌╌╌·╌╌╌◇

 ░░░░░░╗░░░░░░╗ ░░╗   ░░╗░░░░░░░╗░░░░░░░░╗ ░░░░░╗ ░░╗     ░░╗     ░░╗░░░╗   ░░╗░░░░░░░╗
▒▒╔════╝▒▒╔══▒▒╗╚▒▒╗ ▒▒╔╝▒▒╔════╝╚══▒▒╔══╝▒▒╔══▒▒╗▒▒║     ▒▒║     ▒▒║▒▒▒▒╗  ▒▒║▒▒╔════╝
▓▓║     ▓▓▓▓▓▓╔╝ ╚▓▓▓▓╔╝ ▓▓▓▓▓▓▓╗   ▓▓║   ▓▓▓▓▓▓▓║▓▓║     ▓▓║     ▓▓║▓▓╔▓▓╗ ▓▓║▓▓▓▓▓╗
██║     ██╔══██╗  ╚██╔╝  ╚════██║   ██║   ██╔══██║██║     ██║     ██║██║╚██╗██║██╔══╝
╚██████╗██║  ██║   ██║   ███████║   ██║   ██║  ██║███████╗███████╗██║██║ ╚████║███████╗
 ╚═════╝╚═╝  ╚═╝   ╚═╝   ╚══════╝   ╚═╝   ╚═╝  ╚═╝╚══════╝╚══════╝╚═╝╚═╝  ╚═══╝╚══════╝
";

/// The copyright line the foreground banner prints right after the
/// `crystalline {version} serving on ...` line - outside the `is_terminal`
/// guard, so a foreground run whose stderr is redirected to a file carries
/// it too. (`--daemon` never reaches this branch at all: there is no
/// terminal to print a banner to, and its own, separate startup output below
/// is limited to the `tracing::info!` lines a backgrounded first-run wizard
/// still needs.) It names the source as a courtesy
/// and for attribution, so the link sits where a user of a running instance
/// can see it. Read from the
/// environment rather than retyped, matching `crates/cli/src/main.rs`'s
/// `VERSION_BLOCK`.
const COPYRIGHT_LINE: &str = concat!(
    "Copyright (C) 2026 Jordi Böhme",
    " - ",
    env!("CARGO_PKG_LICENSE"),
    " - ",
    env!("CARGO_PKG_REPOSITORY"),
);

/// The copyright holder and year, named once for the whole workspace. Public
/// because `crates/cli/src/main.rs` builds its own `VERSION_BLOCK` with
/// `concat!`, which takes literal tokens only and so cannot read this: what it
/// can do is assert against it, which `the_version_block_and_the_banner_name_one_holder`
/// does, so the two spellings cannot drift apart unnoticed.
pub const COPYRIGHT_HOLDER: &str = "Copyright (C) 2026 Jordi Böhme";

pub use crate::overlay::{PARK_BLOCKING_ENV, TEST_CONFIG_LOOK_ENV, TEST_PARENT_PID_ENV};

/// How long a daemon parks one `spawn_blocking` task at startup, from
/// [`PARK_BLOCKING_ENV`], or `None`.
///
/// A test-only seam, named `TEST` for the same reason
/// `CRYSTALLINE_TEST_REBUILD_HOLD_MS` is: it is not a knob an install is meant
/// to set and nothing documents it as one. It stands in for the task that
/// kept a displaced daemon alive for minutes on 2026-09-23, a model download
/// running in `spawn_blocking`. A tokio runtime's drop waits for every such
/// task, and none of them can be cancelled, so a daemon that ended by
/// returning from `run_serve` stayed a live process holding the index long
/// after it had removed its record. The shutdown now ends in
/// `std::process::exit` instead (see [`Departure`]), and the test that proves
/// it needs a blocking task that is still running when the daemon is asked to
/// stop; a real download is neither hermetic nor slow on demand.
///
/// An unset, empty, zero or unparsable value parks nothing.
fn parked_blocking_task() -> Option<Duration> {
    std::env::var(PARK_BLOCKING_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(Duration::from_secs)
}

/// Leaves the graphics card when `run_serve` returns, which it does with an
/// error only: a good stop ends in [`Departure`].
struct CardLeaver;

impl Drop for CardLeaver {
    fn drop(&mut self) {
        crystalline_index::onnx::leave_card();
    }
}

/// How long a debug daemon waits at the start of its stop, from
/// `CRYSTALLINE_TEST_STOP_HOLD_MS`: the time a running share takes. A seam
/// for tests, like [`parked_blocking_task`].
#[cfg(debug_assertions)]
fn stop_hold() -> Option<Duration> {
    let text = std::env::var("CRYSTALLINE_TEST_STOP_HOLD_MS").ok()?;
    text.trim().parse().ok().map(Duration::from_millis)
}

/// How often a debug daemon checks that its test parent is still there.
#[cfg(debug_assertions)]
const TEST_PARENT_POLL: Duration = Duration::from_secs(1);

/// The reason a debug daemon gives when its test parent is gone.
#[cfg(debug_assertions)]
const TEST_PARENT_GONE: &str = "the test process that started it ended";

/// Resolve once the process [`TEST_PARENT_PID_ENV`] names no longer exists,
/// and never when the variable is unset, empty or not a pid.
///
/// A test-only seam, named `TEST` for the same reason as
/// [`PARK_BLOCKING_ENV`]. A test stops the daemons it started in its drop,
/// but a test process killed outright (a nextest timeout) runs no drop, and
/// its daemon ran on for days. Every test child carries the test's own pid,
/// a bridge passes it on to the daemon it starts through the environment it
/// inherits, and the daemon then leaves the way it does on `SIGTERM`. Only a
/// debug build has the read; in a release build this never resolves.
#[cfg(debug_assertions)]
async fn test_parent_gone() -> &'static str {
    let parent = std::env::var(TEST_PARENT_PID_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        // 0 and 1 are never a test process, and a value above i32::MAX
        // would wrap to a negative pid, which names a process group.
        .filter(|pid| (2..=i32::MAX as u32).contains(pid));
    let Some(parent) = parent else {
        return futures::future::pending().await;
    };
    loop {
        tokio::time::sleep(TEST_PARENT_POLL).await;
        if !crate::instance::process_alive(parent) {
            return TEST_PARENT_GONE;
        }
    }
}

/// The release build's twin of the seam above: it never resolves.
#[cfg(not(debug_assertions))]
async fn test_parent_gone() -> &'static str {
    futures::future::pending().await
}

/// How often the daemon looks at its config file for a domain it gained.
const CONFIG_LOOK: Duration = Duration::from_secs(5);

/// [`CONFIG_LOOK`], or what [`TEST_CONFIG_LOOK_ENV`] says: another pace, or
/// no look at all (`None`) for a test that needs a domain in the file which
/// the daemon does not serve. Only a debug build has the read.
fn config_look_every() -> Option<Duration> {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var(TEST_CONFIG_LOOK_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        return (ms > 0).then(|| Duration::from_millis(ms));
    }
    Some(CONFIG_LOOK)
}

/// How long a stop waits for the last metrics. A receiver that needs longer
/// does not get them.
const LAST_METRICS_WAIT: Duration = Duration::from_secs(2);

/// Run `finish`, which blocks and ends by itself within `wait`, and answer
/// what it says. A little after `wait` this gives up on it too, because it
/// may never have started when every blocking thread is busy.
async fn last_metrics_ended(
    finish: impl FnOnce() -> bool + Send + 'static,
    wait: Duration,
) -> bool {
    const LONGER: Duration = Duration::from_millis(250);
    let finish = tokio::task::spawn_blocking(finish);
    matches!(
        tokio::time::timeout(wait + LONGER, finish).await,
        Ok(Ok(true))
    )
}

/// Record the number a test asked for, so its daemon has something to send
/// ([`crystalline_core::metrics::sample`]). Only a debug build has it, and
/// without the variable it does nothing.
#[cfg(debug_assertions)]
fn record_test_sample() {
    if let Some(visits) = std::env::var("CRYSTALLINE_TEST_METRICS_SAMPLE")
        .ok()
        .and_then(|raw| raw.parse().ok())
    {
        crystalline_core::metrics::sample(visits);
    }
}

/// A tracked live session.
#[derive(Clone, serde::Serialize)]
struct SessionInfo {
    id: u64,
    kind: String,
    since: String,
}

/// Daemon-wide shared state, reachable from every session and the ctl handler.
pub struct Shared {
    /// The shared engine.
    pub engine: Arc<Engine>,
    /// The owning pid.
    pub pid: u32,
    /// The resolved HTTP address, if any.
    pub http_addr: Option<String>,
    started: Instant,
    sessions: std::sync::Mutex<HashMap<u64, SessionInfo>>,
    next_session: AtomicU64,
    http_sessions: Arc<AtomicUsize>,
    shutdown_tx: watch::Sender<bool>,
    /// The live socket-session count, published for the idle exit.
    sessions_tx: watch::Sender<usize>,
    /// The idle grace this daemon leaves after, when it was asked to.
    idle_exit: Option<Duration>,
    /// Why the daemon is stopping, recorded by whoever asked first, for the
    /// shutdown's first log line.
    shutdown_reason: std::sync::OnceLock<&'static str>,
    /// The status the process exits with: 0, or 1 once [`Shared::fail`]
    /// asked for the stop.
    exit_code: std::sync::atomic::AtomicI32,
    /// Set once the `ready` line is written, so it is written once.
    ready_logged: AtomicBool,
    /// The install method detected at start and the last update check,
    /// which the ctl `update_facts` answer reads.
    pub(crate) update: Arc<crate::update::UpdateState>,
}

impl Shared {
    /// A daemon's shared state over `engine` with nothing else running, for a
    /// test that drives the control socket's handler directly.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn for_test(engine: Arc<Engine>) -> Shared {
        let (shutdown_tx, _) = watch::channel(false);
        let (sessions_tx, _) = watch::channel(0usize);
        Shared {
            engine,
            pid: std::process::id(),
            http_addr: None,
            started: Instant::now(),
            sessions: std::sync::Mutex::new(HashMap::new()),
            next_session: AtomicU64::new(1),
            http_sessions: Arc::new(AtomicUsize::new(0)),
            shutdown_tx,
            sessions_tx,
            idle_exit: None,
            shutdown_reason: std::sync::OnceLock::new(),
            exit_code: std::sync::atomic::AtomicI32::new(0),
            ready_logged: AtomicBool::new(false),
            update: Arc::new(crate::update::UpdateState::detect(
                std::path::Path::new(""),
                &|_| None,
                None,
            )),
        }
    }

    /// Seconds since the daemon started.
    pub fn uptime_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// The number of live socket sessions.
    pub fn session_count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    /// The grace after which this daemon exits idle, when it was started with
    /// `--exit-when-idle`; `None` for a daemon that outlives its clients.
    pub fn idle_exit(&self) -> Option<Duration> {
        self.idle_exit
    }

    /// The cumulative number of HTTP sessions the daemon has served.
    pub fn http_session_count(&self) -> usize {
        self.http_sessions.load(Ordering::Relaxed)
    }

    /// The live sessions as JSON, newest ids first.
    pub fn sessions_json(&self) -> Value {
        let mut list: Vec<SessionInfo> = self.sessions.lock().unwrap().values().cloned().collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.id));
        serde_json::to_value(list).unwrap_or(Value::Null)
    }

    fn begin_session(&self, kind: &str) -> u64 {
        let id = self.next_session.fetch_add(1, Ordering::Relaxed);
        let mut sessions = self.sessions.lock().unwrap();
        sessions.insert(
            id,
            SessionInfo {
                id,
                kind: kind.to_string(),
                since: crystalline_core::time::now().rfc3339(),
            },
        );
        // Nobody listens unless the idle exit runs; a send with no receiver
        // is the normal case, not an error.
        let _ = self.sessions_tx.send(sessions.len());
        id
    }

    fn end_session(&self, id: u64) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.remove(&id);
        let _ = self.sessions_tx.send(sessions.len());
    }

    /// Signal shutdown to every watcher, recording `reason` (`ctl shutdown`,
    /// `idle exit`, a signal's name) unless an earlier request already
    /// recorded its own. Recorded before the send, so the shutdown that wakes
    /// on it always finds a reason.
    pub fn trigger_shutdown(&self, reason: &'static str) {
        let _ = self.shutdown_reason.set(reason);
        let _ = self.shutdown_tx.send(true);
    }

    /// Stop the daemon because it cannot do its job, so it exits with
    /// status 1 after the normal shutdown: a foreground serve whose HTTP
    /// endpoint did not come up (in a container HTTP is the only way in).
    pub(crate) fn fail(&self, reason: &'static str) {
        self.exit_code
            .store(1, std::sync::atomic::Ordering::Relaxed);
        self.trigger_shutdown(reason);
    }

    /// Write the one `ready` line, unless it was written or the daemon is
    /// already stopping because it failed. `http` is the address served, or
    /// what the line says instead (`off`, `failed`).
    fn announce_ready(&self, read_only: bool, http: Option<&str>) {
        if self.exit_code() != 0 || self.ready_logged.swap(true, Ordering::SeqCst) {
            return;
        }
        let facts = ready_facts(
            &self.engine.config(),
            &self.engine.auth_mcp_state(),
            self.engine.github_app_configured(),
            read_only,
            http,
            self.pid,
            self.started.elapsed(),
        );
        log_ready(
            &facts,
            tokio::runtime::Handle::current().metrics().num_workers(),
        );
    }

    /// The status the process exits with.
    fn exit_code(&self) -> i32 {
        self.exit_code.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Why the daemon is stopping: the reason the first
    /// [`Shared::trigger_shutdown`] recorded.
    fn shutdown_reason(&self) -> &'static str {
        self.shutdown_reason
            .get()
            .copied()
            .unwrap_or("an unrecorded request")
    }

    fn watch(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Resolve once shutdown has been signalled.
    pub async fn wait_shutdown(&self) {
        let mut rx = self.shutdown_tx.subscribe();
        loop {
            if *rx.borrow() {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    }
}

/// The first step of `serve --from-task`, before [`run_serve`] and before the
/// runtime starts: a daemon Task Scheduler started has System32 as its
/// working directory, nobody reads its stderr and, as a console program, it
/// was given a console window. So it drops the window, works in the state
/// folder like a spawned daemon and logs to daemon.log. From here on
/// everything that stops the start is in that log.
pub fn begin_task_start() {
    #[cfg(windows)]
    leave_console();
    if let Ok(dir) = config::state_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::env::set_current_dir(&dir);
    }
    if let Some(file) = crate::instance::daemon_log_file() {
        crystalline_core::say::set_stderr_unread();
        crate::logging::init_subscriber(std::sync::Mutex::new(file), Some(false), log_filter());
    }
}

/// `RUST_LOG` filters the daemon's log (the tracing `EnvFilter` syntax),
/// [`DEFAULT_LOG_FILTER`] when it is unset or does not parse.
fn log_filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER))
}

/// Detach this process from the console it was given, then forget the three
/// standard handles, which belong to that console. Kept, they stay set after
/// the console is gone, and a later print goes to a handle that refuses it
/// (issue #268) or, once its number is given out again, to another file of
/// this process. With no handle set, std treats a print as done. Nothing may
/// print between the two steps.
#[cfg(windows)]
fn leave_console() {
    use windows_sys::Win32::System::Console::{
        FreeConsole, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    // SAFETY: FreeConsole detaches this process from its console;
    // SetStdHandle only changes its table of standard handles, here to
    // "none".
    unsafe {
        FreeConsole();
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            SetStdHandle(which, std::ptr::null_mut());
        }
    }
}

/// The daemon's log filter when `RUST_LOG` is unset: `info`, with the crates
/// of the model download library (hf-xet: `xet`, `xet_client`, `xet_data`,
/// `xet_runtime` and `xet_core_structures`, all matched by the `xet` prefix)
/// at `warn`. They log every transfer step at info, dozens of lines a second
/// during a download. The download's own notice and progress line are
/// printed by Crystalline and are not filtered here.
///
/// The MCP library (`rmcp`) is at `warn` too: it writes several info lines
/// for every session ("Service started as server", "client initialized",
/// "input stream terminated", "serve finished", "create new session"), which
/// over the stateless modern HTTP protocol is a few lines a second while an
/// agent works, and "Service started as server" prints the client's whole
/// handshake. Its warnings and errors still reach the log, and
/// `RUST_LOG=info,xet=warn,rmcp=debug` brings every line back.
const DEFAULT_LOG_FILTER: &str = "info,xet=warn,rmcp=warn";

/// Run the daemon: `crystalline serve [--daemon] [--http <addr>] [--read-only]
/// [--take-over]`. The HTTP endpoint is on at [`DEFAULT_HTTP_ADDR`] unless it was
/// turned off, so `--http` moves it or closes it rather than opening it; see
/// `resolve_http`. The effective read-only mode is the explicit flag or
/// `service.read_only`; `take_over` forces host-lock claims for a deliberate host
/// migration in a shared database. `exit_when_idle` bounds the daemon's life to
/// [`IDLE_EXIT_GRACE`] past its last socket session, the Claude Desktop
/// extension's shape; see `spawn_daemon`. `breakaway_refused` says the
/// spawner could not start this daemon outside its own job; see
/// [`crate::runs_in`]. `from_task` says Task Scheduler started it (the
/// hidden `serve --from-task`); it implies `daemon_flag`, and the caller has
/// called [`begin_task_start`] before.
// The daemon's startup switches are flat on purpose, one clap flag each.
#[allow(clippy::too_many_arguments)]
pub async fn run_serve(
    daemon_flag: bool,
    autostarted: bool,
    http_flag: Option<String>,
    allowed_host_flag: Vec<String>,
    db: Option<PathBuf>,
    config_path: Option<PathBuf>,
    read_only: bool,
    take_over: bool,
    exit_when_idle: bool,
    breakaway_refused: bool,
    from_task: bool,
) -> anyhow::Result<()> {
    let daemon_flag = daemon_flag || from_task;
    // The first subscriber stays, so a task-started daemon keeps the log file
    // that `begin_task_start` opened, and has stderr when it could not.
    crate::logging::init_subscriber(std::io::stderr, None, log_filter());
    crate::logging::log_thread_plan();
    // Before the first model load. No other process may use the graphics card.
    crystalline_index::onnx::allow_card();
    let _card = CardLeaver;
    // How this binary was installed, detected once now and kept (S18):
    // after a package upgrade the running exe may no longer exist. The last
    // update check is loaded with it, so `status` has its facts before the
    // first check runs.
    let update = Arc::new(crate::update::UpdateState::at_start());

    // The single load chokepoint: parse the environment overlay, resolve the
    // config path (flag, then CRYSTALLINE_CONFIG, then the default) and layer
    // the overlay over the file. A bad known variable aborts startup here with
    // a message naming it.
    #[cfg_attr(
        not(feature = "postgres"),
        allow(unused_mut, reason = "only the postgres backend attaches a document")
    )]
    let mut loaded = overlay::load(config_path.as_deref())?;
    // The operator's own setup token, checked before anything binds so a
    // token under the floor stops the start with a sentence naming the
    // variable. Never printed or logged.
    let configured_setup =
        configured_setup_token(|k| std::env::var(k).ok(), |p| std::fs::read_to_string(p))
            .map_err(anyhow::Error::msg)?;
    // The secret key (spec D): on Postgres it is required, so a start
    // without it stops here, before the lock, and a standby without it
    // never takes the database. From here on this process keeps its secrets
    // in the vault, installed after the takeover. On Turso the key is
    // ignored, with one warning.
    let secret_key = crate::secret_start::read_for_start(loaded.effective.database().backend)?;
    #[cfg(not(feature = "postgres"))]
    let _ = secret_key;
    let read_only = read_only || loaded.effective.read_only();
    let db_path = resolve_db(db.as_deref())?;
    let http_addr = resolve_http(http_flag.as_deref(), &loaded.effective);
    let allowed_hosts = resolve_allowed_hosts(&allowed_host_flag, &loaded.effective);
    // A flag that contradicts configuration is said out loud. `tracing::warn!`
    // rather than the banner's `eprintln!` so the line reaches both a
    // foreground serve (the subscriber writes to stderr) and a `--daemon` one
    // (daemon.log), which is where a systemd or container operator reads.
    if http_flag.is_some() {
        let from_config = describe_http(resolve_http(None, &loaded.effective).as_ref());
        let from_flag = describe_http(http_addr.as_ref());
        let set_value = http_addr.clone().unwrap_or_else(|| "false".to_string());
        if let Some(line) = exposure_override_notice(
            "service.http",
            &http_clause(http_addr.as_ref()),
            "binds",
            &from_flag,
            &from_config,
            &set_value,
        ) {
            tracing::warn!("{line}");
        }
    }
    if !allowed_host_flag.is_empty() {
        let from_config = describe_hosts(&resolve_allowed_hosts(&[], &loaded.effective));
        if let Some(line) = exposure_override_notice(
            "service.allowed_hosts",
            &format!("accepts the Host values {}", describe_hosts(&allowed_hosts)),
            "accepts",
            &describe_hosts(&allowed_hosts),
            &from_config,
            &allowed_hosts.join(","),
        ) {
            tracing::warn!("{line}");
        }
    }
    // MCP sign-in on a reachable bind is said out loud at every start,
    // through the same channel as the notices above: stderr for a foreground
    // serve (and so `docker logs`), daemon.log for a daemonized one. An open
    // tier there is a warning, sign-in that the bind turned on an INFO line.
    // On Postgres `auth.mcp` may come from the configuration document, so
    // the lines wait for the takeover read (below).
    if overlay::config_mode(&loaded.effective) == overlay::ConfigMode::File {
        announce_mcp_auth(&resolve_mcp_auth(&loaded.effective, http_addr.as_deref()));
    }
    // The state folder holds the index, the accounts database and the log,
    // none of which another account on this machine may read: owner-only on
    // Unix, tightened here for an install from before that rule. Best effort,
    // since a folder this process cannot change must not stop the start.
    if let Ok(state) = crystalline_core::config::state_dir() {
        for problem in crystalline_core::owner_only::secure_state_dir(&state) {
            tracing::warn!("{problem}");
        }
    }
    // Record what this invocation asked to serve before anything can fail on
    // the lock: the refusal below needs it, and so do the record and /health.
    crate::instance::record_serve_intent(crate::instance::ServeIntent {
        started_by: if autostarted {
            crate::instance::StartMode::Autostart
        } else {
            crate::instance::StartMode::Serve
        },
        http: match &http_addr {
            Some(addr) => crate::instance::HttpBinding::Bound(addr.clone()),
            None => crate::instance::HttpBinding::Off,
        },
        allowed_hosts: allowed_hosts.clone(),
    });
    // Where this daemon runs, as far as its own command line knows it; the
    // rest is read from the OS when the report is built. Recorded before the
    // lock for the same reason as the intent: `publish` reads it.
    crate::runs_in::record_start(breakaway_refused, exit_when_idle, from_task);
    // How this daemon was started, for whoever displaces it after an upgrade:
    // its successor is started the same way. Recorded before the lock, like
    // the two above, because `publish` reads it.
    crate::instance::record_start_options(crate::instance::StartOptions::capture(
        db.as_deref(),
        &loaded.path,
        read_only,
        http_flag.as_deref(),
        &allowed_host_flag,
        exit_when_idle,
        &loaded.overlay,
    ));
    if breakaway_refused {
        tracing::warn!("{}", crate::runs_in::BREAKAWAY_REFUSED_WARNING);
    }
    // An env-defined domain that shadows a config file entry is worth one
    // startup warning (not one per `apply`, which runs constantly): the file
    // entry is silently overridden while the variable is set. On Postgres
    // the registry is the document over config.yaml, so the warning waits
    // for the takeover read (below).
    if overlay::config_mode(&loaded.effective) == overlay::ConfigMode::File {
        warn_shadowed_domains(&loaded.overlay, &loaded.file);
    }
    // Create any env-defined domain root that does not exist yet, before the
    // watcher computes its roots below: notify refuses to watch a missing
    // directory, so pre-creating the (possibly empty) root lets the watch arm
    // and preserves the watch-before-scan invariant with no watcher changes.
    // An env-origin domain is then bootstrapped into this root by the startup
    // task, its writes caught by the already-armed watch.
    for (name, env_domain) in loaded.overlay.env_domains() {
        if let Some(root) = env_domain.entry.file_path()
            && !root.exists()
            && let Err(e) = std::fs::create_dir_all(&root)
        {
            tracing::warn!(
                "could not create env-defined domain '{name}' root {}: {e}",
                root.display()
            );
        }
    }
    // This machine and state-directory's stable identity, generated on first use.
    // It turns on shared-database collaboration: the daemon claims a host lock per
    // file domain, renews it on a timer and releases it on shutdown.
    let instance_id = config::read_or_create_instance_id()?;

    // Take ownership first so a second daemon fails fast with the live pid.
    // A one-shot command holding it for a moment is waited for instead.
    let ownership = acquire_ownership_after_standalone().await?;
    // Kept where a stop during the Postgres start can take it too (see
    // `crate::standby`); on Turso only this function ever does.
    let ownership: HeldOwnership = Arc::new(std::sync::Mutex::new(Some(ownership)));

    // The lock is held, so this daemon is the only writer of the scratch
    // directory: reclaim whatever a killed predecessor left spilled there. The
    // directory itself was pointed at by the CLI before the runtime started
    // (see `temp_store::point_at_state_dir`).
    crate::temp_store::sweep_at_startup();

    // Only the daemon that owns this state folder sends metrics, a standby
    // too. This neither connects nor waits for the receiver.
    let metrics = crate::metrics::start(&instance_id);
    let count_usage = metrics.as_ref().is_some_and(|m| m.settings().usage);
    #[cfg(debug_assertions)]
    record_test_sample();

    // The stop signal, made before anything can listen for it: on Postgres
    // the control socket and the HTTP endpoint answer before the daemon's
    // shared state exists, and a stop they hear must reach the daemon too.
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    // On Postgres the socket is bound and the record published here, the
    // HTTP endpoint is bound, and the database is taken, or waited for as a
    // standby (see `crate::standby`). Every other backend gets `None` and
    // keeps the order below: the store first, then the socket and the record.
    //
    // The stop signals are one future for the whole life of the process.
    // Its first poll installs the signal handlers, which replace the default
    // disposition for good, so a second listener made later would miss a
    // signal that came in between. On Turso it is first polled by the
    // `select!` at the end, as before; on Postgres the standby wait and the
    // start polls it, and it comes back for that `select!` at the handover.
    let stop: StopFuture = Box::pin(async {
        tokio::select! {
            signal = wait_signal() => signal,
            gone = test_parent_gone() => gone,
        }
    });
    // A Postgres connection that leaves this machine without
    // `sslmode=verify-full` is said once at every start, active or standby,
    // before the database is taken; `status` and `doctor` say it too.
    #[cfg(feature = "postgres")]
    if let Some(warning) = crate::durable::database_tls_warning(&loaded.effective) {
        tracing::warn!("{warning}");
    }
    let (pg_start, turso_stop) = crate::standby::start_on_postgres(
        &loaded.effective,
        &ownership,
        &instance_id,
        autostarted,
        from_task,
        http_addr.as_deref(),
        &shutdown_tx,
        stop,
        (!daemon_flag).then_some("crystalline stopped"),
    )
    .await?;

    let store = open_store_for_start(&loaded.effective, Some(&db_path), pg_start.as_ref()).await?;
    start_step("store open");
    // On a schema the store open just created, the announce after the lock
    // found no owner table; the row is written now.
    // What the takeover read found, for the durable-state line below, so
    // the report does not read the document a second time; the same for
    // what the vault install counted.
    #[cfg(feature = "postgres")]
    let mut vault_secrets = crate::durable::SecretsState::default();
    #[cfg(feature = "postgres")]
    let takeover_document = match &pg_start {
        Some(pg) => {
            pg.announce().await?;
            // The sealed secrets: the key checked against the rows the
            // migrated database holds, and the vault installed, before the
            // engine is built and so before any credential is read.
            if let Some(key) = secret_key {
                let key_id = key.key_id();
                let summary = crate::secret_start::open_vault(pg, key).await?;
                vault_secrets = crate::durable::SecretsState {
                    key_configured: true,
                    key_id: Some(key_id),
                    sealed: Some(summary.rows as u64),
                    error: None,
                };
            }
            // The configuration document, read once now that this instance
            // owns the database and the store open made sure its table exists
            // (spec section C). A failed read stops the start: an instance
            // that went on with config.yaml alone would save over the stored
            // settings.
            let early_base = crate::settings::base_path(&loaded.effective);
            let document = read_document_at_takeover(&mut loaded, pg).await?;
            if let Some(line) =
                base_path_moved_warning(&early_base, &crate::settings::base_path(&loaded.effective))
            {
                tracing::warn!("{line}");
            }
            announce_mcp_auth(&resolve_mcp_auth(&loaded.effective, http_addr.as_deref()));
            warn_shadowed_domains(&loaded.overlay, &*loaded.persisted_view()?);
            Some(document)
        }
        None => None,
    };
    // `service.allowed_hosts` may come from the document too, and the router
    // is built after the read (the `--allowed-host` flag still wins), so the
    // recorded intent, `/health` and the record say what it accepts.
    #[cfg(feature = "postgres")]
    let allowed_hosts = match &pg_start {
        Some(_) => {
            let hosts = resolve_allowed_hosts(&allowed_host_flag, &loaded.effective);
            if hosts != allowed_hosts {
                crate::instance::refresh_allowed_hosts(hosts.clone());
                if let Err(e) = owned(&ownership, |o| o.publish()).and_then(|r| Ok(r?)) {
                    tracing::warn!("could not publish the record again ({e:#})");
                }
            }
            hosts
        }
        None => allowed_hosts,
    };
    // The document can set `service.read_only` too.
    let read_only = read_only || loaded.effective.read_only();
    // The owner of a Postgres database is its only active instance, so the
    // host lock of every domain it serves is its own: claimed with take-over,
    // never waited for until a killed predecessor's heartbeat goes stale.
    let take_over = take_over || pg_start.is_some();
    // A channel the engine uses to tell the watcher (spawned below) about a
    // domain registered after this daemon started, so it starts watching that
    // root without a restart. See `Engine::domain_root`'s fresh-config fallback.
    let (watch_tx, watch_rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    // A channel the embed worker (spawned below) listens on: every engine
    // operation that touches embeddings schedules its pass here instead of
    // running it inline, so the triggering request returns without waiting
    // on the model.
    let (embed_tx, embed_rx) = tokio::sync::mpsc::unbounded_channel();
    // The contradiction worker's channel: the embed worker asks for a pass
    // after every completed embed pass, and the embed tick asks while pending
    // is unknown or non-zero.
    let (contradiction_tx, contradiction_rx) = tokio::sync::mpsc::unbounded_channel();
    // The provider is built in the background (see below); text search and the
    // socket never wait on the model download. The engine holds the file config
    // and the overlay separately (persist and refresh hit the resolved file even
    // when it came from CRYSTALLINE_CONFIG); its effective config drives reads.
    let mut engine = Engine::new(store, loaded.file.clone(), None, Some(loaded.path.clone()))
        .with_watch_channel(watch_tx)
        .with_embed_channel(embed_tx)
        .with_contradiction_channel(contradiction_tx)
        .with_read_only(read_only)
        // Resolved once from the address the HTTP endpoint binds (the flag,
        // the environment or the config, read above as `http_addr`), after
        // the takeover read on Postgres, and read by every caller through
        // the engine.
        .with_auth_mcp_pinned(resolve_mcp_auth(&loaded.effective, http_addr.as_deref()))
        .with_instance_id(instance_id)
        .with_env_overlay(loaded.overlay.clone())
        .with_machine_owner_lookup(crate::client::machine_owner_for_engine());
    // On Postgres the configuration is the document read above, over
    // config.yaml as a read-only base, and every write goes there.
    if loaded.document.is_some() {
        engine = engine.with_persisted(loaded.persisted()?, loaded.base.clone())?;
    }
    // Told where the state directory is, as the standalone opener is: the
    // same path the engine resolves on its own in a release build, and under
    // the test seam (which refuses to guess one) the isolated directory a
    // test set, so the rename journal and the overlay journal are found.
    if let Ok(state) = config::state_dir() {
        engine = engine.with_state_dir(state);
    }
    // The name other instances show for this one: the public URL's host, else
    // this machine's hostname.
    let name = engine.config().instance_name();
    let engine = Arc::new(engine.with_instance_label(name));
    tokio::spawn(crate::engine::run_embed_worker(engine.clone(), embed_rx));
    // Its own task, never a shutdown step: a model download or a scoring
    // batch in flight is abandoned by `Departure`'s exit, not waited for.
    tokio::spawn(crate::engine::run_contradiction_worker(
        engine.clone(),
        contradiction_rx,
    ));
    // Off at start: one pass clears what a setting changed while the daemon
    // was down left behind, even when no provider ever loads and so no embed
    // pass hands over. On, the embed worker's handover asks as before. On a
    // shared database this pass clears nothing yet: the hosted file domains
    // are known only after the startup sync, which asks for the off pass
    // again once it has claimed them.
    if engine.contradiction_model().is_none() {
        engine.request_contradictions();
    }
    if let Some(park) = parked_blocking_task() {
        // Said out loud, so the test that sets it can tell its own parked
        // task from any other blocking work that happens to be running.
        tracing::info!("test hook: parking a blocking task for {}s", park.as_secs());
        tokio::task::spawn_blocking(move || std::thread::sleep(park));
    }

    // On Postgres the accounts live in the database this instance owns, and
    // nowhere else: they are opened and installed here, before the rename
    // below, which moves account records, and the first admin and the
    // setup token further down are asked of this same store. An accounts
    // file left in the state directory is never read. On Turso the file is
    // opened further down, after those two short-lived opens, as before.
    let pg_accounts = match &pg_start {
        Some(pg) => {
            #[cfg(not(feature = "postgres"))]
            let _ = pg;
            let access = open_domain_access(&engine, &loaded.effective, pg_start.as_ref()).await?;
            // The one durable-state line (spec section F), after the
            // accounts opened, and each thing left behind on this disk as
            // its own warning.
            #[cfg(feature = "postgres")]
            {
                let document = takeover_document.clone().unwrap_or_else(|| {
                    crate::durable::DocumentState::Unreadable(
                        "the configuration was not read at the takeover".to_string(),
                    )
                });
                let report = crate::durable::durable_state_of_owner(
                    &loaded,
                    pg.database(),
                    document,
                    vault_secrets,
                )
                .await;
                tracing::info!("{}", report.startup_line());
                if let Some(line) = report.config.base_domains_line() {
                    tracing::info!("{line}");
                }
                for warning in &report.warnings {
                    tracing::warn!("{warning}");
                }
            }
            access
        }
        None => None,
    };

    // A domain rename a stopped daemon left half done is finished before
    // anything reads the names: before the routing cache, the watcher, the
    // first sync and the orphan sweep, and before the socket is bound. A
    // rename that cannot be finished keeps its domain paused and says why;
    // every other domain is served.
    engine.finish_leftover_rename().await;

    // An install from before 0.37.0 whose domains live in the old default
    // root keeps it for new domains, written into its configuration once
    // (the document in document mode), before anything places a domain.
    // A failure is a warning: the next start, or the next registration,
    // checks again.
    if let Err(e) = engine.pin_legacy_domains_root(crystalline_engine::engine::PinCause::Start) {
        tracing::warn!(error = %e, "checking the domains root failed");
    }

    // This machine's sources (`crystalline connect`): the mount table its
    // owner's calls route through and the local copies it hides. Installed
    // only now, once the rename above is done, because that recovery reads
    // names the table could hide. Built from the caches alone, so a server
    // that is down never holds the start up. An explicit --db or --config
    // serves this machine's own index only.
    if crate::client::use_daemon(db.as_deref(), config_path.as_deref()) {
        crate::route::install_sources(&engine);
    }

    // Prime the routing cache once as the HTTP baseline: every HTTP session
    // shares this engine and reads its cache at initialize, and each socket
    // connection refreshes it again in `handle_conn` before serving.
    engine.refresh_routing_cache().await;

    // Bind the socket and publish the lock record: this is the readiness point,
    // reached before the provider build and the initial sync so clients attach
    // fast. On Postgres both happened before the store opened.
    let turso_listener = match &pg_start {
        Some(_) => None,
        None => {
            let listener = owned(&ownership, |o| o.bind_listener())??;
            owned(&ownership, |o| o.publish())??;
            start_step("record published");
            Some(listener)
        }
    };

    let (sessions_tx, sessions_rx) = watch::channel(0usize);
    let http_sessions = Arc::new(AtomicUsize::new(0));
    let shared = Arc::new(Shared {
        engine: engine.clone(),
        pid: std::process::id(),
        http_addr: http_addr.clone(),
        started: Instant::now(),
        sessions: std::sync::Mutex::new(HashMap::new()),
        next_session: AtomicU64::new(1),
        http_sessions: http_sessions.clone(),
        shutdown_tx,
        sessions_tx,
        idle_exit: exit_when_idle.then_some(IDLE_EXIT_GRACE),
        shutdown_reason: std::sync::OnceLock::new(),
        exit_code: std::sync::atomic::AtomicI32::new(0),
        ready_logged: AtomicBool::new(false),
        update: update.clone(),
    });
    // A warning when the server was late (no free worker or no CPU), so a
    // statement logged as slow then is not blamed on the database.
    tokio::spawn(crate::server_lag::run_server_lag(shared.watch()));
    // The extension's bounded life: started now, so a stub that dies before
    // it ever attaches (Desktop quitting mid-spawn) still ends this daemon.
    if exit_when_idle {
        let idle = shared.clone();
        let sharing = engine.clone();
        tokio::spawn(run_idle_exit(
            sessions_rx,
            IDLE_EXIT_GRACE,
            shared.watch(),
            move || sharing.share_running(),
            move || idle.trigger_shutdown("idle exit"),
        ));
    } else {
        drop(sessions_rx);
    }

    // Windows ends a windowless, consoleless process with the user's
    // session and tells it nothing. A hidden window gets the session end and
    // starts the same graceful stop `ctl shutdown` does. Every detached
    // daemon on Windows has one, however it started, because a spawned one
    // is ended at sign-out in the same silent way as a task-started one; a
    // foreground `serve` keeps its console and Ctrl+C.
    #[cfg(windows)]
    let _session_end = if daemon_flag {
        let stop = shared.clone();
        crate::session_end_windows::SessionEndWindow::start(
            &crate::session_end_windows::window_title(std::process::id()),
            Box::new(move |reason| stop.trigger_shutdown(reason)),
            crate::session_end::stopped_receiver(),
            crate::session_end::ENDSESSION_WAIT,
        )
    } else {
        None
    };

    // The one-time first-run setup token, drawn once per serve process and only
    // when it could still be spent. Two things have to be true: the bind is one
    // somebody else can reach (on loopback the wizard is authorized by the peer
    // address itself, so there is nothing to hand out and nothing to leak), and
    // this instance has no account yet (once one exists `POST /auth/setup`
    // answers 410 to everybody, so a token would be a secret nobody can use,
    // printed under a line offering a first admin that cannot be created).
    //
    // Drawn here rather than at the top of `run_serve` because the second
    // question needs the accounts database: asking after the ownership lock is
    // taken means a `serve` that loses that race never opens the file, and the
    // handle is closed again well before the HTTP task reopens it below. See
    // [`setup_token_for`] and the print just below - the token is said once and
    // never written anywhere again.
    //
    // On Postgres both questions go to the accounts store opened above.
    let (created_admin, setup_token) = match &pg_accounts {
        Some(store) => {
            let created = crate::first_admin::seed_from_environment_in(store, &engine).await?;
            let token = match http_addr.as_deref() {
                Some(addr) => setup_token_in(addr, store, configured_setup).await,
                None => None,
            };
            (created, token)
        }
        None => {
            let accounts_db = match crate::claim::accounts_location(&loaded.effective) {
                Ok(crystalline_core::config::AccountsLocation::File(path)) => Some(path),
                _ => None,
            };
            // The first admin from the environment (A9), made before the
            // token is asked about so an instance that just got its admin
            // draws none. The store it opens is dropped inside, so
            // `setup_token_for`'s own open is the only handle left. A refused
            // configuration fails the start here, with a sentence that never
            // carries the password.
            let created =
                crate::first_admin::seed_from_environment(accounts_db.as_deref(), &engine).await?;
            let token = match http_addr.as_deref() {
                Some(addr) => setup_token_for(addr, accounts_db.as_deref(), configured_setup).await,
                None => None,
            };
            (created, token)
        }
    };
    // Who reads which domain, known before anything is served or backed up,
    // with the HTTP surface on or off: a Reflection page this daemon writes
    // reaches every reader of its domain and the backup branch either way.
    // Opened after the two short-lived opens above have closed theirs, and
    // shared with the HTTP surface below, so this process holds one handle.
    // On Postgres it was opened before the rename.
    let accounts = match pg_accounts {
        Some(store) => Some(store),
        None => open_domain_access(&engine, &loaded.effective, pg_start.as_ref()).await?,
    };
    // Before the backup task runs: a backup with nobody to ask names every
    // person Someone.
    if let Some(auth) = &accounts {
        install_display_names(&engine, auth);
    }
    // The listing tells the metrics which loops have an agent. A later change
    // in this process tells them by itself.
    if let Some(auth) = &accounts
        && crystalline_core::metrics::on()
        && let Err(e) = auth.agents().await
    {
        tracing::warn!("the agents could not be read for the metrics: {e:#}");
    }
    // A server without an accounts file yet starts this with its HTTP
    // surface, which makes the file.
    if let Some(auth) = &accounts {
        start_usage(&engine, auth, count_usage, shared.watch());
    }
    // Who may read each env-defined team domain on an instance with a GitHub
    // App, recorded before anything is served so a private one is closed
    // from its first request on. A private record that cannot be written
    // stops the start: serving the domain open is the one thing not to do.
    engine
        .apply_env_readers()
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    if !daemon_flag {
        if !crate::logging::json_logs() && std::io::stderr().is_terminal() {
            crystalline_core::say_err!("{BANNER}");
        }
        crate::logging::console_line(&format!(
            "crystalline {} serving on {} (pid {})",
            env!("CARGO_PKG_VERSION"),
            owned(&ownership, |o| o.socket_display())?,
            shared.pid
        ));
        crate::logging::console_line(COPYRIGHT_LINE);
        if let Some(addr) = &http_addr {
            crate::logging::console_line(&format!("crystalline HTTP endpoint on http://{addr}"));
            crate::logging::console_line(&ui_startup_line(&loaded.effective, addr));
            if let Some(line) =
                oauth_without_a_consent_page(&loaded.effective, shared.engine.auth_oauth())
            {
                crate::logging::console_warning(line);
            }
            if let Some(drawn) = &setup_token {
                let at = setup_address(&loaded.effective, addr);
                match drawn.shown() {
                    Some(shown) => {
                        for line in setup_token_lines(&at, shown) {
                            crate::logging::console_line(&line);
                        }
                    }
                    None => crate::logging::console_line(&configured_setup_line(&at, drawn.var())),
                }
            }
        }
        if let Some(crate::first_admin::CreatedAdmin { line, .. }) = &created_admin {
            crate::logging::console_line(line);
        }
        if read_only {
            crate::logging::console_line(
                "crystalline serving read-only: content-mutating tools are disabled",
            );
        }
        if loaded.effective.domains.is_empty() {
            crate::logging::console_line(
                "no domains registered yet - agents can create one with add_domain, or run: crystalline domain add <name> <path>",
            );
        }
    } else {
        if let Some(crate::first_admin::CreatedAdmin { line, .. }) = &created_admin {
            tracing::info!("{line}");
        }
        if let (Some(addr), Some(drawn)) = (&http_addr, &setup_token) {
            // Daemonized, so there is no terminal reading the banner: the same two
            // lines go to the daemon log instead, once. Without them a backgrounded
            // non-loopback serve would offer a first-run wizard nobody can get
            // through and no way to find out why. A token the operator set is
            // named by its variable only.
            let at = setup_address(&loaded.effective, addr);
            match drawn.shown() {
                Some(shown) => {
                    for line in setup_token_lines(&at, shown) {
                        tracing::info!("{line}");
                    }
                }
                None => tracing::info!("{}", configured_setup_line(&at, drawn.var())),
            }
        }
    }

    // The watcher arms every startup domain's watch and only then fires this
    // one-shot; the initial sync below waits on it so its first scan never
    // begins before the watches are live. That watch-first-then-scan order
    // closes the startup twin of the dynamic-watch race: an external write into
    // a startup domain landing between the scan and the watch would otherwise be
    // lost, because inotify reports only events registered after `watch()`. See
    // the ordering invariant on `run_watcher`.
    let (watches_ready_tx, watches_ready_rx) = tokio::sync::oneshot::channel::<()>();

    // Initial sync, provider build and embed run in the background so readiness
    // is immediate. Sync needs no provider; the embed pass waits for it.
    {
        let e = engine.clone();
        let cfg = loaded.effective.clone();
        tokio::spawn(async move {
            // Hold the first scan until the watcher has armed the startup
            // watches; a dropped sender (watcher failed to start) lets it run.
            let _ = watches_ready_rx.await;
            // The startup sync claims each file domain's host lock (take_over
            // forces a migration); a domain held by another live instance is
            // skipped and served read-from-database. It returns once every
            // domain is walked: the reparse of a large domain after a parser
            // change goes on beside the steps below, so nobody waits for it
            // to search by meaning.
            drop(e.first_sync(take_over).await);
            // Bootstrap env-defined team domains that have no local state
            // yet: the zero-config read-only node's first contact with GitHub.
            // Runs before the embedding provider is built so it is not gated on
            // a model download; the embed pass just below covers the engrams it
            // writes. A missing connection is not fatal (the poller retries).
            e.bootstrap_env_origins().await;
            if let Some(provider) = crate::engine::build_provider(&cfg).await {
                e.set_provider(provider);
                // Only now, with the active model loaded and working, are the
                // other weights in the cache dead: a failed download must never
                // be the reason the only working model is deleted. The engine
                // decides whether this instance prunes at all (it does not when
                // it is read-only, when the provider is a remote one, or when
                // the active model is not one this build knows).
                match crystalline_core::config::models_dir() {
                    Ok(dir) => {
                        e.prune_model_cache(dir.clone()).await;
                        // The same moment settles the active model's own
                        // snapshots: older ones go once the pinned one has
                        // loaded, and a start on an older one fetches the
                        // pinned commit in the background.
                        e.settle_model_snapshots(dir).await;
                    }
                    Err(err) => tracing::warn!("could not locate the model cache: {err}"),
                }
                // Schedule on the worker, like every other caller: an inline
                // pass here runs beside the worker's, and two passes walk one
                // backlog with separate cursors, each re-embedding what the
                // other has in flight. The inline fallback is for an engine
                // with no worker wired, which a daemon never is.
                if !e.request_embed()
                    && let Err(err) = e.embed_pending().await
                {
                    tracing::warn!("initial embed failed: {err}");
                }
            }
        });
    }

    // The file watcher.
    {
        let e = engine.clone();
        // From the engine rather than the startup load: a rename finished
        // above changed the names.
        let watch_domains = domain_roots(&engine.config());
        let rx = shared.watch();
        tokio::spawn(async move {
            if let Err(err) =
                run_watcher(e, watch_domains, take_over, rx, watch_rx, watches_ready_tx).await
            {
                tracing::warn!("watcher stopped: {err}");
            }
        });
    }

    // The host-lock heartbeat timer: renews every lock this instance holds so
    // another instance does not take over a live host. A no-op when this instance
    // hosts nothing (uncontended single-instance deployments).
    {
        let e = engine.clone();
        let rx = shared.watch();
        let secs = engine.heartbeat_secs();
        tokio::spawn(async move {
            run_heartbeat(e, secs, rx).await;
        });
    }

    // The background origin poller: brings origin-connected domains up to
    // date on its own schedule, with no user call, by running one scheduling
    // pass (`Engine::origin_poll_tick`) on a short heartbeat. A no-op tick
    // when collaboration is off, unconnected or paused for a rate limit; see
    // that method for the full gating and backoff rules. Runs even on a
    // read-only instance: a pull is a derived-truth update, not a user
    // content write.
    {
        let e = engine.clone();
        let rx = shared.watch();
        tokio::spawn(async move {
            run_origin_poller(e, rx).await;
        });
    }

    // The Reflection backup: commits a home instance's settled Reflection
    // changes to their backup branch. A no-op tick when nothing is marked.
    {
        let e = engine.clone();
        let rx = shared.watch();
        tokio::spawn(async move {
            run_reflection_backup(e, rx).await;
        });
    }

    // The reflect count tick: counts every Reflection's open items for the
    // machine owner and records them in maintenance.json, where the hooks
    // and the remote hook_status read them. A no-op write when nothing
    // changed; an empty map when no Reflection is on.
    {
        let e = engine.clone();
        let rx = shared.watch();
        tokio::spawn(async move {
            run_reflect_count_tick(e, REFLECT_COUNT_HEARTBEAT, rx).await;
        });
    }

    // The loop triggers: a signed webhook to `automation.webhook.url` when
    // loop work waits on a domain whose MANIFEST turns its trigger on. Idle
    // without a URL; it does no work before its first window, so the start
    // never waits on it.
    {
        let e = engine.clone();
        let rx = shared.watch();
        tokio::spawn(async move {
            crate::automation_trigger::run_automation_triggers(e, rx).await;
        });
    }

    // The source poller: each connected server's routing model and
    // maintenance status, asked through their etags every SOURCE_POLL, and a
    // cheap look at sources.json and config.yaml every SOURCE_LOOK. A no-op
    // on a machine with no sources. Its own task, so the start never waits
    // on a server.
    {
        let e = engine.clone();
        let rx = shared.watch();
        tokio::spawn(async move {
            run_source_poller(e, SOURCE_POLL, SOURCE_LOOK, rx).await;
        });
    }

    // The look at the config file: a domain it gained is served, watched and
    // synced with nobody naming it. The names this start covers are taken
    // here, beside the watcher's.
    if let Some(every) = config_look_every() {
        let e = engine.clone();
        let look = engine.start_config_look();
        let rx = shared.watch();
        tokio::spawn(async move {
            run_config_look(e, look, every, rx).await;
        });
    }

    // The embed self-heal tick: re-fires the event-driven embed worker on a low
    // cadence whenever a backlog is left outstanding, so a transient provider
    // failure that consumed the worker's signal does not strand the backlog
    // until the next write. Never embeds inline (see run_embed_tick).
    {
        let e = engine.clone();
        let rx = shared.watch();
        tokio::spawn(async move {
            run_embed_tick(e, EMBED_TICK, rx).await;
        });
    }

    // The orphaned-row sweep: drops the engram rows of a domain nobody has
    // registered for a week, and stamps every registered domain on the way
    // past so a domain that is still registered can never age into a
    // candidate. Nothing is served from those rows in the meantime (an
    // unregistered domain is no hit, no count and no facet value), so this
    // reclaims disk rather than changing an answer. A read-only instance's
    // pass collects nothing and says so, which is why the task is spawned
    // there too.
    {
        let e = engine.clone();
        let rx = shared.watch();
        tokio::spawn(async move {
            run_orphan_sweep(e, ORPHAN_SWEEP, rx).await;
        });
    }

    // The update check: once a day while `update.check` is on and nothing
    // suppresses it, after a random wait so daemons started together do not
    // ask GitHub at the same second. Its own task, so neither the start nor
    // a request ever waits on GitHub.
    {
        let e = engine.clone();
        let rx = shared.watch();
        tokio::spawn(crate::update::check::run_update_checks(
            update.clone(),
            move || e.update_settings().0,
            crate::update::check::start_jitter(),
            crate::update::check::CHECK_WAKE,
            rx,
        ));
    }

    // The HTTP endpoint, which is on unless it was turned off. On Postgres it
    // was bound before the store opened (`None` inside when that bind
    // failed), and the full router goes into its slot.
    let early_http = pg_start.as_ref().map(crate::standby::PgStart::http_slot);
    let base = crate::settings::base_path(&loaded.effective);
    // A foreground serve (the container entrypoint) whose HTTP endpoint does
    // not come up stops with status 1: there HTTP is the only way in. A
    // `--daemon` run keeps its socket.
    let http_is_the_way_in = !daemon_flag;
    // With HTTP on, `ready` is written once the endpoint serves (or, in a
    // `--daemon` run, once it is known that it does not); with it off, once
    // the socket accepts.
    if http_addr.is_some() && matches!(early_http, Some(None)) {
        if http_is_the_way_in {
            shared.fail(HTTP_DID_NOT_COME_UP);
        } else {
            shared.announce_ready(read_only, Some(HTTP_FAILED));
        }
    }
    if let Some(addr) = http_addr.clone()
        && !matches!(early_http, Some(None))
    {
        let sh = shared.clone();
        let e = engine.clone();
        let sessions = http_sessions.clone();
        let rx = shared.watch();
        // A second receiver of the same signal for the event streams, which
        // end on it so the drain `run_http` waits for is never held open by
        // a browser; see `rest::RestState::with_shutdown`.
        let streams_rx = shared.watch();
        let token = setup_token.as_ref().map(|t| t.value().to_string());
        // The update facts `GET /auth/me` names an available release from,
        // asked per request from the state loaded at start (S31).
        let update_facts = update_facts_source(update.clone());
        tokio::spawn(async move {
            // Three failure classes, three sentences, because the remedy
            // differs: the endpoint never came up at all, the address was
            // already taken, or a live endpoint stopped later. With the
            // endpoint on by default the middle one is the one most people
            // will ever meet (an unrelated process holding 7411) and the
            // daemon is otherwise perfectly healthy, so that line has to name
            // the address, say what still works, and name the lever that
            // actually applies: a `--http` address beats both `service.http`
            // spellings, so telling a flag user to edit the config would be
            // advice that does nothing.
            let router = match http_service(
                accounts,
                allowed_hosts,
                e,
                sessions,
                token,
                streams_rx,
                update_facts,
                count_usage,
            )
            .await
            {
                Ok(router) => router,
                Err(err) => {
                    tracing::error!(
                        addr = %addr,
                        error = %format!("{err:#}"),
                        "HTTP endpoint for {addr} could not be built ({err:#}); this is the configuration it was built from rather than the address, and MCP over the socket is unaffected"
                    );
                    if http_is_the_way_in {
                        sh.fail(HTTP_DID_NOT_COME_UP);
                    } else {
                        sh.announce_ready(read_only, Some(HTTP_FAILED));
                    }
                    // The early endpoint keeps answering the probes, and
                    // nothing there says standby any more.
                    if let Some(Some(slot)) = &early_http {
                        slot.swap(crate::standby::probes_router(base));
                    }
                    return;
                }
            };
            if let Some(Some(slot)) = early_http {
                slot.swap(router);
                // Ready only while the early endpoint still serves: one that
                // stopped stays not ready, as it does on the Turso path.
                if slot.is_serving() {
                    set_ready(true);
                    sh.announce_ready(read_only, Some(&addr));
                }
                return;
            }
            let listener = match tokio::net::TcpListener::bind(&addr).await {
                Ok(listener) => listener,
                Err(err) => {
                    tracing::error!(
                        addr = %addr,
                        error = %err,
                        "{}",
                        http_bind_failure(&addr, &err, http_is_the_way_in)
                    );
                    if http_is_the_way_in {
                        sh.fail(HTTP_DID_NOT_COME_UP);
                    } else {
                        sh.announce_ready(read_only, Some(HTTP_FAILED));
                    }
                    return;
                }
            };
            sh.announce_ready(read_only, Some(&addr));
            if let Err(err) = run_http(listener, router, rx).await {
                tracing::error!(
                    addr = %addr,
                    error = %err,
                    "HTTP endpoint on {addr} stopped ({err}); MCP over the socket is unaffected and a daemon restart brings it back"
                );
            }
        });
    }

    // On Postgres the early responder hands the socket over now, and the
    // owner lock stays held in `database` until the last shutdown step.
    let (listener, database, mut stop) = match pg_start {
        Some(pg) => {
            let (listener, held, stop) = pg.hand_over(&shared).await?;
            (listener, Some(held), stop)
        }
        None => (
            turso_listener.ok_or_else(|| anyhow::anyhow!("the control socket was never bound"))?,
            None,
            turso_stop.ok_or_else(|| anyhow::anyhow!("the stop signals were never set up"))?,
        ),
    };
    let accept = tokio::spawn(accept_loop(listener, shared.clone()));
    if http_addr.is_none() {
        shared.announce_ready(read_only, None);
    }

    let reason = tokio::select! {
        signal = &mut stop => signal,
        _ = shared.wait_shutdown() => shared.shutdown_reason(),
    };
    shared.trigger_shutdown(reason);
    // First of all: Windows ends the process a few seconds after a sign-out,
    // and a note that is still open then counts as a bad end. The models that
    // are on the card go on working, and no new one gets there.
    crystalline_index::onnx::leave_card();
    #[cfg(debug_assertions)]
    if let Some(hold) = stop_hold() {
        tokio::time::sleep(hold).await;
    }

    // A share runs as a job of its own, so stopping HTTP no longer waits for
    // it: wait here, bounded, before the departure's deadline starts, so a
    // running share ends instead of being cut in the middle.
    engine
        .wait_for_running_shares(crate::engine::SHARE_SHUTDOWN_WAIT)
        .await;

    // From here the daemon ends in `std::process::exit`, never by returning:
    // see [`Departure`] for why, and for the watchdog that bounds every step
    // below by [`SHUTDOWN_DEADLINE`].
    tracing::info!(
        "stopping ({reason}); exiting within {}s",
        SHUTDOWN_DEADLINE.as_secs()
    );
    let departure = Departure::begin_held(ownership, SHUTDOWN_DEADLINE);

    departure.step("waiting for the accept loop");
    let _ = accept.await;

    // No new session from here on, so what is recorded now is nearly
    // everything. It blocks, and gives up on a receiver that does not answer.
    if let Some(metrics) = metrics {
        departure.step("counting the last people");
        last_people_counted(&engine).await;
        departure.step("sending the last metrics");
        let finish = move || metrics.finish(LAST_METRICS_WAIT);
        if !last_metrics_ended(finish, LAST_METRICS_WAIT).await {
            tracing::warn!("the last metrics were not sent in time");
        }
    }

    // Release every host lock this instance holds so a successor daemon acquires
    // immediately instead of waiting out the stale threshold. A no-op when this
    // instance hosts nothing.
    departure.step("releasing host locks");
    engine.release_hosts().await;

    // Best-effort WAL checkpoint so a stopped daemon's state dir holds a clean
    // single-file db, backup and copy friendly. Never fails shutdown:
    // checkpoint_wal logs and swallows any error itself, and the watchdog
    // bounds how long it may block.
    departure.step("checkpointing the WAL");
    engine.checkpoint_wal().await;

    // Taken and never given back: this waits for an operation already inside
    // the store to finish and admits no new one, so nothing writes to the
    // index between here and the exit.
    departure.step("waiting for the store");
    let store = engine.store();
    let _held = store.lock().await;

    // With the store held: a sign-in refresh a source call started is
    // waited for, with what is left of the deadline, so a token pair a
    // server rotated is saved, and then the database is released.
    settle_sign_ins_then_release(&departure, database.as_ref()).await;

    departure.finish_with(
        (!daemon_flag).then_some("crystalline stopped"),
        shared.exit_code(),
    )
}

/// The last two steps of a stop. A sign-in refresh a source call started is
/// waited for first, so a token pair a server rotated is saved while this
/// instance still owns the database: on Postgres the pair goes to the
/// vault, which answers only while the lock is held. The refresh touches no
/// index store. Then the database: last, so everything above still wrote as
/// the owner, `released_at` and the unlock, and a standby takes over without
/// the grace. Bounded by the departure's watchdog; a release that never ends
/// is cut by the exit, which frees the lock without `released_at`.
async fn settle_sign_ins_then_release(
    departure: &Departure,
    database: Option<&crate::standby::PgHeld>,
) {
    departure.settle_sign_ins().await;
    if let Some(database) = database {
        departure.step("releasing the database");
        database.release().await;
    }
}

/// Open the index store for the daemon's start: on Postgres with the owner's
/// connection settings (each connection tagged with the instance id and
/// fenced on the held lock), elsewhere as [`open_store_as_owner`] does.
async fn open_store_for_start(
    cfg: &GlobalConfig,
    db: Option<&Path>,
    pg: Option<&crate::standby::PgStart>,
) -> anyhow::Result<Arc<StoreLock<dyn Store>>> {
    #[cfg(feature = "postgres")]
    if let Some(pg) = pg {
        return Ok(crystalline_index::open_store_with(
            &cfg.database(),
            db,
            false,
            &pg.session_options(),
        )
        .await?);
    }
    #[cfg(not(feature = "postgres"))]
    let _ = pg;
    open_store_as_owner(cfg, db).await
}

/// Read the configuration document of the database `pg` owns and attach it
/// to `loaded`. Any failure is the start's: on Postgres the configuration
/// lives in the database, so this instance does not start without it.
#[cfg(feature = "postgres")]
async fn read_document_at_takeover(
    loaded: &mut overlay::LoadedConfig,
    pg: &crate::standby::PgStart,
) -> anyhow::Result<crate::durable::DocumentState> {
    let side = pg.side();
    let fatal = |e: String| {
        anyhow::anyhow!(
            "could not read the configuration in the database {} ({e}); on Postgres the configuration lives in the database, so this instance does not start without it",
            pg.database()
        )
    };
    let doc = side.load_config().await.map_err(|e| fatal(e.to_string()))?;
    let state = match &doc {
        Some(doc) => crate::durable::DocumentState::Saved(doc.updated_at),
        None => crate::durable::DocumentState::NotSaved,
    };
    loaded
        .attach_document(Arc::new(side), doc.map(|d| d.body))
        .map_err(|e| fatal(format!("{e:#}")))?;
    start_step("configuration read");
    Ok(state)
}

/// The start's warning when the configuration document moves the base path:
/// the early HTTP endpoint answered its probes under `early`, the base path
/// config.yaml and the environment give, and the full router serves under
/// `after`, the one the document's `service.public_url` gives. A document
/// saved before config.yaml or the environment changed can do this; a save
/// that would do it is refused.
#[cfg_attr(
    not(feature = "postgres"),
    allow(dead_code, reason = "only the postgres start reads a document")
)]
fn base_path_moved_warning(
    early: &crystalline_core::base::BasePath,
    after: &crystalline_core::base::BasePath,
) -> Option<String> {
    if early == after {
        return None;
    }
    let shown = |path: &crystalline_core::base::BasePath| {
        if path.is_root() {
            "/".to_string()
        } else {
            path.as_str().to_string()
        }
    };
    Some(format!(
        "the configuration in the database sets service.public_url with the base path {}, but config.yaml and the environment give {}; the health and readiness probes answered under {} until now and everything answers under {} from here on. Set the same service.public_url in config.yaml or CRYSTALLINE_SERVICE_PUBLIC_URL, or remove it from the database with `crystalline config unset service.public_url`",
        shown(after),
        shown(early),
        shown(early),
        shown(after)
    ))
}

/// Warn once at the start about each domain from the environment that
/// shadows an entry of the same name in `registry` (config.yaml, or on
/// Postgres the document over it).
fn warn_shadowed_domains(env: &overlay::EnvOverlay, registry: &GlobalConfig) {
    for name in env.shadowed_domains(registry) {
        if let Some(var) = env.env_domain(name) {
            tracing::warn!(
                "domain '{name}' from {} shadows the config file entry of the same name",
                var.var
            );
        }
    }
}

/// The display names a Reflection backup shows, read from the accounts.
struct AccountNames(Arc<crate::rest::AuthStore>);

#[async_trait::async_trait]
impl crate::engine::DisplayNames for AccountNames {
    async fn display(&self, logins: &[String]) -> HashMap<String, String> {
        match self
            .0
            .display_names(logins.iter().map(String::as_str))
            .await
        {
            Ok(names) => names,
            // The backup goes out all the same, and a login never stands in
            // for a name.
            Err(e) => {
                tracing::warn!(
                    "reflection backup: the display names cannot be read, so its editors are named Someone: {e:#}"
                );
                HashMap::new()
            }
        }
    }
}

/// Let the backups of `engine` ask `auth` for display names. The first store
/// stays, as with the domain access.
fn install_display_names(engine: &Engine, auth: &Arc<crate::rest::AuthStore>) {
    engine.set_display_names(Arc::new(AccountNames(auth.clone())));
}

/// Count the people over `auth` when `count` says so. Without it nobody is
/// counted, and only the rows that are too old go, once and in the
/// background, so switching the option off keeps nothing for good.
fn start_usage(
    engine: &Engine,
    auth: &Arc<crate::rest::AuthStore>,
    count: bool,
    shutdown: watch::Receiver<bool>,
) {
    if count {
        engine.set_usage(Usage::start(auth.clone(), shutdown));
    } else {
        tokio::spawn(forget_old_uses(auth.clone()));
    }
}

/// Wait until what people did before the stop is counted, so it is among the
/// last metrics. It takes 2 seconds at most, also when the database hangs.
async fn last_people_counted(engine: &Engine) {
    if let Some(usage) = engine.usage() {
        usage.finished().await;
    }
}

/// Open the accounts store the daemon keeps for domain access and the HTTP
/// surface: in the owned Postgres database with the owner's connection
/// settings, else the accounts file as [`crate::client::install_domain_access`]
/// opens it.
///
/// On Postgres the accounts live in the database and nowhere else, so a
/// store that does not open fails the start: the HTTP surface must never
/// fall back to an accounts file on this machine. The file path keeps its
/// behaviour (domain access fails closed and the start goes on).
async fn open_domain_access(
    engine: &Arc<Engine>,
    cfg: &GlobalConfig,
    pg: Option<&crate::standby::PgStart>,
) -> anyhow::Result<Option<Arc<crate::rest::AuthStore>>> {
    #[cfg(feature = "postgres")]
    if let Some(pg) = pg {
        crate::client::start_github_access(engine);
        let auth = pg.open_accounts(cfg).await.map_err(|e| {
            anyhow::anyhow!(
                "could not open the accounts in the database {} ({e:#}); on Postgres the accounts live in the database, so this instance does not start without them",
                pg.database()
            )
        })?;
        return Ok(crate::client::install_opened_domain_access(
            engine,
            Ok(auth),
        ));
    }
    #[cfg(not(feature = "postgres"))]
    let _ = (cfg, pg);
    Ok(crate::client::install_domain_access(engine).await)
}

/// What a departure keeps back for the steps after the sign-in settle (on
/// Postgres the release of the database, then the removal and the exit),
/// and so the least the watchdog never sees spent. The release is two short
/// statements on the open lock connection, well inside it.
const SETTLE_MARGIN: Duration = Duration::from_secs(2);

/// How long a departure that began `elapsed` ago, with `deadline` in all,
/// waits for a sign-in refresh: what is left of the deadline minus
/// [`SETTLE_MARGIN`], and never more than half the deadline, so the wait can
/// never be what the watchdog ends.
fn settle_budget(deadline: Duration, elapsed: Duration) -> Duration {
    deadline
        .saturating_sub(elapsed)
        .saturating_sub(SETTLE_MARGIN)
        .min(deadline / 2)
}

/// How long a stopping daemon has from the moment it decides to stop to the
/// moment its process is gone. Each shutdown step normally takes milliseconds;
/// a step still running at the deadline is abandoned by `Departure`'s
/// watchdog, which names it in the log and exits anyway. The deadline is the
/// longest a stuck daemon keeps its ownership: the record, the socket and the
/// service lock stay until `Departure` removes them, so a successor arriving
/// in the meantime meets a held service lock rather than a held index, and
/// once ownership goes the exit follows at once.
pub const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(10);

/// The end of a process that owns the index: a daemon's shutdown, or the
/// embedded MCP stack's once its client has gone.
///
/// It exists because such a process must never outlive its ownership record.
/// On 2026-09-23 a displaced daemon dropped its [`crate::instance::Ownership`]
/// (record, socket and lock file gone) and then returned from `run_serve`, so
/// the tokio runtime was dropped next, and a runtime's drop waits for every
/// `spawn_blocking` task. One of those was a model download that ran for
/// minutes, and the whole time the process kept `index.db` locked: every
/// successor took ownership, found the index held and quit. The index lock
/// cannot be let go of from inside the process either, since turso releases
/// its file lock only when every handle to the database in the process is
/// gone, and the engine is shared with tasks that may be the very thing that
/// is stuck.
///
/// So the process leaves instead: [`Departure::finish`] removes the record,
/// the socket and the lock file and calls `std::process::exit`, and the kernel
/// drops the index lock and the service lock together. No runtime drop runs,
/// so no blocking task is waited for. A plain `std::thread` watchdog, which a
/// stuck runtime cannot starve, does the same after [`SHUTDOWN_DEADLINE`] when
/// a step never finishes, and names that step in the log.
pub(crate) struct Departure {
    /// When the departure began, and how long the watchdog gives it.
    began: Instant,
    deadline: Duration,
    /// The step in progress, for the watchdog's line.
    step: Arc<std::sync::Mutex<&'static str>>,
    /// The ownership, shared with the watchdog so whichever of the two ends
    /// the process removes the files first. The lock is held from the removal
    /// to the exit, which keeps the two from ending the process at once.
    ownership: Arc<std::sync::Mutex<Option<crate::instance::Ownership>>>,
}

impl Departure {
    /// Start the departure: take over `ownership` and arm the watchdog, which
    /// ends the process `deadline` from now unless [`Departure::finish`] does
    /// so first.
    pub(crate) fn begin(ownership: crate::instance::Ownership, deadline: Duration) -> Departure {
        Departure::begin_held(Arc::new(std::sync::Mutex::new(Some(ownership))), deadline)
    }

    /// [`Departure::begin`] for an ownership already kept in a shared slot.
    pub(crate) fn begin_held(ownership: HeldOwnership, deadline: Duration) -> Departure {
        let departure = Departure {
            began: Instant::now(),
            deadline,
            step: Arc::new(std::sync::Mutex::new("starting")),
            ownership,
        };
        let step = departure.step.clone();
        let ownership = departure.ownership.clone();
        let watchdog = std::thread::Builder::new()
            .name("shutdown-watchdog".into())
            .spawn(move || {
                std::thread::sleep(deadline);
                let stuck = *step
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                tracing::warn!(
                    "shutdown did not finish in {}s (stuck in {stuck}); exiting now",
                    deadline.as_secs()
                );
                let mut slot = ownership
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                drop(slot.take());
                exit_now();
            });
        if let Err(err) = watchdog {
            // Not fatal: the steps still run and the process still exits at
            // the end, it is only the bound on a stuck step that is missing.
            tracing::warn!("could not start the shutdown watchdog ({err}); stopping without one");
        }
        departure
    }

    /// Log the step that starts now and remember it for the watchdog, so a
    /// shutdown that stalls says where.
    pub(crate) fn step(&self, name: &'static str) {
        tracing::info!("shutdown: {name}");
        *self
            .step
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = name;
    }

    /// Wait for every sign-in refresh this process started, with what is
    /// left of the deadline ([`settle_budget`]), so a token pair a server
    /// rotated is saved before the exit. Called after the store is held, so
    /// a refresh that never ends costs this wait and never the store step.
    pub(crate) async fn settle_sign_ins(&self) {
        self.step("saving a refreshed sign-in");
        let budget = settle_budget(self.deadline, self.began.elapsed());
        crystalline_remote::settle_refreshes(budget).await;
    }

    /// Remove the record, the socket and the lock file, print `farewell` to
    /// stderr when there is one, and exit with status 0.
    pub(crate) fn finish(self, farewell: Option<&str>) -> ! {
        self.finish_with(farewell, 0)
    }

    /// [`Departure::finish`] with the exit status `code`.
    pub(crate) fn finish_with(self, farewell: Option<&str>, code: i32) -> ! {
        // Before the ownership goes: a successor reads what this writes. For
        // the daemon the second time, which does nothing.
        crystalline_index::onnx::leave_card();
        self.step("removing the record, the socket and the lock file");
        let mut slot = self
            .ownership
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(slot.take());
        if let Some(line) = farewell {
            crate::logging::console_line(line);
        }
        // A window procedure holding WM_ENDSESSION may now let Windows end
        // the session: nothing of the index is in use any more.
        crate::session_end::notify_stopped();
        exit_with(code);
    }
}

/// The shutdown reason of a foreground serve whose HTTP endpoint did not
/// come up.
const HTTP_DID_NOT_COME_UP: &str = "the HTTP endpoint did not come up";

/// What the `ready` line says for `http` when a `--daemon` run's endpoint
/// did not come up.
const HTTP_FAILED: &str = "failed";

/// The line for an HTTP address that could not be bound: the address, why,
/// what happens next and the two ways to turn the endpoint off, the flag one
/// first (a `--http` address beats both `service.http` spellings). A
/// foreground serve (`stops`) has no other way in and ends; a `--daemon`
/// run keeps its socket. The browser smoke script greps for its opening
/// words.
pub(crate) fn http_bind_failure(addr: &str, err: &std::io::Error, stops: bool) -> String {
    let next = if stops {
        "this serve stops, because HTTP is its only way in"
    } else {
        "MCP over the socket is unaffected"
    };
    format!(
        "HTTP endpoint failed on {addr} ({err}); {next} - free the port, bind another address, or turn the endpoint off (serve --http off, or service.http=false when no flag is given)"
    )
}

/// What the one `ready` line after a start says about this instance, read
/// from the effective values rather than the raw configuration.
#[derive(Debug, Clone, PartialEq)]
struct ReadyFacts {
    pid: u32,
    /// `turso` or `postgres`.
    backend: &'static str,
    /// The embedding provider and model, as `provider:model`.
    embedding: String,
    /// The sign-in modes in effect (`mcp`, `oauth`, `oidc`), comma
    /// separated, or `none`.
    auth: String,
    /// `app`, `token` or `off`.
    github: &'static str,
    read_only: bool,
    /// The HTTP address, or `off`.
    http: String,
    domains: usize,
    elapsed: Duration,
}

/// The facts of the `ready` line. `mcp` is the engine's effective `auth.mcp`
/// (what the MCP door enforces, derived from the bound address when unset),
/// which `auth.oauth` follows, and `github_app` whether a GitHub App is
/// configured.
fn ready_facts(
    config: &GlobalConfig,
    mcp: &McpAuth,
    github_app: bool,
    read_only: bool,
    http: Option<&str>,
    pid: u32,
    elapsed: Duration,
) -> ReadyFacts {
    let backend = match config.database().backend {
        crystalline_core::config::DatabaseBackend::Turso => "turso",
        crystalline_core::config::DatabaseBackend::Postgres => "postgres",
    };
    let provider = config
        .embeddings
        .as_ref()
        .map(|e| e.provider.trim())
        .filter(|p| !p.is_empty())
        .unwrap_or("local");
    let model = crystalline_index::embed::configured_model_id(config.embeddings.as_ref());
    let modes: Vec<&str> = [
        (mcp.on, "mcp"),
        (mcp.oauth(config), "oauth"),
        (config.auth_oidc().is_some(), "oidc"),
    ]
    .into_iter()
    .filter_map(|(on, mode)| on.then_some(mode))
    .collect();
    let github = if !config.github_enabled() {
        "off"
    } else if github_app {
        "app"
    } else {
        "token"
    };
    ReadyFacts {
        pid,
        backend,
        embedding: format!("{provider}:{model}"),
        auth: if modes.is_empty() {
            "none".to_string()
        } else {
            modes.join(",")
        },
        github,
        read_only,
        http: http.unwrap_or("off").to_string(),
        domains: config.domains.len(),
        elapsed,
    }
}

/// The one INFO `ready` line after a start, on the foreground and the
/// `--daemon` path alike.
fn log_ready(facts: &ReadyFacts, workers: usize) {
    tracing::info!(
        target: "crystalline_service::daemon",
        version = env!("CARGO_PKG_VERSION"),
        pid = facts.pid,
        backend = facts.backend,
        embedding = facts.embedding.as_str(),
        auth = facts.auth.as_str(),
        github = facts.github,
        read_only = facts.read_only,
        http = facts.http.as_str(),
        domains = facts.domains,
        workers = workers,
        elapsed = ?facts.elapsed,
        "ready"
    );
}

/// Exit status of a process that lost its fence on durable state (Postgres
/// ownership): distinct from [`crate::EXIT_LOCK_HELD`] (3), which systemd's
/// `RestartPreventExitStatus=3` keeps from restarting, so a fenced process is
/// restarted and rejoins as a standby. Also distinct from 0, 1 and 2.
pub const EXIT_FENCED: i32 = 4;

/// Flush what this process has written and exit with status 0. Both streams,
/// because `std::process::exit` runs no destructors and a line still sitting
/// in a buffer would be lost; stderr is unbuffered in std today, and flushing
/// it costs nothing if that ever changes.
fn exit_now() -> ! {
    exit_with(0)
}

/// [`exit_now`] with a chosen status.
pub(crate) fn exit_with(code: i32) -> ! {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    std::process::exit(code)
}

/// Whether this process owns the durable state (`Active`) or waits for it
/// (`Standby`). Reported in `/health` as `role`.
#[cfg_attr(
    not(feature = "postgres"),
    allow(dead_code, reason = "only the postgres standby sets it")
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Active,
    Standby,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Role::Active => "active",
            Role::Standby => "standby",
        }
    }
}

/// The process-wide role, read by `/health`. A watch so a standby loop can
/// subscribe to changes.
static ROLE: std::sync::LazyLock<watch::Sender<Role>> =
    std::sync::LazyLock::new(|| watch::channel(Role::Active).0);

/// True once the full router is installed; `/ready` answers 200 only then.
static READY: AtomicBool = AtomicBool::new(false);

#[cfg_attr(
    not(feature = "postgres"),
    allow(dead_code, reason = "only the postgres standby sets it")
)]
pub(crate) fn set_role(role: Role) {
    ROLE.send_replace(role);
}

pub(crate) fn current_role() -> Role {
    *ROLE.borrow()
}

/// A receiver of the process-wide role, for a wait that ends when this
/// instance turns standby.
#[cfg_attr(
    not(feature = "postgres"),
    allow(dead_code, reason = "only the postgres standby waits on it")
)]
pub(crate) fn role_watch() -> watch::Receiver<Role> {
    ROLE.subscribe()
}

/// Held by every test that changes the process-wide role or readiness, so
/// two of them never interleave under a test runner that shares one process
/// between tests.
#[cfg(test)]
pub(crate) static PROCESS_STATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The tracing target of the start's order marks ([`start_step`]).
pub(crate) const START_TARGET: &str = "crystalline::start";

/// Mark a step of the start at debug level under [`START_TARGET`], so a test
/// can read the order of the store open and the record's publish with
/// `RUST_LOG=crystalline::start=debug` and nothing else changes.
pub(crate) fn start_step(step: &str) {
    tracing::debug!(target: START_TARGET, "start: {step}");
}

pub(crate) fn set_ready(ready: bool) {
    READY.store(ready, Ordering::SeqCst);
}

/// The stop signals of a daemon (SIGTERM, SIGINT, a gone test parent), one
/// future for the life of the process; see `run_serve`.
pub(crate) type StopFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + Send>>;

/// A daemon's [`crate::instance::Ownership`] in a slot that whoever ends the
/// process empties: the shutdown, its watchdog or a stop during the start.
pub(crate) type HeldOwnership = Arc<std::sync::Mutex<Option<crate::instance::Ownership>>>;

/// Run `f` on the ownership in `held`, or fail when a stop already took it.
fn owned<T>(
    held: &HeldOwnership,
    f: impl FnOnce(&crate::instance::Ownership) -> T,
) -> anyhow::Result<T> {
    let slot = held
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match slot.as_ref() {
        Some(ownership) => Ok(f(ownership)),
        None => anyhow::bail!("this instance is stopping"),
    }
}

/// A swappable router: the listener binds once and the router behind it can
/// be replaced without rebinding. Each request clones the current router.
#[derive(Clone)]
pub(crate) struct HttpSlot {
    router: Arc<std::sync::RwLock<axum::Router>>,
    /// Set once the server of this slot has stopped.
    stopped: Arc<AtomicBool>,
}

impl HttpSlot {
    pub(crate) fn new(router: axum::Router) -> Self {
        Self {
            router: Arc::new(std::sync::RwLock::new(router)),
            stopped: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn swap(&self, router: axum::Router) {
        *self
            .router
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = router;
    }

    /// Whether the server of this slot still serves: false once
    /// [`serve_http_slot`] returned.
    pub(crate) fn is_serving(&self) -> bool {
        !self.stopped.load(Ordering::SeqCst)
    }
}

impl tower_service::Service<axum::extract::Request> for HttpSlot {
    type Response = axum::response::Response;
    type Error = std::convert::Infallible;
    type Future = <axum::Router as tower_service::Service<axum::extract::Request>>::Future;

    fn poll_ready(
        &mut self,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        let mut router = self
            .router
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        tower_service::Service::call(&mut router, request)
    }
}

/// Accept connections until shutdown, dispatching each by its handshake line.
async fn accept_loop(listener: interprocess::local_socket::tokio::Listener, shared: Arc<Shared>) {
    use interprocess::local_socket::traits::tokio::Listener as _;
    let mut shutdown = shared.watch();
    loop {
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok(stream) => {
                        let shared = shared.clone();
                        tokio::spawn(async move { handle_conn(stream, shared).await; });
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
        }
    }
}

/// The harness gate a bridge's `mcp` handshake options carry, with the
/// `unattended` mark beside it. `skills=off` is the verified gate on files
/// and wins if a conditional token ever arrives beside it; `routing=minimal`
/// is the verified gate on MCP; `routing=conditional` is a hook that is
/// installed but unverified; none of them (a bare `mcp` from an older
/// bridge, or an option this binary does not know) is the default gate,
/// which serves everything.
///
/// The delivery comes from `delivery=mcp|files`; a value this binary does
/// not know reads as no token. Without the token `skills=off` means files
/// (what an older bridge meant) and `routing=minimal` means MCP, so the
/// surface stays served. `skills-mcp=off` sets the override flag.
fn harness_gate_from_options(options: &[&str]) -> crate::instance::HarnessGate {
    use crate::instance::{
        DELIVERY_OPTION, HarnessGate, ROUTING_CONDITIONAL_OPTION, ROUTING_MINIMAL_OPTION,
        SKILLS_MCP_OFF_OPTION, SKILLS_OFF_OPTION, UNATTENDED_OPTION,
    };
    use crystalline_core::SkillDelivery;
    let unattended = options.contains(&UNATTENDED_OPTION);
    let run_domain = options
        .iter()
        .find_map(|o| o.strip_prefix(crate::instance::RUN_DOMAIN_OPTION))
        .filter(|d| !d.is_empty())
        .map(str::to_string);
    // A word that is no loop binds nothing: the loop only ever narrows.
    let run_loop = options
        .iter()
        .find_map(|o| o.strip_prefix(crate::instance::RUN_LOOP_OPTION))
        .and_then(|lp| lp.parse().ok());
    let skills_off = options.contains(&SKILLS_OFF_OPTION);
    let minimal = options.contains(&ROUTING_MINIMAL_OPTION);
    let skill_delivery = options
        .iter()
        .find_map(|o| o.strip_prefix(DELIVERY_OPTION))
        .and_then(|d| match d {
            "mcp" => Some(SkillDelivery::Mcp),
            "files" => Some(SkillDelivery::Files),
            _ => None,
        })
        .or(if skills_off {
            Some(SkillDelivery::Files)
        } else if minimal {
            Some(SkillDelivery::Mcp)
        } else {
            None
        });
    let (hook_installed, onboarding_verified) = if skills_off || minimal {
        (true, true)
    } else if options.contains(&ROUTING_CONDITIONAL_OPTION) {
        (true, false)
    } else {
        (false, false)
    };
    HarnessGate {
        hook_installed,
        onboarding_verified,
        unattended,
        run_domain,
        run_loop,
        skill_delivery,
        skills_mcp_off: options.contains(&SKILLS_MCP_OFF_OPTION),
    }
}

/// Dispatch one accepted connection by its `mcp` or `ctl` handshake.
async fn handle_conn(mut stream: IpcStream, shared: Arc<Shared>) {
    let line = match read_mode_line(&mut stream).await {
        Ok(m) => m,
        Err(_) => return,
    };
    // The first token is the mode, the rest are options. A bridge older than
    // the extended line sends a bare `mcp`, which parses to the same mode and
    // no options, so both shapes are served.
    let (mode, options) = crate::instance::split_mode_line(&line);
    match mode {
        "mcp" => serve_mcp_conn(stream, &options, shared).await,
        "ctl" => {
            // ctl connections are transient operator requests, not agent
            // sessions, so they are deliberately not counted in `sessions`.
            serve_ctl(stream, shared.clone()).await;
        }
        other => {
            tracing::debug!("unknown handshake '{other}'");
        }
    }
}

/// Serve one `mcp` session on a connection whose handshake line carried
/// `options`.
pub(crate) async fn serve_mcp_conn(stream: IpcStream, options: &[&str], shared: Arc<Shared>) {
    let id = shared.begin_session("mcp");
    // Refresh the routing cache before this connection initializes so its
    // instructions reflect the latest virtual MANIFESTs, including edits
    // made by other instances sharing the database.
    shared.engine.refresh_routing_cache().await;
    // The bridge resolved this once at its own startup, from the
    // `--harness` argument its registration carries and this machine's
    // install receipt, and re-sends it on every reconnect. The daemon
    // never re-derives it: its own environment is whoever spawned it
    // first, and a value re-derived per accepted socket could change
    // the surface under a live client across a daemon restart.
    let gate = harness_gate_from_options(options);
    let server = McpServer::new(shared.engine.clone()).with_harness_gate(gate);
    // The line limit rmcp applies by default, named here from the one
    // constant the stdio bridge bounds its lines with, so the bridge
    // never forwards a line this end would drop (see
    // `crate::line_limit`).
    let (read, write) = tokio::io::split(stream);
    let transport = rmcp::transport::async_rw::AsyncRwTransport::new_server(read, write)
        .with_max_line_length(crate::line_limit::STDIO_LINE_LIMIT);
    match rmcp::serve_server(server, transport).await {
        Ok(running) => {
            let _ = running.waiting().await;
        }
        Err(err) => tracing::debug!("mcp session ended during init: {err}"),
    }
    shared.end_session(id);
}

/// One item on the watcher's debounce channel: a concrete filesystem path from
/// a notify event, or a rescan/overflow signal meaning events were dropped and
/// every watched domain must fall back to a full rescan this flush.
enum WatchTick {
    Path(PathBuf),
    Rescan,
}

/// How many watcher ticks may queue between debounce flushes. The notify
/// callback is synchronous and must never block a notify thread, so it pushes
/// with `try_send`; a burst larger than this sets the overflow flag instead of
/// queueing without limit (see [`drain_overflow`]), which bounds what one churn
/// storm during a slow sync can hold. Generous enough that an ordinary editor
/// save storm never reaches it.
const WATCH_TICK_CAPACITY: usize = 4096;

/// Whether a notify event of this kind may mean a domain's content changed.
///
/// Reads are not changes. On Linux, notify's inotify backend arms `IN_OPEN`
/// and reports every open of a file or folder under a watched root as
/// `Access(Open(_))`, and a close after reading as `Access(Close(Read))`. The
/// daemon's own sync walk opens `MANIFEST.md` and every subfolder, and a
/// folder path escalates its domain to a full rescan, so forwarding those
/// events fed a loop: each sync produced the events for the next one, and an
/// idle domain was walked again about three times a second. macOS fsevents
/// reports no reads, which is why the loop never showed there.
///
/// So every `Access` kind is dropped except `Close(Write)` (inotify's
/// `IN_CLOSE_WRITE`, a file that was open for writing was closed) and a close
/// whose mode the backend could not name (`Close(Any)`, `Close(Other)`), kept on
/// the safe side. `Any` and `Other` are kept too: a backend that cannot name
/// what happened may be reporting a change. A rescan notice does not go through
/// this test at all (see [`watch_callback`]).
fn is_change(kind: &notify::EventKind) -> bool {
    use notify::EventKind;
    use notify::event::{AccessKind, AccessMode};
    match kind {
        EventKind::Access(AccessKind::Close(mode)) => {
            !matches!(mode, AccessMode::Read | AccessMode::Execute)
        }
        EventKind::Access(_) => false,
        EventKind::Any
        | EventKind::Create(_)
        | EventKind::Modify(_)
        | EventKind::Remove(_)
        | EventKind::Other => true,
    }
}

/// The notify callback of [`run_watcher`]: turns each event into ticks on the
/// debounce channel. A rescan/overflow notice (an inotify `IN_Q_OVERFLOW`, an
/// fsevents rescan) means events were dropped, so which paths changed is
/// unknown: it always queues a full rescan, whatever the event's kind. An event
/// that is not a change (see [`is_change`]) queues nothing else. The callback
/// never blocks a notify thread: a tick that does not fit sets `overflow`,
/// which escalates the next flush to a full rescan (see [`drain_overflow`]).
fn watch_callback(
    tx: tokio::sync::mpsc::Sender<WatchTick>,
    overflow: Arc<AtomicBool>,
) -> impl FnMut(notify::Result<notify::Event>) + Send + 'static {
    move |res: notify::Result<notify::Event>| {
        let Ok(event) = res else { return };
        if event.need_rescan() && tx.try_send(WatchTick::Rescan).is_err() {
            overflow.store(true, Ordering::Relaxed);
        }
        if !is_change(&event.kind) {
            return;
        }
        for path in event.paths {
            if tx.try_send(WatchTick::Path(path)).is_err() {
                overflow.store(true, Ordering::Relaxed);
            }
        }
    }
}

/// Fold a set overflow flag into this flush: an overflowing burst means ticks
/// were dropped and which paths they carried is unknown, exactly the situation
/// the watcher's rescan signal already covers, so every watched domain escalates
/// to a full rescan. The flag is cleared as it is read, so one overflow escalates
/// one flush. Returns whether an escalation happened.
fn drain_overflow(
    overflow: &AtomicBool,
    dirty: &mut HashMap<String, DirtyPaths>,
    domains: &[(String, PathBuf)],
) -> bool {
    if !overflow.swap(false, Ordering::Relaxed) {
        return false;
    }
    accumulate_tick(dirty, WatchTick::Rescan, domains);
    true
}

/// The domains the watcher of this instance looks after.
#[derive(Default)]
struct Watched {
    /// Every one of them, armed or not: a full rescan walks them all.
    domains: Vec<(String, PathBuf)>,
    /// The names whose watch is live.
    armed: std::collections::HashSet<String>,
}

impl Watched {
    /// Look after `name` at `root`, and try to arm its watch.
    fn add(&mut self, watcher: &mut impl Watcher, name: &str, root: PathBuf) -> notify::Result<()> {
        let armed = watcher.watch(&root, RecursiveMode::Recursive);
        if armed.is_ok() {
            self.armed.insert(name.to_string());
        }
        self.domains.push((name.to_string(), root));
        armed
    }

    /// Whether the watch of `name` is live, at `root`.
    fn is_armed(&self, name: &str, root: &Path) -> bool {
        self.armed.contains(name) && self.domains.iter().any(|(n, r)| n == name && r == root)
    }

    fn remove(&mut self, watcher: &mut impl Watcher, name: &str) {
        if let Some(pos) = self.domains.iter().position(|(n, _)| n == name) {
            let (_, root) = self.domains.remove(pos);
            if self.armed.remove(name) {
                let _ = watcher.unwatch(&root);
            }
        }
    }
}

/// Watch every domain root, debounce bursts by ~300ms and sync the touched
/// domains, then schedule an embedding pass on the worker (falling back to an
/// inline pass only if the worker channel is unwired or its receiver already
/// dropped, which in practice only a shutdown race produces). The store's
/// on-disk stamp already matches
/// any file a mutating tool just wrote, so those files are classified
/// unchanged here.
///
/// A debounce flush accumulates dirty relative PATHS per domain (see
/// [`DirtyPaths`]), not just dirty domain names: a small batch runs a
/// path-targeted [`Engine::sync_paths`] over exactly those paths, so a one-file
/// edit in a large domain no longer walks every entry. A batch that cannot be
/// reduced to clean markdown paths - a rescan/overflow notice, a directory
/// event, an ambiguous deletion or more than [`MAX_DIRTY_PATHS`] paths -
/// escalates that domain to today's full [`Engine::sync`] rescan. That full
/// fallback, plus the startup sync and manual `crystalline sync`, cover every
/// watcher gap, so the targeted path only has to be convergent, never perfect.
///
/// `new_roots` carries domains discovered after startup (see
/// `Engine::domain_root`'s fresh-config fallback): a `domain add` while this
/// daemon is running adds a watch here without a restart, and a `domain
/// remove` drops one the same way. A domain whose folder could not be watched
/// stays in the watcher's list ([`Watched`]): a full rescan covers it, and the
/// next `Add` for it tries to arm the watch again.
///
/// Ordering invariant: a watch is always armed before the matching sync scans
/// the same root, never after. On Linux inotify reports only events registered
/// after `watch()`, so a file written into a root between its scan and its
/// watch would be lost forever. The startup roots satisfy this by arming every
/// watch below and only then firing `watches_ready` to release the initial sync
/// in `run_serve`; a root added later satisfies it by arming its watch and then
/// running one catch-up sync in the `WatchEvent::Add` arm. Sync is checksum
/// idempotent so a file caught by both the catch-up and an inotify event is
/// never processed twice.
async fn run_watcher(
    engine: Arc<Engine>,
    domains: Vec<(String, PathBuf)>,
    take_over: bool,
    mut shutdown: watch::Receiver<bool>,
    mut new_roots: tokio::sync::mpsc::UnboundedReceiver<WatchEvent>,
    watches_ready: tokio::sync::oneshot::Sender<()>,
) -> anyhow::Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<WatchTick>(WATCH_TICK_CAPACITY);
    // Set when a tick could not be queued. The callback never blocks and never
    // drops a change silently: the flag escalates the next flush to a full
    // rescan, so a full queue only costs coalescing, never a missed edit.
    let overflow = Arc::new(AtomicBool::new(false));
    // The name adoptions a flush asks for, run on their own task: at most one
    // running and one more queued however many flushes ask.
    let adoptions = Arc::new(Coalesced::default());
    let mut watcher = notify::recommended_watcher(watch_callback(tx, overflow.clone()))?;
    // Claim the host lock for each startup file domain before arming its watch:
    // an acquired domain is watched (and synced) here, a domain held by another
    // live instance is skipped and served read-from-database only. Claiming
    // before arming keeps the watch-before-scan ordering the invariant needs.
    let startup = domains;
    let mut watched = Watched::default();
    for (name, root) in startup {
        match engine.claim_host(&name, take_over).await {
            Ok(HostClaim::Acquired { .. }) => {
                let shown = root.display().to_string();
                if let Err(err) = watched.add(&mut watcher, &name, root) {
                    tracing::warn!("could not watch domain '{name}' at {shown}: {err}");
                }
            }
            Ok(HostClaim::HeldByOther(host)) => {
                tracing::info!(
                    "domain '{name}' is hosted by {} (instance {}, last heartbeat {}); not watching, serving read-from-database only",
                    host.label,
                    host.instance_id,
                    host.heartbeat_at
                );
            }
            Err(err) => {
                tracing::warn!("could not claim host for domain '{name}': {err}; not watching");
            }
        }
    }
    // Every startup watch is now armed, so the initial sync in `run_serve` may
    // safely scan (see the ordering invariant above). A dropped receiver just
    // means the sync runs unblocked.
    let _ = watches_ready.send(());

    loop {
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            event = new_roots.recv() => {
                match event {
                    Some(WatchEvent::Add(name, root))
                        if watched.is_armed(&name, &root) =>
                    {
                        // A domain this daemon watches already and took back
                        // from another instance: its watch never stopped, but
                        // what changed on disk while another host held it was
                        // not walked here, so one catch-up sync walks it now.
                        if let Err(err) = engine.sync(Some(name.as_str())).await {
                            tracing::warn!("catch-up sync of domain '{name}' taken back failed: {err}");
                        }
                    }
                    Some(WatchEvent::Add(name, root)) => {
                        // The name may come back with another folder: the
                        // watch of the old one goes.
                        watched.remove(&mut watcher, &name);
                        // Claim the host lock before arming, as at startup: a
                        // domain another live instance hosts is not watched
                        // here and is served read-from-database only.
                        match engine.claim_host(&name, false).await {
                            Ok(HostClaim::Acquired { .. }) => {
                                let shown = root.display().to_string();
                                if let Err(err) = watched.add(&mut watcher, &name, root) {
                                    tracing::warn!("could not watch new domain '{name}' at {shown}: {err}");
                                }
                                // Catch-up sync now that the watch is armed: it
                                // closes the window between the sync that
                                // discovered this domain and the watch going
                                // live, during which an external write would be
                                // invisible to inotify. It runs without a watch
                                // too: a domain taken back from another
                                // instance is walked in any case.
                                if let Err(err) = engine.sync(Some(name.as_str())).await {
                                    tracing::warn!("catch-up sync of new domain '{name}' failed: {err}");
                                }
                                if !engine.request_embed()
                                    && let Err(err) = engine.embed_pending().await
                                {
                                    tracing::warn!("catch-up embed of new domain '{name}' failed: {err}");
                                }
                            }
                            Ok(HostClaim::HeldByOther(host)) => {
                                tracing::info!(
                                    "new domain '{name}' is hosted by {} (instance {}); not watching, serving read-from-database only",
                                    host.label,
                                    host.instance_id
                                );
                            }
                            Err(err) => {
                                tracing::warn!("could not claim host for new domain '{name}': {err}; not watching");
                            }
                        }
                    }
                    Some(WatchEvent::Remove(name)) => {
                        watched.remove(&mut watcher, &name);
                    }
                    // The engine that owns the sending half is gone, which only
                    // happens alongside the daemon itself going away.
                    None => break,
                }
            }
            first = rx.recv() => {
                let Some(first) = first else { break };
                // Accumulate dirty relative paths per domain over the debounce
                // window, escalating a domain to a full rescan whenever a batch
                // cannot be reduced to clean markdown paths (see DirtyPaths).
                let mut dirty: HashMap<String, DirtyPaths> = HashMap::new();
                accumulate_tick(&mut dirty, first, &watched.domains);
                while let Ok(Some(tick)) =
                    tokio::time::timeout(Duration::from_millis(300), rx.recv()).await
                {
                    accumulate_tick(&mut dirty, tick, &watched.domains);
                }
                // A burst that outran the channel escalates this flush to a full
                // rescan of every watched domain, so nothing the callback could
                // not queue is lost.
                if drain_overflow(&overflow, &mut dirty, &watched.domains) {
                    tracing::warn!(
                        "watcher event queue overflowed ({WATCH_TICK_CAPACITY} ticks); falling back to a full rescan"
                    );
                }
                let touched = !dirty.is_empty();
                // A full rescan or an edit of a MANIFEST may bring a new
                // domain_name, which the adoption below lines up once every
                // pass of this flush is done.
                let names_may_move = dirty
                    .values()
                    .any(|work| work.full || work.paths.contains("MANIFEST.md"));
                for (name, work) in dirty {
                    // full: today's walk-based rescan; otherwise a targeted pass
                    // over just the dirty paths. The full fallback plus the
                    // startup and manual syncs cover any gap, so the targeted
                    // pass only has to be convergent, never perfect.
                    if work.full {
                        if let Err(err) = engine.sync(Some(&name)).await {
                            tracing::warn!("watch sync of '{name}' failed: {err}");
                        }
                    } else if !work.paths.is_empty() {
                        let paths: Vec<String> = work.paths.into_iter().collect();
                        if let Err(err) = engine.sync_paths(&name, paths).await {
                            tracing::warn!("targeted watch sync of '{name}' failed: {err}");
                        }
                    }
                }
                // Off this task: the adoption waits on `domain_admin`, which
                // a registration holds across a whole download, and file
                // watching must never wait on it. A rename it runs moves this
                // watcher's watch through the unbounded `new_roots` channel.
                if names_may_move {
                    let engine = engine.clone();
                    adoptions.request(move || {
                        let engine = engine.clone();
                        async move {
                            engine.adopt_domain_names_after("the watch sync").await;
                        }
                    });
                }
                if touched
                    && !engine.request_embed()
                    && let Err(err) = engine.embed_pending().await
                {
                    tracing::warn!("watch embed failed: {err}");
                }
            }
        }
    }
    Ok(())
}

/// Everything the HTTP endpoint needs before it can take a socket: the accounts
/// store and the router that fronts it. `allowed_hosts` carries the resolved
/// `Host` header allow-list on top of loopback (a single `*` disables the
/// guard); see [`http_config`]. `setup_token` is this process's first-run token,
/// if it drew one ([`setup_token_for`]). This opens the accounts database the
/// token question was already asked of, which is a second open of the same file
/// in the same process, sequentially: the store behind that question is closed
/// before this one is asked for.
///
/// Split from the bind and from [`run_http`] so the call site can tell three
/// different failures apart: an endpoint that never came up, an address somebody
/// else already holds, and a served endpoint that stopped. Only the middle one
/// is about a port, and only it should ever tell an operator to free one.
#[allow(clippy::too_many_arguments)]
async fn http_service(
    accounts: Option<Arc<crate::rest::AuthStore>>,
    allowed_hosts: Vec<String>,
    engine: Arc<Engine>,
    http_sessions: Arc<AtomicUsize>,
    setup_token: Option<String>,
    shutdown: watch::Receiver<bool>,
    update: crate::rest::UpdateFactsSource,
    count_usage: bool,
) -> anyhow::Result<axum::Router> {
    // The store the daemon opened at start, so the engine's resolver and the
    // HTTP surface read one handle.
    if let Some(auth) = accounts {
        return http_router_with_shutdown(
            engine,
            http_sessions,
            &allowed_hosts,
            auth,
            setup_token,
            shutdown,
            Some(update),
        );
    }
    // Only the accounts file is opened here: on Postgres the accounts open
    // with the start or the start fails, and the HTTP surface never falls
    // back to a file on this machine.
    let crystalline_core::config::AccountsLocation::File(path) =
        crate::claim::accounts_location(&engine.config())?
    else {
        anyhow::bail!(
            "the accounts in the database are not open, and on Postgres the HTTP surface never falls back to an accounts file"
        );
    };
    http_service_at(
        &path,
        allowed_hosts,
        engine,
        http_sessions,
        setup_token,
        shutdown,
        Some(update),
        count_usage,
    )
    .await
}

/// [`http_service`] over the accounts database at `auth_db`, so a test can
/// build the router `run_serve` serves, shutdown wiring included, without
/// this machine's own accounts file.
///
/// The accounts were not open before, so counting the people starts here.
#[allow(clippy::too_many_arguments)]
async fn http_service_at(
    auth_db: &std::path::Path,
    allowed_hosts: Vec<String>,
    engine: Arc<Engine>,
    http_sessions: Arc<AtomicUsize>,
    setup_token: Option<String>,
    shutdown: watch::Receiver<bool>,
    update: Option<crate::rest::UpdateFactsSource>,
    count_usage: bool,
) -> anyhow::Result<axum::Router> {
    let auth = Arc::new(crate::rest::AuthStore::open(auth_db).await?);
    start_usage(&engine, &auth, count_usage, shutdown.clone());
    http_router_with_shutdown(
        engine,
        http_sessions,
        &allowed_hosts,
        auth,
        setup_token,
        shutdown,
        update,
    )
}

/// Serve the built router on a bound listener until shutdown.
///
/// The service is built with `into_make_service_with_connect_info`, which is the
/// only thing that puts the client's socket address in each request's
/// extensions. First-run setup reads it there to decide whether the caller is on
/// this machine, and fails closed without it, so serving the plain router would
/// silently make the wizard unreachable everywhere.
async fn run_http(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let slot = HttpSlot::new(router);
    set_ready(true);
    serve_http_slot(listener, slot, shutdown).await
}

/// Serve whatever router `slot` holds on a bound listener until shutdown, the
/// way [`run_http`] describes. `/ready` answers 503 again once it returns.
pub(crate) async fn serve_http_slot(
    listener: tokio::net::TcpListener,
    slot: HttpSlot,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    // The slot sits behind a fallback service so the connect info the make
    // service puts in the request extensions reaches the router it holds.
    let stopped = slot.stopped.clone();
    let outer = axum::Router::new().fallback_service(slot);
    let served = axum::serve(
        listener,
        outer.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move { wait_true(&mut shutdown).await })
    .await;
    stopped.store(true, Ordering::SeqCst);
    set_ready(false);
    served?;
    Ok(())
}

/// The first-run setup token for a resolved bind address: `Some` 32 lower-case
/// hex characters when this serve process is one a first admin can still be
/// created through from another machine, `None` otherwise.
///
/// Two questions, both of which have to say yes.
///
/// **Can anybody else reach this bind?** A loopback bind needs no token at
/// all, the setup handler authorizing a loopback peer directly, so generating
/// one there would be a secret with nothing to protect and one more to print.
/// Any other bind is reachable by somebody else, and the token is what stands
/// between them and the first admin account. The host half is read out of
/// `host:port` (brackets stripped for an IPv6 literal). An address that is not
/// an IP literal is loopback only when it is literally `localhost`: a name this
/// daemon cannot resolve to a loopback interface is treated as reachable,
/// because a token nobody needs is harmless (a local peer is never asked for
/// one) while a missing token on a reachable bind locks the wizard shut. This
/// question is asked first, so a loopback bind never opens `accounts` at all.
///
/// **Is there still a first admin to create?** `POST /auth/setup` opens with
/// `user_count() > 0 -> 410 Gone` and keeps answering that forever, so on an
/// instance that already has an account the token unlocks nothing: minting one
/// per restart only writes a fresh secret into the log under a line promising a
/// wizard that is closed. `accounts` is the accounts database this instance
/// serves from (`None` when this machine has no state directory to resolve one
/// in, which the HTTP endpoint reports in its own words when it fails to build
/// moments later), and the count comes from the same
/// [`user_count`](crate::rest::AuthStore::user_count) the route itself reads,
/// so the two cannot disagree about what they saw.
///
/// This is an optimisation of what gets printed and never an authorization
/// gate. Withholding a token can only ever make setup harder (a non-local
/// caller without one is refused), and a lost race - an account created between
/// this question and the first `POST` - is still decided by the route's own
/// single-statement claim on the first-account slot.
///
/// A database that cannot be read answers "no account yet", so the token is
/// minted and printed. A first run is exactly the state where the file does not
/// exist yet, and [`AuthStore::open`](crate::rest::AuthStore::open) creates it
/// rather than failing, so the error case left over is a genuinely broken
/// file, and a token printed where it cannot be spent is noise while a token
/// withheld on a real first run locks a remote operator out of the only wizard
/// there is.
///
/// 32 hex characters is 128 bits from the same OS CSPRNG the session tokens
/// are drawn from - a one-shot secret a human retypes off a terminal, not a
/// stored credential.
///
/// A token the operator set ([`configured_setup_token`]) is handed out under
/// the same two conditions in place of a minted one.
async fn setup_token_for(
    addr: &str,
    accounts: Option<&Path>,
    configured: Option<SetupToken>,
) -> Option<SetupToken> {
    if bind_is_loopback(addr) {
        return None;
    }
    setup_token_unless(an_account_already_exists(accounts).await, configured)
}

/// [`setup_token_for`] asked of an accounts store already open: the
/// database's on Postgres.
async fn setup_token_in(
    addr: &str,
    store: &crate::rest::AuthStore,
    configured: Option<SetupToken>,
) -> Option<SetupToken> {
    if bind_is_loopback(addr) {
        return None;
    }
    setup_token_unless(
        has_an_account(store, "the accounts in the database").await,
        configured,
    )
}

/// The setup token for a non-loopback bind: none when an account exists,
/// else the one the operator set, else a fresh one.
fn setup_token_unless(account_exists: bool, configured: Option<SetupToken>) -> Option<SetupToken> {
    if account_exists {
        return None;
    }
    if let Some(configured) = configured {
        return Some(configured);
    }
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the OS CSPRNG is available");
    Some(SetupToken::Minted(crystalline_index::hex_lower(&bytes)))
}

/// The variable an operator sets the first-run setup token with, plain or as
/// `CRYSTALLINE_SETUP_TOKEN_FILE` for a Docker secret.
const SETUP_TOKEN_ENV: &str = "CRYSTALLINE_SETUP_TOKEN";

/// The shortest setup token an operator may set: the 128 bits a minted one
/// carries, written as hex.
const MIN_SETUP_TOKEN_CHARS: usize = 32;

/// A first-run setup token: one this process minted, which it prints once,
/// or one the operator set, which it never prints or logs.
#[derive(Clone, PartialEq, Eq)]
enum SetupToken {
    Minted(String),
    Configured { value: String, var: String },
}

/// Never prints the value, whichever kind it is.
impl std::fmt::Debug for SetupToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetupToken::Minted(_) => f.write_str("SetupToken::Minted(<redacted>)"),
            SetupToken::Configured { var, .. } => {
                write!(f, "SetupToken::Configured({var}, <redacted>)")
            }
        }
    }
}

impl SetupToken {
    /// What the setup route compares against.
    fn value(&self) -> &str {
        match self {
            SetupToken::Minted(value) | SetupToken::Configured { value, .. } => value,
        }
    }

    /// The value to print at startup: a minted token only.
    fn shown(&self) -> Option<&str> {
        match self {
            SetupToken::Minted(value) => Some(value),
            SetupToken::Configured { .. } => None,
        }
    }

    /// The variable a configured token came from.
    fn var(&self) -> &str {
        match self {
            SetupToken::Minted(_) => "",
            SetupToken::Configured { var, .. } => var,
        }
    }
}

/// The setup token the operator set with [`SETUP_TOKEN_ENV`] or its file
/// form, read with the shared secret rules. `Ok(None)` when neither is set.
/// A token under [`MIN_SETUP_TOKEN_CHARS`] characters is refused naming the
/// variable and the minimum, never the value; so is one of only whitespace,
/// which would pass the floor and then never match a request.
fn configured_setup_token(
    var: impl Fn(&str) -> Option<String>,
    read: impl Fn(&Path) -> std::io::Result<String>,
) -> Result<Option<SetupToken>, String> {
    let Some(source) = crystalline_core::secret_env::secret_source(SETUP_TOKEN_ENV, &var)? else {
        return Ok(None);
    };
    let var = source.var().to_string();
    let value = source.resolve(&read)?;
    if value.trim().is_empty() {
        return Err(format!("{var} is empty; set a real token"));
    }
    if value.chars().count() < MIN_SETUP_TOKEN_CHARS {
        return Err(format!(
            "{var} is shorter than {MIN_SETUP_TOKEN_CHARS} characters; set one with at least {MIN_SETUP_TOKEN_CHARS}"
        ));
    }
    Ok(Some(SetupToken::Configured { value, var }))
}

/// The line a serve process says when the operator set the setup token: the
/// address and the variable, never the value. Built here, like
/// [`setup_token_lines`], so no output call spells the secret.
fn configured_setup_line(at: &str, var: &str) -> String {
    format!("first-run setup (create the first admin at {at}) takes the setup token from {var}")
}

/// Whether this instance already has an account, asked of the accounts database
/// at `accounts` - the same file the HTTP endpoint opens for every request that
/// carries an identity.
///
/// Answers `false` for everything it cannot answer properly: no path at all, a
/// database that will not open, a count that will not run. That direction is
/// deliberate and is the reason this returns a `bool` rather than a `Result`:
/// the caller is deciding what to print, not who may pass, and failing towards
/// printing keeps a genuine first run reachable. The one case that is not a
/// failure at all is the common one - a database that does not exist yet is
/// created empty by `open`, counts zero, and mints.
///
/// The store opened here is dropped before this returns, so the handle the HTTP
/// endpoint opens on the same file a moment later is the only one left.
async fn an_account_already_exists(accounts: Option<&Path>) -> bool {
    let Some(path) = accounts else {
        return false;
    };
    match crate::rest::AuthStore::open(path).await {
        Ok(store) => {
            has_an_account(
                &store,
                &format!("the accounts database at {}", path.display()),
            )
            .await
        }
        Err(err) => {
            tracing::warn!(
                "the accounts database at {} could not be read ({err:#}); starting up as if this instance had no account yet",
                path.display()
            );
            false
        }
    }
}

/// Whether `store` holds an account, `false` when the count fails (said in
/// the log naming `what`), for the reason [`an_account_already_exists`]
/// gives.
async fn has_an_account(store: &crate::rest::AuthStore, what: &str) -> bool {
    match store.user_count().await {
        Ok(count) => count > 0,
        Err(err) => {
            tracing::warn!(
                "{what} could not be read ({err:#}); starting up as if this instance had no account yet"
            );
            false
        }
    }
}

/// The two lines a serve process says about its setup token, in the order it
/// says them. Built here rather than inlined so the exact wording is testable
/// and so the foreground banner and the daemon log cannot drift apart.
///
/// `at` is the full address, already resolved by [`setup_address`]: that line
/// is read by a person on another machine, so the bind as given is right for
/// it and the loopback rewrite is not.
///
/// Both sentences are said only where [`setup_token_for`] handed a token out,
/// which is a reachable bind on an instance with no account yet - so the first
/// line's offer of a first admin is one the reader can still take up, and the
/// second's "a restart mints a new one" is the truth for as long as that stays
/// the case. Creating the admin is what ends both, and by then there is nothing
/// left to mint a token for.
fn setup_token_lines(at: &str, token: &str) -> [String; 2] {
    [
        format!("first-run setup token (create the first admin at {at}): {token}"),
        "this token is not shown again; a restart mints a new one".to_string(),
    ]
}

/// The MCP streamable-HTTP service, which is what every request the rest of
/// the router does not claim is answered by.
type McpService = rmcp::transport::streamable_http_server::tower::StreamableHttpService<
    McpServer,
    CountingSessions<rmcp::transport::streamable_http_server::session::local::LocalSessionManager>,
>;

/// That transport with the identity gate in front of it, which is what every
/// mount site actually mounts. With `auth.mcp` off the gate is a pass-through,
/// so the type is the same either way and the router has one shape to reason
/// about; see [`crate::mcp_gate`].
type GatedMcpService = crate::mcp_gate::McpGate<McpService>;

/// A session manager that counts the sessions it creates, wrapping the real
/// one and delegating everything else untouched.
///
/// # Why the count cannot live in the service factory
///
/// It used to. `StreamableHttpService` calls that factory through
/// `get_service()`, and rmcp 3.1.2 calls `get_service()` at five sites
/// (`transport/streamable_http_server/tower.rs:1280`, `:1426`, `:1822`,
/// `:1855`, `:1948`) of which exactly one - `:1855`, immediately before
/// `session_manager.create_session()` - is a session:
///
/// | site | what it is |
/// |---|---|
/// | `:1280` | `tool_schema()`, the SEP-2243 header-validation cache, one construction per distinct tool name |
/// | `:1426` | the external session-store restore replay, unreachable here (we configure no `session_store`) |
/// | `:1822` | the stateless `server/discover` branch |
/// | `:1855` | **legacy session creation** |
/// | `:1948` | **every** stateless POST |
///
/// So a counter incremented in the factory was reporting session creations plus
/// stateless requests plus schema-cache misses under the name `http_sessions`.
/// Two of the four non-session sites are reachable on the tree as it stands,
/// which is why this is a fix rather than a note for later: a modern-shaped
/// sessionless POST at an advertised revision is served today, and
/// `validate_standard_headers` arms on the **client's** `MCP-Protocol-Version`
/// header rather than on our advertised set (`tower.rs:678-684`), so a
/// `tools/call` naming 2026-07-28 reaches the schema cache whatever we
/// advertise - it did so while that call was still being refused, and it does
/// so now that the call is served.
/// `tests/mcp/http_stream.rs::http_sessions_counts_sessions_rather_than_service_constructions`
/// is the guard.
///
/// # What the number means
///
/// A session, in this transport, is the legacy `Mcp-Session-Id` lifecycle. From
/// 2026-07-28 there are none: modern peers route statelessly by design, and
/// that revision is advertised, so this counter reports only the legacy clients
/// still connecting. That is the honest reading of the name it already has, and
/// on a modern-only fleet the number stops growing. A figure covering modern
/// traffic would be a different metric, not a repair of this one.
///
/// # Why it also releases session claims and draft joins
///
/// This is the one seam rmcp calls on *every* end of a session:
/// `close_session` runs from the DELETE handler (rmcp 3.17.1 `tower.rs:2764`)
/// and from `spawn_session_worker` (`tower.rs:1912` and `:1920`), which is
/// where a session ended by the 300 second idle keep-alive or by a worker
/// error lands. Since 3.14.0 that worker path calls it as soon as the
/// session's input ends, before the serve loop has waited for running
/// handlers, so on every path a tool call of the session may still be running
/// when this runs.
/// The identity gate's claim map has to be released on all three or it grows one
/// permanent entry per connection that ever went idle, so the map is threaded
/// through here rather than released only where the gate can see it - see
/// [`crate::mcp_gate::SessionOwners`].
///
/// The draft joins that session opened ride along for the same reason. A join
/// is keyed by its holder, and a legacy session IS one
/// ([`crate::join::Holder::McpSession`]), so "the session ended" has to be able
/// to end it. The service object's own drop ends it on the path where that drop
/// happens, which is a client `DELETE`; an idle keep-alive or a worker error
/// gives no such guarantee. The registry's own window
/// ([`crate::join::IDLE_JOIN_LIMIT`]) is the floor under all of it, but half an
/// hour of an author's draft holding a guest who cannot come back is a floor
/// rather than an answer. Threading the registry through here makes one rule of
/// the three endings, and makes each of them immediate.
///
/// A join a still-running call opens AFTER this close is not ended here: it
/// is remembered on the session's server object, whose last clone goes away
/// when that call finishes, and `SessionJoins`' drop ends it then
/// (`tests/mcp/mcp_modern_era.rs`,
/// `a_tool_call_running_when_its_session_closes_leaves_no_draft_join`).
pub(crate) struct CountingSessions<M> {
    inner: M,
    created: Arc<AtomicUsize>,
    sessions: Arc<crate::mcp_gate::SessionOwners>,
    joins: Arc<crate::join::Joins>,
}

impl<M> CountingSessions<M> {
    fn new(
        inner: M,
        created: Arc<AtomicUsize>,
        sessions: Arc<crate::mcp_gate::SessionOwners>,
        joins: Arc<crate::join::Joins>,
    ) -> CountingSessions<M> {
        CountingSessions {
            inner,
            created,
            sessions,
            joins,
        }
    }
}

impl<M: rmcp::transport::streamable_http_server::session::SessionManager>
    rmcp::transport::streamable_http_server::session::SessionManager for CountingSessions<M>
{
    type Error = M::Error;
    type Transport = M::Transport;

    async fn create_session(&self) -> Result<(SessionId, Self::Transport), Self::Error> {
        let created = self.inner.create_session().await?;
        self.created.fetch_add(1, Ordering::Relaxed);
        Ok(created)
    }

    fn initialize_session(
        &self,
        id: &SessionId,
        message: rmcp::model::ClientJsonRpcMessage,
    ) -> impl Future<Output = Result<rmcp::model::ServerJsonRpcMessage, Self::Error>> + Send {
        self.inner.initialize_session(id, message)
    }

    fn has_session(
        &self,
        id: &SessionId,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        self.inner.has_session(id)
    }

    /// Passed on like the rest, and easy to miss: the trait has a default, and
    /// it says no error is a closed session (rmcp 3.17.1). With the default, a
    /// message that races the end of its session is answered 500, not 404.
    fn is_session_gone(&self, error: &Self::Error) -> bool {
        self.inner.is_session_gone(error)
    }

    fn close_session(
        &self,
        id: &SessionId,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        // Released before the inner manager is asked to close, so the claim is
        // gone whether or not the close itself errors: a session rmcp has given
        // up on must not keep refusing a later caller who legitimately gets its
        // id, and the entry is worthless either way.
        self.sessions.release(id);
        // And the drafts that session had joined end with it, for the same
        // reason and on the same three paths. A join held by a session that is
        // gone is a key nobody can present, so leaving one here would leave an
        // author's draft holding a guest who cannot come back until the
        // registry's idle window swept it half an hour later.
        self.joins
            .end_holder(&crate::join::Holder::McpSession(id.to_string()));
        self.inner.close_session(id)
    }

    fn create_stream(
        &self,
        id: &SessionId,
        message: rmcp::model::ClientJsonRpcMessage,
    ) -> impl Future<
        Output = Result<
            impl futures::Stream<Item = ServerSseMessage> + Send + Sync + 'static,
            Self::Error,
        >,
    > + Send {
        self.inner.create_stream(id, message)
    }

    fn accept_message(
        &self,
        id: &SessionId,
        message: rmcp::model::ClientJsonRpcMessage,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.inner.accept_message(id, message)
    }

    fn create_standalone_stream(
        &self,
        id: &SessionId,
    ) -> impl Future<
        Output = Result<
            impl futures::Stream<Item = ServerSseMessage> + Send + Sync + 'static,
            Self::Error,
        >,
    > + Send {
        self.inner.create_standalone_stream(id)
    }

    fn resume(
        &self,
        id: &SessionId,
        last_event_id: String,
    ) -> impl Future<
        Output = Result<
            impl futures::Stream<Item = ServerSseMessage> + Send + Sync + 'static,
            Self::Error,
        >,
    > + Send {
        self.inner.resume(id, last_event_id)
    }

    /// A restore allocates a fresh in-memory session worker, so a genuine
    /// restore counts and the other two outcomes do not. Unreachable while no
    /// `session_store` is configured (`tower.rs:1351-1355` returns before
    /// calling this), and counted anyway so configuring one later cannot
    /// silently make the number wrong again.
    async fn restore_session(
        &self,
        id: SessionId,
    ) -> Result<
        rmcp::transport::streamable_http_server::session::RestoreOutcome<Self::Transport>,
        Self::Error,
    > {
        let outcome = self.inner.restore_session(id).await?;
        if matches!(
            outcome,
            rmcp::transport::streamable_http_server::session::RestoreOutcome::Restored(_)
        ) {
            self.created.fetch_add(1, Ordering::Relaxed);
        }
        Ok(outcome)
    }

    fn event_store(
        &self,
    ) -> Option<Arc<dyn rmcp::transport::streamable_http_server::session::EventStore>> {
        self.inner.event_store()
    }
}

/// Build the router the HTTP endpoint mounts. Three citizens share the one port,
/// in this precedence:
///
/// 1. The declared routes: the `/health` probe, the JSON API nested at
///    `/api/v1` (when `service.api` is on) and, when `service.ui` is on, the
///    web UI's own `/` and `/assets/{*path}`. All of them are declared ahead of
///    the fallback, so nothing below can shadow them: a monitor asking for
///    `/health` with a browser's `Accept` gets JSON, and the API nest carries
///    its own 404, so an unknown API path is an API error rather than the app
///    shell.
/// 2. The embedded bundle, from the fallback: a root-level file matched
///    exactly, then a GET or HEAD that accepts `text/html` answered with the
///    app shell (the SPA's own router owns the 404 experience).
/// 3. The MCP streamable-HTTP transport, which sees everything the two above
///    did not claim. What they claim is narrow and worth stating exactly: a GET
///    or HEAD that either asks for a document or lands on `/` or an asset path,
///    and nothing else. Every POST and DELETE reaches the transport, and so
///    does its client-opened standby SSE stream - a GET asking for
///    `text/event-stream`, which arrives at whatever path a client was pointed
///    at, `/` included, and is let past every UI rung by
///    [`crate::ui::wants_event_stream`]. That is also why the transport keeps
///    the fallback rather than moving to a named route: a client pointed at any
///    path on this endpoint keeps working, both halves of it.
///
/// With the UI off (`service.ui=false`, `service.api=false`, or a binary built
/// without the `fluid-ui` feature) the fallback is the transport alone, exactly
/// as it was before the UI existed.
///
/// There is no CORS layer here and there must never be one (`tests/rest/no_cors.rs`
/// fails the build over it): `GET /api/v1/auth/me` hands the caller their CSRF
/// token, which is safe only because no other origin can read the answer. The
/// UI adds no CORS surface at all - it is served from the same origin as the
/// API it calls, by construction, which is precisely the deployment the auth
/// settlement was designed around.
///
/// Public and doc-commented on purpose (not `pub(crate)`) so an integration
/// test can drive the exact production construction over a real `TcpListener`
/// instead of reimplementing it; `run_http` is the only other caller.
pub fn http_router(
    engine: Arc<Engine>,
    http_sessions: Arc<AtomicUsize>,
    allowed_hosts: &[String],
    auth: Arc<crate::rest::AuthStore>,
    setup_token: Option<String>,
) -> anyhow::Result<axum::Router> {
    http_router_inner(
        engine,
        http_sessions,
        allowed_hosts,
        auth,
        setup_token,
        None,
        None,
    )
}

/// [`http_router`] with the daemon's update facts, which `GET /auth/me`
/// names an available release from for an admin. A test builds the router
/// it serves through this, with facts of its own.
pub fn http_router_with_update(
    engine: Arc<Engine>,
    http_sessions: Arc<AtomicUsize>,
    allowed_hosts: &[String],
    auth: Arc<crate::rest::AuthStore>,
    setup_token: Option<String>,
    update: crate::rest::UpdateFactsSource,
) -> anyhow::Result<axum::Router> {
    http_router_inner(
        engine,
        http_sessions,
        allowed_hosts,
        auth,
        setup_token,
        None,
        Some(update),
    )
}

/// The update facts the REST surface reads, from the daemon's update state:
/// [`crate::update::UpdateState::facts`] for the `update.check` setting it is
/// asked with.
pub fn update_facts_source(
    update: Arc<crate::update::UpdateState>,
) -> crate::rest::UpdateFactsSource {
    Arc::new(move |setting_on| update.facts(setting_on))
}

/// [`http_router`] for the daemon itself: the same router, with the
/// shutdown watch every event stream selects on (see
/// `rest::RestState::with_shutdown`) and the daemon's update facts (see
/// `rest::RestState::with_update`), `None` where there are none.
pub fn http_router_with_shutdown(
    engine: Arc<Engine>,
    http_sessions: Arc<AtomicUsize>,
    allowed_hosts: &[String],
    auth: Arc<crate::rest::AuthStore>,
    setup_token: Option<String>,
    shutdown: watch::Receiver<bool>,
    update: Option<crate::rest::UpdateFactsSource>,
) -> anyhow::Result<axum::Router> {
    http_router_inner(
        engine,
        http_sessions,
        allowed_hosts,
        auth,
        setup_token,
        Some(shutdown),
        update,
    )
}

/// The whole router behind its base path: a request that carries the prefix
/// of `service.public_url` (`/crystalline`, `/crystalline/` or
/// `/crystalline/...`) is routed without it, and every other request is
/// routed unchanged. So `proxy_pass http://daemon:7411/;` (the proxy strips)
/// and `proxy_pass http://daemon:7411;` (it passes the prefix through) both
/// work, and the bare prefix answers like the prefix with a slash, with no
/// redirect a client would refuse to follow.
///
/// A service around the router rather than `Router::layer`: middleware added
/// with `layer` runs after routing, and a rewritten path would never be
/// routed again. Returned as a router (one fallback service) so every caller
/// keeps serving a router. At the root nothing is wrapped, so the router is
/// the 0.23.0 one.
pub(crate) fn under_base_path(
    router: axum::Router,
    base: crystalline_core::base::BasePath,
) -> axum::Router {
    if base.is_root() {
        return router;
    }
    axum::Router::new().fallback_service(StripBasePath {
        base,
        inner: router,
    })
}

/// See [`under_base_path`].
#[derive(Clone)]
struct StripBasePath {
    base: crystalline_core::base::BasePath,
    inner: axum::Router,
}

impl tower_service::Service<axum::extract::Request> for StripBasePath {
    type Response = axum::response::Response;
    type Error = std::convert::Infallible;
    type Future = <axum::Router as tower_service::Service<axum::extract::Request>>::Future;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        tower_service::Service::<axum::extract::Request>::poll_ready(&mut self.inner, cx)
    }

    fn call(&mut self, mut request: axum::extract::Request) -> Self::Future {
        if let Some(rest) = self.base.strip(request.uri().path()) {
            let target = match request.uri().query() {
                Some(query) => format!("{rest}?{query}"),
                None => rest.to_string(),
            };
            // A path the router already parsed, minus a prefix of
            // `[a-z0-9._-]` segments, is always a valid path and query.
            if let Ok(path_and_query) = target.parse::<axum::http::uri::PathAndQuery>() {
                let mut parts = request.uri().clone().into_parts();
                parts.path_and_query = Some(path_and_query);
                if let Ok(uri) = axum::http::Uri::from_parts(parts) {
                    *request.uri_mut() = uri;
                }
            }
        }
        self.inner.call(request)
    }
}

/// The body the router builders above share; `shutdown` and `update` are
/// `None` for a router with no daemon behind it.
fn http_router_inner(
    engine: Arc<Engine>,
    http_sessions: Arc<AtomicUsize>,
    allowed_hosts: &[String],
    auth: Arc<crate::rest::AuthStore>,
    setup_token: Option<String>,
    shutdown: Option<watch::Receiver<bool>>,
    update: Option<crate::rest::UpdateFactsSource>,
) -> anyhow::Result<axum::Router> {
    #[cfg(feature = "fluid-ui")]
    {
        http_router_with_assets::<crate::ui::FluidAssets>(
            engine,
            http_sessions,
            allowed_hosts,
            auth,
            setup_token,
            shutdown,
            update,
        )
    }
    #[cfg(not(feature = "fluid-ui"))]
    {
        // No embed exists to serve, so the router is its pre-UI self: the
        // declared routes and the transport behind them.
        let config = engine.config();
        let api = config.api_enabled();
        let mcp_auth = engine.auth_mcp().then(|| auth.clone());
        let base_path = crate::settings::base_path(&config);
        let (router, service) = http_base(
            engine,
            http_sessions,
            allowed_hosts,
            auth,
            api,
            setup_token,
            mcp_auth,
            shutdown,
            update,
        )?;
        Ok(with_transport_security(
            under_base_path(router.fallback_service(service), base_path),
            config.service_public_url(),
        ))
    }
}

/// `router` with `Strict-Transport-Security` on every answer that went out
/// over https (see `rest::transport_security`). Outermost, around the base
/// path too, so the JSON API, the MCP transport, the app shell and the
/// probes all answer the same way.
///
/// Around that, the request id (see `rest::request_id`): every answer of the
/// JSON API, the MCP transport and the app shell carries one, and every
/// failure is logged once with it.
fn with_transport_security(router: axum::Router, public_url: Option<&str>) -> axum::Router {
    router
        .layer(axum::middleware::from_fn_with_state(
            crate::rest::transport_security::TransportSecurity::new(public_url),
            crate::rest::transport_security::hsts,
        ))
        .layer(axum::middleware::from_fn(crate::rest::request_id::tag))
}

/// [`http_router`], told which embed to serve. The production call passes
/// [`crate::ui::FluidAssets`]; the integration suite passes a committed fixture
/// bundle, so the whole dispatch is driven on a machine that has never run a
/// node toolchain.
#[cfg(feature = "fluid-ui")]
pub fn http_router_with_assets<E: rust_embed::RustEmbed + 'static>(
    engine: Arc<Engine>,
    http_sessions: Arc<AtomicUsize>,
    allowed_hosts: &[String],
    auth: Arc<crate::rest::AuthStore>,
    setup_token: Option<String>,
    shutdown: Option<watch::Receiver<bool>>,
    update: Option<crate::rest::UpdateFactsSource>,
) -> anyhow::Result<axum::Router> {
    // One snapshot for all three keys: they are read once when the HTTP surface
    // starts, like `service.read_only`, and `ui_enabled`
    // already carries the coupling (`service.api=false` turns the UI off with
    // it, since a shell whose data routes are gone can only render a login
    // error).
    let config = engine.config();
    let (api, ui) = (config.api_enabled(), config.ui_enabled());
    // The `auth.*` keys are startup-effective, so a running daemon serves the
    // tier it started in. Read through the engine, which the daemon pins to
    // its start value, so the door, the open tier and the agent checks are one
    // value by construction.
    let mcp_auth = engine.auth_mcp().then(|| auth.clone());
    let base_path = crate::settings::base_path(&config);
    if ui
        && let Some(index) = E::get("index.html")
        && let Some(warning) = crate::ui::untagged_bundle_warning(&index.data, &base_path)
    {
        tracing::warn!("{warning}");
    }
    let (router, service) = http_base(
        engine,
        http_sessions,
        allowed_hosts,
        auth,
        api,
        setup_token,
        mcp_auth,
        shutdown,
        update,
    )?;
    if !ui {
        return Ok(with_transport_security(
            under_base_path(router.fallback_service(service), base_path),
            config.service_public_url(),
        ));
    }
    // The UI is mounted whether or not a bundle was embedded: with an empty
    // embed every navigation gets the 503 not-built page rather than falling
    // through to a transport error nobody can read (design decision 3).
    //
    // Every one of the three mounts is the transport with a rule layered in
    // front of it, and that shape is load bearing twice over. First, each hands
    // the methods it does not serve straight on: `/` is the path an MCP client
    // points at by default and its calls are POSTs, so a plain `get(...)` at the
    // root would answer every default-configured agent 405 the moment the UI
    // mounted. Second, `any_service` is the one constructor that does not append
    // an `Allow` header to what it falls back to, so an MCP response out of
    // these paths is byte for byte the response the same request got before the
    // UI existed - a `get(...).fallback_service(...)` pair would decorate every
    // MCP answer at `/` with `Allow: GET,HEAD`.
    let router = under_base_path(
        router
            .route(
                "/",
                axum::routing::any_service(service.clone()).layer(
                    axum::middleware::from_fn_with_state(base_path.clone(), serve_index::<E>),
                ),
            )
            .route(
                "/assets/{*path}",
                axum::routing::any_service(service.clone())
                    .layer(axum::middleware::from_fn(serve_asset::<E>)),
            )
            .fallback_service(axum::routing::any_service(service).layer(
                axum::middleware::from_fn_with_state(base_path.clone(), dispatch_ui::<E>),
            )),
        base_path,
    );
    Ok(with_transport_security(router, config.service_public_url()))
}

/// Whether the UI may answer this request at all, which is the guard in front
/// of every one of its rungs.
///
/// Two conditions, and both are about leaving the transport alone. The method
/// has to be one a browser fetches a document or an asset with: decision 4
/// calls every other method MCP-shaped, and an MCP client is free to point at
/// any path on this endpoint. And the request must not be the transport's own
/// client-opened SSE stream, which is a GET like any navigation and arrives at
/// the same paths - see [`crate::ui::wants_event_stream`] for what that stream
/// is and why answering it with a document breaks an agent quietly.
#[cfg(feature = "fluid-ui")]
fn is_ui_fetch(request: &axum::extract::Request) -> bool {
    let is_fetch =
        request.method() == axum::http::Method::GET || request.method() == axum::http::Method::HEAD;
    is_fetch && !crate::ui::wants_event_stream(accept_of(request))
}

/// The `Accept` a request carries, if it carries a readable one.
#[cfg(feature = "fluid-ui")]
fn accept_of(request: &axum::extract::Request) -> Option<&str> {
    request
        .headers()
        .get(axum::http::header::ACCEPT)
        .and_then(|value| value.to_str().ok())
}

/// The request path as an embed key: no leading slash, and undecoded, because
/// a bundle's names are the ASCII ones a bundler emits. The `ui` functions
/// refuse a key that keeps its slash rather than trimming one, so this is the
/// one place the conversion happens.
#[cfg(feature = "fluid-ui")]
fn embed_key(request: &axum::extract::Request) -> &str {
    let path = request.uri().path();
    path.strip_prefix('/').unwrap_or(path)
}

/// The `If-None-Match` a request carries, if any.
#[cfg(feature = "fluid-ui")]
fn if_none_match(request: &axum::extract::Request) -> Option<&str> {
    request
        .headers()
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
}

/// The part of the router that is the same whatever the UI does: the `/health`
/// probe, the JSON API nested at `/api/v1` when `api` is on, and the MCP
/// service the caller mounts as (or behind) the fallback. `setup_token` is this
/// process's first-run token, handed to the REST state that answers the setup
/// route; `None` closes the token path, which is what a loopback bind wants.
/// `mcp_auth` is the store the identity gate resolves agent tokens through,
/// `Some` exactly when `auth.mcp` is on and `None` for the legacy open tier.
/// `shutdown` is the daemon's shutdown watch, which every event stream ends
/// on, and `update` the daemon's update facts `GET /auth/me` reads; both
/// `None` for a router with no daemon behind it.
///
/// Also where the engine is handed its private-domain resolver, since this is
/// the one place an accounts store and the engine meet on every HTTP path.
///
/// Nine parameters, each a separate startup setting both router builders
/// resolve and hand down; a struct for this one private seam would only
/// rename them.
#[allow(clippy::too_many_arguments)]
fn http_base(
    engine: Arc<Engine>,
    http_sessions: Arc<AtomicUsize>,
    allowed_hosts: &[String],
    auth: Arc<crate::rest::AuthStore>,
    api: bool,
    setup_token: Option<String>,
    mcp_auth: Option<Arc<crate::rest::AuthStore>>,
    shutdown: Option<watch::Receiver<bool>>,
    update: Option<crate::rest::UpdateFactsSource>,
) -> anyhow::Result<(axum::Router, GatedMcpService)> {
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
    use rmcp::transport::streamable_http_server::tower::StreamableHttpService;

    let config = engine.config();
    let base_path = crate::settings::base_path(&config);
    // `auth.oauth`'s endpoints are REST routes under `/api/v1`; with the API
    // off there is nowhere for them to live, so the refusal happens here
    // rather than waiting for `RestState::new` below, which never runs when
    // `api` is false.
    //
    // Both guards below only ever fire on an explicit `true`: an unset
    // `auth.oauth` follows `auth.mcp` where the UI is served
    // (`GlobalConfig::auth_oauth`), so a derived value is `true` only where
    // `ui_enabled()` already holds, and `ui_enabled()` implies `api_enabled()`
    // - a config nobody set `auth.oauth` on can never trip either bail, which
    // is what lets an upgrade turn OAuth on for a shared instance without
    // also risking its daemon start.
    let oauth = engine.auth_oauth();
    if oauth && !api {
        anyhow::bail!("auth.oauth needs service.api: its endpoints live under /api/v1");
    }
    // `authorize` answers a redirect to `/authorize`, a Fluid route; with the
    // embedded UI off, that address falls to the MCP transport instead
    // (`ui_serving`'s own rule for every UI path once `service.ui` is off),
    // and no consent can ever be given. Checked after the `service.api` guard
    // above rather than folded into it: `ui_enabled()` is already false
    // whenever `api` is, so that case is already caught there with the more
    // specific word; this one is what catches `service.ui` turned off on its
    // own, with the API still serving.
    //
    // **This guard reads the setting, not whether a bundle exists, and that is
    // deliberate.** A binary built without `fluid-ui` (or over an empty
    // `fluid/dist`) still has `ui_enabled()` true, so a derived `auth.oauth`
    // comes up on with nowhere to consent. Detecting the bundle here would
    // have to change what OAuth *is* on that build, and `auth.oauth()` is read
    // independently by four places - the gate's `with_oauth`,
    // `well_known_routes`, `OauthServer::new` and `AuthCfg::resolve` - whose
    // agreement is the property that makes "is OAuth served" one answer. A
    // fifth answer, disagreeing with the config for a build no release
    // produces, would cost more than the case is worth. So the combination is
    // named at startup instead (`oauth_without_a_consent_page`) and documented
    // as unsupported in `docs/deployment.md`; an explicit `auth.oauth: false`
    // is the fix, and nothing is granted meanwhile - the flow simply cannot
    // complete.
    if oauth && !config.ui_enabled() {
        anyhow::bail!(
            "auth.oauth needs service.ui: authorize redirects to /authorize, and with the UI off that address falls to the MCP transport, where no consent can ever happen"
        );
    }
    // What this instance calls itself, resolved once with the other startup
    // settings: the audience the gate checks an OAuth access token against and
    // the origin the two well-known documents publish, which have to be one
    // answer or a client is sent somewhere its token does not work.
    let origin_rule = crate::rest::OriginRule::from_config(&config, allowed_hosts);

    // Every HTTP caller is answered through a resolved scope, so the engine
    // gets the resolver the moment the store behind it exists. Installed here,
    // in the one function both router builders funnel through, rather than at
    // either call site: a router built without it would serve private domains
    // to anybody who could reach the port. It is a no-op on a second call, so
    // an integration test that builds two routers over one engine keeps the
    // first store.
    engine.set_domain_access(Arc::new(
        crate::scope::DomainAccess::new(auth.clone()).with_governor(engine.knowledge_governor()),
    ));

    install_display_names(&engine, &auth);

    // And the same rule answers where this instance's pages are, for an HTTP
    // caller from its own headers and for a local one from the address this
    // daemon started with. Installed here for the same reason: one function
    // both router builders funnel through.
    engine.set_web_origin(Arc::new(origin_rule.clone()));

    // The control protocol for a connected Crystalline. Built from the same
    // store and origin rule as the gate, and always given the store: this
    // route needs a token even where `auth.mcp` leaves the MCP transport open.
    let ctl = crate::remote_ctl::CtlState {
        engine: engine.clone(),
        auth: auth.clone(),
        oauth: oauth.then(|| origin_rule.clone()),
        origin_rule: origin_rule.clone(),
    };

    // The session manager drives per-request stream priming (e.g. the
    // tools/list response); its own `session_config.sse_retry` default must be
    // cleared independently of `http_config`'s, since `SessionConfig` is
    // `#[non_exhaustive]` and only reachable through the `Default` instance.
    let mut session_manager = LocalSessionManager::default();
    session_manager.session_config.sse_retry = None;
    // The counter lives here rather than in the factory below, so it counts
    // sessions rather than every construction rmcp asks for; see
    // [`CountingSessions`].
    // Constructed before the session manager, because both the manager wrapper
    // and the gate hold the same handle: the manager releases a claim on every
    // path rmcp ends a session, and the gate is what records one.
    let session_owners = Arc::new(crate::mcp_gate::SessionOwners::default());
    let session_manager = Arc::new(CountingSessions::new(
        session_manager,
        http_sessions,
        session_owners.clone(),
        engine.joins().clone(),
    ));
    // The REST state is built only when the API is served. It is not free (it
    // resolves paths and can fail), and building it to then leave it unmounted
    // would mean `service.api=false` could still fail a start over a surface
    // that daemon is deliberately not offering.
    // With the API off the shutdown watch is simply dropped: no event stream
    // is served to end on it.
    let rest = if api {
        let state = crate::rest::RestState::new(engine.clone(), auth, allowed_hosts)?
            .with_setup_token(setup_token);
        let state = match shutdown {
            Some(rx) => state.with_shutdown(rx),
            None => state,
        };
        let state = match update {
            Some(update) => state.with_update(update),
            None => state,
        };
        Some(crate::rest::router(state))
    } else {
        None
    };
    let service = StreamableHttpService::new(
        {
            // The live-session map goes to every server object this factory
            // builds, so a request naming a session can be told from one this
            // process is actually serving - see `McpServer::holder_of`.
            let owners = session_owners.clone();
            move || Ok(McpServer::new_http(engine.clone()).with_session_owners(owners.clone()))
        },
        session_manager,
        http_config(allowed_hosts, config.service_public_url()),
    );
    // The gate wraps the transport rather than the router, which is the whole
    // of its scope: `/health` keeps answering an orchestrator's probe, the JSON
    // API keeps its own session and trusted-header rules, and - where the UI is
    // mounted - a browser navigation is answered by the shell middleware before
    // the gate is ever reached. What is left for the gate is exactly the
    // requests the transport would have served.
    let mut service = crate::mcp_gate::McpGate::new(service, mcp_auth, session_owners);
    if oauth {
        service = service.with_oauth(origin_rule.clone());
    }
    // The two well-known documents are root documents by specification, so they
    // are declared here beside `/health` rather than under the `/api/v1` nest -
    // and declared whether or not `auth.oauth` is on, answering `404` while it
    // is off. Mounting them conditionally would leave the paths to whatever is
    // behind them, which is the app shell for a browser's `Accept` and this
    // gate's own `401` for an API client's; neither reads as "there is no OAuth
    // here". See `rest::oauth`.
    let mut router = axum::Router::new()
        .route("/health", axum::routing::get(health))
        .route("/ready", axum::routing::get(ready))
        .merge(crate::rest::well_known_routes(
            oauth.then_some(origin_rule),
            &base_path,
        ))
        // One exact path on the outer router, beside the `/api/v1` nest below.
        // The nest mounts the JSON API under a catch-all for the prefix, and
        // an exact path wins over a catch-all, so the API keeps every other
        // path under `/api/v1`, never sees this one, and its session guard
        // and CSRF check do not run here: this route has its own bearer
        // check. Mounted whether or not the API is served.
        .merge(crate::remote_ctl::route(ctl));
    if let Some(rest) = rest {
        // The same `Host` rule the MCP transport applies, in front of the JSON
        // API, so a DNS-rebinding page cannot reach it either. A layer on the
        // nested router rather than inside `rest::router`, so a router built
        // for a test without a daemon keeps answering requests that carry no
        // `Host`. See `rest::host_guard`.
        let rest = rest.layer(axum::middleware::from_fn_with_state(
            crate::rest::host_guard::HostGuard::new(allowed_hosts, config.service_public_url()),
            crate::rest::host_guard::check,
        ));
        router = router.nest("/api/v1", rest);
    }
    Ok((router, service))
}

/// `/`: the app shell for a browser, the not-built page when nothing was
/// embedded, and the transport for everything else - the root is where an MCP
/// client points by default.
///
/// The shell answers here whatever the request accepts, with exactly one
/// exception: a GET asking for `text/event-stream` is the transport's standby
/// stream and is handed on. Serving the shell to `*/*`, to `application/json`
/// and to a request naming nothing is what makes a bare
/// `curl http://host:7411/` show the UI rather than a transport error; the
/// narrower Accept rule applies to the app's other routes alone.
#[cfg(feature = "fluid-ui")]
async fn serve_index<E: rust_embed::RustEmbed>(
    axum::extract::State(base): axum::extract::State<crystalline_core::base::BasePath>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if !is_ui_fetch(&request) {
        return next.run(request).await;
    }
    crate::ui::index_response::<E>(&base)
}

/// `/assets/{*path}`: one content-hashed chunk, held for a year, and a plain
/// 404 for a name nothing stands behind - never the app shell, whatever the
/// request accepts. The standby-stream exception holds here too, for a client
/// whose endpoint URL happens to sit under this prefix.
#[cfg(feature = "fluid-ui")]
async fn serve_asset<E: rust_embed::RustEmbed>(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if !is_ui_fetch(&request) {
        return next.run(request).await;
    }
    crate::ui::asset_response::<E>(embed_key(&request), if_none_match(&request))
}

/// The dispatching fallback: the two path-independent bundle rungs in front of
/// the MCP transport, which `next` runs whenever neither claims the request.
///
/// A layer rather than a handler that holds the transport, because that is what
/// keeps the transport's own call path byte for byte what it was: a request the
/// UI does not answer is handed on unmodified, and this crate needs no service
/// plumbing of its own to do it.
#[cfg(feature = "fluid-ui")]
async fn dispatch_ui<E: rust_embed::RustEmbed>(
    axum::extract::State(base): axum::extract::State<crystalline_core::base::BasePath>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;

    if is_ui_fetch(&request) {
        // The exact-match rung. `exact_response` answers `None` for any key
        // carrying a slash, so a multi-segment app route (the common case)
        // costs a string scan and no lookup, and a hashed chunk can never be
        // served from here under the wrong cache policy. A root-level name
        // that misses falls through, so with a non-html Accept it ends up at
        // the transport's 406 rather than at a 404 - the `*/*` deviation
        // working as designed, recorded here because it reads like a bug.
        if let Some(response) = crate::ui::exact_response::<E>(embed_key(&request)) {
            return response;
        }
        // The bare asset prefix, which the `/assets/{*path}` route above does
        // not match (a wildcard takes no empty segment). nginx answers the
        // whole prefix with `try_files $uri =404`, so neither spelling of it
        // may fall through to the shell below.
        if matches!(request.uri().path(), "/assets" | "/assets/") {
            return axum::http::StatusCode::NOT_FOUND.into_response();
        }
    }
    if crate::ui::wants_spa(request.method(), accept_of(&request)) {
        return crate::ui::index_response::<E>(&base);
    }
    next.run(request).await
}

/// The address the web UI line prints: the configured public address, or the
/// bind rewritten to something a browser on this machine can dial. Never the
/// raw `0.0.0.0`, which is a wildcard and not an address.
fn web_ui_address(config: &GlobalConfig, addr: &str) -> String {
    match config.service_public_url() {
        Some(url) => url.to_string(),
        None => format!("http://{}", crate::instance::loopback_connect_addr(addr)),
    }
}

/// The address the setup-token line names: the public address when there is
/// one, otherwise the bind as given. Not the loopback rewrite - that line is
/// for a person on another machine, for whom loopback is wrong.
fn setup_address(config: &GlobalConfig, addr: &str) -> String {
    match config.service_public_url() {
        Some(url) => url.to_string(),
        None => format!("http://{addr}"),
    }
}

/// The one line a foreground start prints about the web UI, beside the HTTP
/// endpoint's own line. Every state is named out loud: a UI that is off because
/// of a config key, off because the API it needs is off, or missing because
/// this binary was built without a bundle, is a state an operator otherwise
/// discovers from a browser rather than from the daemon.
fn ui_startup_line(config: &GlobalConfig, addr: &str) -> String {
    if !config.api_enabled() {
        return "web UI off (service.api=false)".to_string();
    }
    if !config.ui_enabled() {
        return "web UI off (service.ui=false)".to_string();
    }
    if ui_bundled() {
        return format!("crystalline web UI at {}", web_ui_address(config, addr));
    }
    // Either built without the `fluid-ui` feature, so there is no bundle at
    // all, or a local build whose `fluid/dist` was never built (or was built
    // after the last compile of this crate: see the note in `build.rs`).
    "web UI not built into this binary".to_string()
}

/// Whether this binary actually carries a Fluid bundle, which is a different
/// question from whether `service.ui` is on.
///
/// Both absences look the same from here and neither is a setting: the
/// `fluid-ui` feature can be off, or it can be on over an empty embed because
/// `fluid/dist` was never built. Every release binary and the container image
/// carry the bundle, so this is false only in a hand-rolled build.
fn ui_bundled() -> bool {
    #[cfg(feature = "fluid-ui")]
    {
        crate::ui::ui_available::<crate::ui::FluidAssets>()
    }
    #[cfg(not(feature = "fluid-ui"))]
    {
        false
    }
}

/// The line a start prints when OAuth is served by a binary that carries no
/// consent page, which is a combination nothing releases and nobody can use.
///
/// `None` for every ordinary start. The second startup guard in [`http_base`]
/// carries the reasoning for why this is a line rather than a refusal.
fn oauth_without_a_consent_page(config: &GlobalConfig, oauth: bool) -> Option<&'static str> {
    consent_page_warning(config, oauth, ui_bundled())
}

/// [`oauth_without_a_consent_page`] with the bundle answered rather than
/// detected.
///
/// Split out so both arms are testable on any build. Asking `ui_bundled()`
/// inside the decision would leave the warning branch unreachable from a test
/// on every machine that has a bundle, which is every machine this is
/// developed and released on - and this line is the only signal a build
/// without one gets.
/// `oauth` is the effective value (`Engine::auth_oauth`).
fn consent_page_warning(config: &GlobalConfig, oauth: bool, bundled: bool) -> Option<&'static str> {
    (oauth && config.api_enabled() && config.ui_enabled() && !bundled).then_some(
        "auth.oauth is on but this binary carries no web UI: /oauth/authorize redirects to \
         the consent page and there is none, so no client can finish connecting - rebuild \
         with the bundle or set auth.oauth: false",
    )
}

/// Liveness probe for load balancers and uptime monitors: a static payload
/// with no engine or database work, so a probe can never queue behind
/// indexing and never needs an MCP handshake.
///
/// It also says how this daemon was started and what it was asked to bind,
/// which is the difference between "something answers on this port" and "the
/// endpoint this host is configured for exists". Both come from the
/// process-wide serve intent [`crate::instance::record_serve_intent`] recorded
/// before the lock was taken, so this stays a pointer read: no engine, no
/// store, no `Shared`. That intent is the requested binding rather than a
/// proven listener - a probe that reached this handler has already proven the
/// listener it dialled, and `http` tells it whether that is the endpoint the
/// daemon was asked for. A process that never ran `run_serve` (a router built
/// by a test) reports `"unknown"` and `"unrecorded"`: it did not record the
/// facts, which is not the same as being too old to have them.
///
/// Those two and no more. The Host allow-list is the third exposure fact and
/// it stays off this body deliberately: this route is never Host-guarded (a
/// probe must keep working from anywhere), so anything here is readable by any
/// unauthenticated caller that can reach the port, and the allow-list is a
/// list of internal hostnames. It is reported on the ctl `status` reply, which
/// is reachable only over the local unix socket, and through
/// `crystalline status`, which reads that reply.
pub(crate) async fn health() -> axum::Json<Value> {
    let intent = crate::instance::serve_intent();
    axum::Json(serde_json::json!({
        "status": "ok",
        "role": current_role().as_str(),
        "version": crystalline_core::VERSION,
        "started_by": intent
            .map(|i| i.started_by.as_str())
            .unwrap_or("unknown"),
        "http": match intent.map(|i| &i.http) {
            Some(crate::instance::HttpBinding::Bound(addr)) => addr.as_str(),
            Some(crate::instance::HttpBinding::Off) => "off",
            _ => "unrecorded",
        },
    }))
}

/// Readiness probe: 200 once the full router serves, 503 before that (a
/// standby, a start still opening the store) and after the endpoint stopped.
pub(crate) async fn ready() -> axum::http::StatusCode {
    if READY.load(Ordering::SeqCst) {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    }
}

/// Renew this instance's host locks every `secs` seconds until shutdown, so a
/// live host is never mistaken for stale. The first tick is consumed so renewal
/// starts one interval in, after the startup claims have settled.
pub(crate) async fn run_heartbeat(
    engine: Arc<Engine>,
    secs: u64,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(Duration::from_secs(secs.max(1)));
    ticker.tick().await;
    loop {
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = ticker.tick() => engine.renew_hosts().await,
        }
    }
}

/// End the daemon once it has had no socket session for `grace`, the bounded
/// life of a daemon the Claude Desktop extension started (`--exit-when-idle`).
///
/// Only socket sessions count: `ctl` requests are transient and HTTP sessions
/// (the web UI, a remote agent) are not what keeps a Desktop-started daemon
/// alive. The grace restarts from zero whenever the count returns to zero, so a
/// client that reconnects inside it (Desktop restarting its server) keeps the
/// daemon. Ends quietly on an external shutdown, which `stop` reports; `trip`
/// is how it asks for its own, so the daemon can record the idle exit as the
/// reason it stopped. While `busy` says a share job runs, the grace starts
/// over instead of ending the daemon: a share started over HTTP has no
/// socket session behind it.
pub(crate) async fn run_idle_exit(
    mut sessions: watch::Receiver<usize>,
    grace: Duration,
    mut stop: watch::Receiver<bool>,
    busy: impl Fn() -> bool,
    trip: impl FnOnce(),
) {
    loop {
        while *sessions.borrow_and_update() > 0 {
            tokio::select! {
                _ = wait_true(&mut stop) => return,
                changed = sessions.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
        }
        tokio::select! {
            _ = wait_true(&mut stop) => return,
            changed = sessions.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            _ = tokio::time::sleep(grace) => {
                if *sessions.borrow_and_update() == 0 && !busy() {
                    tracing::info!(
                        "no client for {}s; exiting, the bounded life of a daemon the Claude Desktop extension started",
                        grace.as_secs()
                    );
                    trip();
                    return;
                }
            }
        }
    }
}

/// How often the origin poller wakes up to ask the engine which domains are
/// due. This is only the scheduler's own heartbeat, not the poll interval
/// any domain actually keeps: `Engine::origin_poll_tick` tracks each
/// domain's own due instant (its `poll_secs`, else `github.poll_secs`, else
/// 300 seconds, floored at 60 with jitter) and this loop just checks on it
/// often enough that a newly due domain is never kept waiting long.
const POLLER_HEARTBEAT: Duration = Duration::from_secs(5);

/// Run the background origin poller until shutdown: every
/// [`POLLER_HEARTBEAT`], ask the engine to run one scheduling pass. All the
/// actual gating (collaboration on, connected, not rate-limited), due/not-due
/// bookkeeping, jitter and per-domain pulling live in
/// [`Engine::origin_poll_tick`], which this loop never reimplements; it only
/// wakes it on a modest cadence and exits promptly on shutdown.
/// How often the daemon asks its sources for their routing model and
/// maintenance status.
pub(crate) const SOURCE_POLL: Duration = Duration::from_secs(180);

/// How often the daemon looks at `sources.json` and its own domains for a
/// change made behind its back: a `connect` that could not tell it, or a
/// hand edit of either file. Reads two small files; asks no server.
pub(crate) const SOURCE_LOOK: Duration = Duration::from_secs(5);

/// How long one poll waits for each source.
const SOURCE_POLL_DEADLINE: Duration = crystalline_remote::ONE_DOMAIN_LIMIT;

/// The source poller. The first poll runs right after the start, in the
/// background; a source that failed is asked again at the next poll, and
/// its first answer clears its failure, so nothing ever needs a restart.
/// One poll or look runs at a time (a tick that comes due meanwhile waits),
/// and a shutdown ends the poller at once, even in the middle of one.
pub async fn run_source_poller(
    engine: Arc<Engine>,
    poll: Duration,
    look: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    enum Due {
        Poll,
        Look,
    }
    let mut polls = tokio::time::interval(poll);
    let mut looks = tokio::time::interval(look);
    polls.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    looks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let due = tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = looks.tick() => Due::Look,
            _ = polls.tick() => Due::Poll,
        };
        let Some(sources) = engine.sources() else {
            continue;
        };
        let work = async {
            match due {
                Due::Look => {
                    // Before the empty check: the first `connect` on a
                    // machine with no sources is one of the changes this
                    // looks for.
                    let reloaded = sources.reload_if_changed();
                    // A source that went (a disconnect) takes what this
                    // machine installed from it along.
                    if reloaded.is_some() {
                        crate::route::retire_gone_sources(&engine).await;
                    }
                    if sources.is_empty() {
                        return;
                    }
                    crate::route::sync_local(&engine, &sources).await;
                    // A source just connected is asked at once, not at the
                    // next poll.
                    if reloaded.is_some() {
                        sources.refresh(SOURCE_POLL_DEADLINE).await;
                    }
                }
                Due::Poll => {
                    if sources.is_empty() {
                        return;
                    }
                    crate::route::sync_local(&engine, &sources).await;
                    sources.refresh(SOURCE_POLL_DEADLINE).await;
                    sources.refresh_hook_status(SOURCE_POLL_DEADLINE).await;
                    // The connected domains' tools: a changed bundle is
                    // installed; a source that cannot be reached keeps what
                    // it installed.
                    if let Err(note) = crate::route::install_connected(&engine, false).await {
                        tracing::debug!("provisioning from connected domains: {note}");
                    }
                }
            }
        };
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = work => {}
        }
    }
}

/// Look at the config file every `every` until shutdown
/// ([`Engine::look_at_config`]). A shutdown ends the wait between two looks
/// and never drops a look halfway: one that still syncs goes on until it is
/// done or the process exits, as the watcher's sync does. The next look
/// starts `every` after the last one ended, so two never overlap.
async fn run_config_look(
    engine: Arc<Engine>,
    mut look: ConfigLook,
    every: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    let adoptions = Arc::new(Coalesced::default());
    loop {
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = tokio::time::sleep(every) => {}
        }
        if engine.look_at_config(&mut look).await.is_empty() {
            continue;
        }
        // Off this task, as in `run_watcher`: the adoption waits on
        // `domain_admin`, which a registration holds across a whole download,
        // and the next new domain must not wait for that.
        let engine = engine.clone();
        adoptions.request(move || {
            let engine = engine.clone();
            async move {
                engine.adopt_domain_names_after("the config look").await;
            }
        });
    }
}

async fn run_origin_poller(engine: Arc<Engine>, mut shutdown: watch::Receiver<bool>) {
    let mut ticker = tokio::time::interval(POLLER_HEARTBEAT);
    loop {
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = ticker.tick() => {
                engine.origin_poll_tick(Instant::now(), crystalline_core::time::now()).await;
            }
        }
    }
}

/// How often the Reflection backup looks for due changes.
const REFLECTION_BACKUP_HEARTBEAT: Duration = Duration::from_secs(5);

/// Run the Reflection restore and backup ticks until shutdown.
async fn run_reflection_backup(engine: Arc<Engine>, mut shutdown: watch::Receiver<bool>) {
    // The marks live in memory: a change made before this start is looked
    // at once, so a restart never leaves it waiting for the next change.
    engine.mark_every_reflection_for_backup();
    let mut ticker = tokio::time::interval(REFLECTION_BACKUP_HEARTBEAT);
    loop {
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = ticker.tick() => {
                // The restore first: a Reflection that waits for its restore
                // is never backed up before it finished.
                engine.reflection_restore_tick(Instant::now()).await;
                engine.reflection_backup_tick(Instant::now()).await;
            }
        }
    }
}

/// How often the daemon recounts open reflect items for the hooks. A daily
/// nudge does not need fresher counts, and a count runs the detection over
/// every Reflection here.
pub const REFLECT_COUNT_HEARTBEAT: Duration = Duration::from_secs(300);

/// Run the reflect count tick until shutdown. The interval's first tick is
/// immediate and is kept, so a daemon that starts after plain-editor edits
/// records fresh counts at once.
async fn run_reflect_count_tick(
    engine: Arc<Engine>,
    cadence: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(cadence);
    loop {
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = ticker.tick() => {
                let _pass = crystalline_engine::timing::Pass::start("reflect count tick");
                if let Err(e) = engine.record_reflect_counts().await {
                    tracing::debug!("reflect counts not recorded: {e}");
                }
            }
        }
    }
}

/// How often the embed self-heal tick wakes to re-fire the worker when a
/// backlog remains. Low by design: the worker is event-driven and this only
/// closes the gap a transient provider failure opens, so it never needs to run
/// often.
const EMBED_TICK: Duration = Duration::from_secs(300);

/// Re-fire the event-driven embed worker whenever a backlog is left outstanding,
/// until shutdown. The worker only runs when a write signals it; a transient
/// provider failure consumes that signal and would strand the backlog until the
/// next write. Every `cadence` this checks the engine's backlog probe and, only
/// when it is non-empty, sends one more signal on the worker channel. It never
/// falls back to an inline embed when no worker is wired (an inline pass on this
/// timer would reintroduce the request-path stall the worker exists to
/// prevent), so an unwired tick is a silent no-op. The cadence is a parameter so
/// a test can drive it fast; production passes `EMBED_TICK`. Either backlog
/// fires it: the engram chunks' or the Reflection's (R55).
///
/// "A backlog remains" is not on its own the condition to fire: it stays true
/// for the whole life of a pass that is working through one, so a first index
/// of any size would be signalled every cadence. A pass in flight is therefore
/// checked first, and only an outstanding backlog nobody is walking fires the
/// worker. The interval's first tick is immediate and is consumed, so the first
/// live tick lands one cadence in rather than the moment the daemon starts.
///
/// The same tick drives the contradiction pass: it drops an idle NLI model
/// and, when no engram chunk is left to embed (whatever the Reflection's
/// chunks wait for), asks for a contradiction pass while
/// that pass's pending count is unknown or non-zero, which is how a daemon
/// that starts fully embedded still scores and how a pair a failed batch left
/// is retried once per tick rather than in a loop. A failed model load is not
/// retried here: the loader downloads the model again on a failure, so only a
/// set `evolve.contradictions` or a daemon start asks for it again. On an
/// install whose backlog never drains, the embed worker's handover after each
/// pass is what runs the contradiction pass.
pub async fn run_embed_tick(
    engine: Arc<Engine>,
    cadence: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(cadence);
    ticker.tick().await;
    loop {
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = ticker.tick() => {
                let _pass = crystalline_engine::timing::Pass::start("embed tick");
                // Every tick, whatever the backlog: a model nobody used for
                // ten minutes, or one the setting no longer names, goes.
                engine.drop_idle_scorer();
                crystalline_index::onnx::check_card_health();
                // Once per tick, the next walk (this tick's, or the one the
                // embed worker hands over to) retries the pairs a failed
                // batch left, and only while the model is loaded anyway.
                engine.mark_contradiction_retry();
                // A pass in flight walks the backlog already; a paused one
                // is started by the embed worker when the pause ends.
                if engine.embed_in_flight() || engine.embed_paused().is_some() {
                    continue;
                }
                // The reflection backlog asks for an embed too, but never
                // holds back the contradiction pass, which reads engram
                // vectors only (R55). A failed reflection probe costs one
                // tick, never the pass.
                let pages = engine.reflection_embedding_backlog().await.unwrap_or(0);
                match engine.embedding_backlog().await {
                    // Nothing left to embed is when the contradiction pass
                    // sees every lead vector: asked while its pending count is
                    // unknown (a fresh start, a changed setting) or non-zero.
                    // Off asks for nothing. A model whose load failed asks for
                    // nothing either until its retry is due: a failed download
                    // waits out its backoff and is then asked for again, a
                    // build error stays blocked until the setting is set
                    // again or the daemon restarts.
                    Ok(0) => {
                        // A domain the last walk left to another instance
                        // is not walked again until its claim is free; one
                        // claim probe per such domain is all a tick costs.
                        engine.recheck_contradiction_claims().await;
                        if engine.contradictions_wanted() {
                            engine.request_contradictions();
                        }
                        if pages > 0 {
                            engine.request_embed();
                        }
                    }
                    Ok(_) => {
                        engine.request_embed();
                    }
                    Err(err) => tracing::warn!("embed self-heal backlog probe failed: {err}"),
                }
            }
        }
    }
}

/// How often the daemon looks for rows whose domain nobody registers any
/// more. Hourly, which is nothing beside the seven days a domain must have
/// been absent before its rows go: the cadence decides only how soon after
/// that week is up the collection happens, and one pass is a stamp write and
/// one statistics read.
const ORPHAN_SWEEP: Duration = Duration::from_secs(3600);

/// How long a domain must have been absent from the configuration before an
/// unattended sweep collects its rows. A week survives a configuration edited
/// by hand at noon and a machine left off, and nothing is served from those
/// rows for a moment of it, so the only cost of the wait is disk.
const ORPHAN_GRACE_DAYS: i64 = 7;

/// Collect the rows of every domain this instance has had no registration for
/// longer than `ORPHAN_GRACE_DAYS`, once per `cadence`, until shutdown.
///
/// The grace period is always supplied, which is the whole difference between
/// this and a person asking: an unattended sweep waits out the week, and
/// `doctor --fix` does not, because a person asking is the signal the week was
/// waiting for. Each tick is one call into
/// [`Engine::collect_orphaned_domains`] and never a loop of them: that call
/// stamps every registered domain, considers every unregistered one and
/// reports what it did, so a second call would only find what the first
/// already settled.
///
/// The first tick is not consumed, unlike the heartbeat's and the embed
/// tick's. Those two guard against racing startup work; this one races
/// nothing, and stamping early is the point: a domain that is never stamped
/// never ages, so an instance that is only ever up for minutes at a time must
/// still record that it saw its domains registered. A tick this early can
/// collect nothing a later one would not, because absence from the
/// configuration is what makes a candidate and that does not change while the
/// process starts.
///
/// The cadence is a parameter so a test can drive it fast; production passes
/// `ORPHAN_SWEEP`. Silent on a pass that collects nothing - the engine logs
/// one line per collection - and a failed pass is a warning, never fatal: the
/// next tick tries again.
///
/// A pass that collected nothing *by declining* is the one other thing worth
/// saying out loud, once. The engine declines when the configuration file
/// cannot be read, and a container configured entirely through
/// `CRYSTALLINE_DOMAIN_*` has no such file at all: there the sweep is inert
/// for the life of the process, and nothing says so short of somebody running
/// `doctor`. A read-only instance declines the removal half the same way, and
/// is told the same once. Once, because the alternative is the same sentence
/// every hour about a state that cannot change while the process runs.
pub async fn run_orphan_sweep(
    engine: Arc<Engine>,
    cadence: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(cadence);
    // The task's flag rather than a process-wide static: a daemon runs exactly
    // one sweep task, so this is once per process where it matters, and a test
    // that drives several sweeps still sees each one say its piece.
    let said = AtomicBool::new(false);
    loop {
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = ticker.tick() => {
                match engine
                    .collect_orphaned_domains(
                        Some(crystalline_core::time::days(ORPHAN_GRACE_DAYS)),
                        false,
                    )
                    .await
                {
                    Ok(report) => {
                        if let Some(why) = declined_sweep(&report) {
                            let line =
                                format!("the orphaned-row sweep collected nothing: {why}");
                            if first_time(&said) {
                                tracing::warn!("{line}");
                            } else {
                                tracing::debug!("{line}");
                            }
                        }
                    }
                    Err(err) => tracing::warn!("the orphaned-row sweep failed: {err}"),
                }
            }
        }
    }
}

/// Why a sweep pass declined, or `None` for a pass that ran.
///
/// The engine says so in the report's `skipped` sentence rather than in an
/// error, because declining is not a failure: a caller asking what is
/// collectable still gets an answer. Read through one function so the key this
/// depends on is named in one place.
fn declined_sweep(report: &Value) -> Option<&str> {
    report.get("skipped").and_then(Value::as_str)
}

/// Whether this is the first time the flag has been asked, flipping it as it
/// answers.
///
/// A [`std::sync::Once`] would say the same thing and could never be asked
/// twice in one test process, which is the whole of what there is to check
/// here: the first caller gets the warning and every later one does not.
fn first_time(flag: &AtomicBool) -> bool {
    !flag.swap(true, Ordering::Relaxed)
}

// --- shutdown + watcher helpers ---------------------------------------------

pub(crate) async fn wait_true(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// Resolve on the first stop signal, naming it for the shutdown's reason line.
async fn wait_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => return futures::future::pending().await,
        };
        let mut int = match signal(SignalKind::interrupt()) {
            Ok(s) => s,
            Err(_) => return futures::future::pending().await,
        };
        tokio::select! {
            _ = term.recv() => "SIGTERM",
            _ = int.recv() => "SIGINT",
        }
    }
    // A closed console window ends the process 5 s after its event, and so
    // does the end of the session. Without a listener it ends at once.
    #[cfg(windows)]
    {
        use tokio::signal::windows as console;
        macro_rules! listen {
            ($event:ident) => {
                async {
                    match console::$event() {
                        Ok(mut event) => event.recv().await,
                        Err(_) => futures::future::pending().await,
                    }
                }
            };
        }
        tokio::select! {
            _ = listen!(ctrl_c) => "Ctrl+C",
            _ = listen!(ctrl_break) => "Ctrl+Break",
            _ = listen!(ctrl_close) => "console closed",
            _ = listen!(ctrl_logoff) => "Windows sign-out",
            _ = listen!(ctrl_shutdown) => "Windows shutdown or restart",
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "Ctrl+C"
    }
}

/// The registered file domains as `(name, canonical root)` pairs for the
/// watcher. Virtual domains have no filesystem root, so they are never watched.
fn domain_roots(config: &GlobalConfig) -> Vec<(String, PathBuf)> {
    config
        .domains
        .iter()
        .filter_map(|(name, entry)| {
            let root = entry.file_path().filter(|_| !entry.is_virtual())?;
            let canonical = std::fs::canonicalize(&root).unwrap_or(root);
            Some((name.clone(), canonical))
        })
        .collect()
}

/// Cap on targeted dirty paths per domain per debounce flush before the batch
/// escalates to a full rescan: past this many distinct paths a full walk is the
/// cheaper way to reconcile, and the cap also bounds the memory one burst holds.
const MAX_DIRTY_PATHS: usize = 256;

/// A job run on its own task, at most one run at a time and at most one more
/// queued: a request while a run is going queues exactly one follow-up, and
/// further requests fold into it. The follow-up covers them all because the
/// job reads the state as it stands when it starts.
#[derive(Default)]
struct Coalesced {
    /// `(running, queued)`.
    state: std::sync::Mutex<(bool, bool)>,
}

impl Coalesced {
    /// Run `job` on a task of its own now, or queue one more run of it when a
    /// run is already going. Never waits.
    fn request<F, Fut>(self: &Arc<Self>, job: F)
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        {
            let mut state = self.state.lock().unwrap();
            if state.0 {
                state.1 = true;
                return;
            }
            state.0 = true;
        }
        let this = self.clone();
        tokio::spawn(async move {
            // A job that panics must not leave the slot marked running for
            // ever: the next request starts a fresh run.
            let _reset = ResetOnPanic(this.clone());
            loop {
                job().await;
                let again = {
                    let mut state = this.state.lock().unwrap();
                    if state.1 {
                        state.1 = false;
                        true
                    } else {
                        state.0 = false;
                        false
                    }
                };
                if !again {
                    break;
                }
            }
        });
    }
}

/// Frees a [`Coalesced`] slot when its task unwinds.
struct ResetOnPanic(Arc<Coalesced>);

impl Drop for ResetOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking()
            && let Ok(mut state) = self.0.state.lock()
        {
            *state = (false, false);
        }
    }
}

/// One domain's pending watcher work for a single debounce flush: a set of dirty
/// relative markdown paths, or `full` when the batch must fall back to a full
/// rescan.
///
/// `full` is the safety valve. The startup sync, a manual `crystalline sync` and
/// this full fallback all cover any watcher gap, so targeted mode only has to be
/// convergent, never perfect: anything the watcher cannot reduce to a clean
/// markdown path escalates here rather than risk a missed or wrong targeted
/// change. Once `full` is set the individual paths no longer matter, so they are
/// dropped to keep the set bounded.
#[derive(Debug, Default)]
struct DirtyPaths {
    paths: HashSet<String>,
    full: bool,
}

impl DirtyPaths {
    /// Escalate this domain to a full rescan for this flush.
    fn mark_full(&mut self) {
        self.full = true;
        self.paths.clear();
    }

    /// Add one dirty relative path, escalating to a full rescan once the batch
    /// grows past the cap.
    fn add(&mut self, rel: String) {
        if self.full {
            return;
        }
        self.paths.insert(rel);
        if self.paths.len() > MAX_DIRTY_PATHS {
            self.mark_full();
        }
    }
}

/// How one watcher event maps onto a domain: a clean relative markdown path to
/// target, a signal to escalate the whole domain to a full rescan, or nothing.
enum DirtyKind {
    /// A clean domain-relative markdown path to sync in the targeted pass.
    Path(String),
    /// Fall back to a full rescan of the domain (a directory event, an
    /// unresolvable relative path or an ambiguous deletion).
    Escalate,
    /// Not index-relevant (a hidden path or a live non-markdown file); ignore.
    Ignore,
}

/// Fold one debounce tick into the per-domain dirty map.
fn accumulate_tick(
    dirty: &mut HashMap<String, DirtyPaths>,
    tick: WatchTick,
    domains: &[(String, PathBuf)],
) {
    match tick {
        // A dropped-event / overflow signal: which paths were lost is unknown,
        // so reconcile every watched domain with a full rescan.
        WatchTick::Rescan => {
            for (name, _) in domains {
                dirty.entry(name.clone()).or_default().mark_full();
            }
        }
        WatchTick::Path(path) => {
            for (name, kind) in classify_event(&path, domains) {
                let entry = dirty.entry(name).or_default();
                match kind {
                    DirtyKind::Path(rel) => entry.add(rel),
                    DirtyKind::Escalate => entry.mark_full(),
                    DirtyKind::Ignore => {}
                }
            }
        }
    }
}

/// Classify one event path against the watched domains, then reduce the event to
/// a [`DirtyKind`] per matched domain. A path under no root yields nothing.
///
/// `domains` roots are already canonical (see [`domain_roots`]), so a raw prefix
/// match against the event path is tried first and needs no syscall. Only when
/// that finds nothing is the event path itself canonicalized and retried, which
/// still matches a root reached through a symlink.
fn classify_event(path: &Path, domains: &[(String, PathBuf)]) -> Vec<(String, DirtyKind)> {
    // Raw prefix match first (no syscall).
    let raw: Vec<(String, PathBuf)> = domains
        .iter()
        .filter(|(_, root)| path.starts_with(root))
        .map(|(name, root)| (name.clone(), root.clone()))
        .collect();
    let canonical;
    let (match_path, hits): (&Path, Vec<(String, PathBuf)>) = if !raw.is_empty() {
        (path, raw)
    } else {
        // Only when the raw check finds nothing is the event path canonicalized
        // and retried, which still matches a root reached through a symlink.
        canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let hits = domains
            .iter()
            .filter(|(_, root)| canonical.starts_with(root))
            .map(|(name, root)| (name.clone(), root.clone()))
            .collect();
        (canonical.as_path(), hits)
    };
    hits.into_iter()
        .map(|(name, root)| (name, classify_in_root(match_path, &root)))
        .collect()
}

/// Reduce one event path, already known to sit under `root`, to a [`DirtyKind`].
fn classify_in_root(path: &Path, root: &Path) -> DirtyKind {
    // A directory event (a create, a rename, a bulk delete) can hide markdown
    // children notify never reports individually, so fall back to a full rescan
    // rather than guess at the children.
    if path.is_dir() {
        return DirtyKind::Escalate;
    }
    let Some(rel) = clean_rel(root, path) else {
        // Not cleanly under this root (a `..` component or a non-UTF8 name once
        // the prefix matched): the safe side is a full rescan.
        return DirtyKind::Escalate;
    };
    // The watcher never looked at artifact folders, so a bare layout (no
    // MANIFEST read per event) answers what it answered for them. It has no
    // index to tell a pending switch from an effective one either, so it
    // classifies as if every domain's Reflection were in effect and lets the
    // targeted pass decide: `scan_paths` routes with the mode in effect, so
    // for a domain without a Reflection a path under `reflections/` wakes at
    // most one pass that finds an ordinary engram, as before, or nothing.
    let layout = crystalline_core::DomainLayout::bare(crystalline_core::ReflectionMode::Effective);
    let class = layout.classify(&rel);
    // A Reflection's pages, the pact, page pacts, threads and files are indexed, so a
    // change to one wakes a targeted pass, present or gone. The hidden
    // baseline and anything else in the folder are no rows; a vanished
    // `Other` path may have been a folder, so it escalates as every other
    // vanished non-markdown path does, unless it is hidden or an OKF
    // reserved name, which no walk ever reads. The hidden-segment test is
    // inline: a hidden path inside the folder arrives here as `Baseline` or
    // `Other`, never as `Hidden`.
    if let crystalline_core::PathClass::Reflection(file) = &class {
        use crystalline_core::reflection::ReflectionFile;
        return match file {
            ReflectionFile::Page(_)
            | ReflectionFile::Pact
            | ReflectionFile::PagePact { .. }
            | ReflectionFile::Threads { .. }
            | ReflectionFile::Asset(_) => DirtyKind::Path(rel),
            ReflectionFile::Baseline { .. } => DirtyKind::Ignore,
            // Markdown the folder holds as no page (`assets/notes.md`, an
            // upper-case `.MD`) is an engram while the domain keeps no
            // Reflection, so it wakes a pass as it always did.
            ReflectionFile::Other
                if crystalline_core::DomainLayout::bare(crystalline_core::ReflectionMode::Off)
                    .classify(&rel)
                    == crystalline_core::PathClass::Engram =>
            {
                DirtyKind::Path(rel)
            }
            ReflectionFile::Other
                if path.exists()
                    || crystalline_core::is_reserved_path(&rel)
                    || rel
                        .split('/')
                        .any(|s| s.starts_with('.') && s != "." && s != "..") =>
            {
                DirtyKind::Ignore
            }
            ReflectionFile::Other => DirtyKind::Escalate,
        };
    }
    // Hidden paths (dotfiles, anything under a dot-directory) are pruned by the
    // scan walk, so they never map to an engram, and the OKF reserved names are
    // never indexed (see the sync walk). `index.md` is generated by Crystalline
    // itself: ignoring both here keeps a regeneration from feeding the
    // dirty-path loop it would otherwise trigger.
    if matches!(
        class,
        crystalline_core::PathClass::Hidden | crystalline_core::PathClass::Reserved
    ) {
        return DirtyKind::Ignore;
    }
    let is_md = rel.to_lowercase().ends_with(".md");
    // Attachments are indexed too, so a file under the reserved `assets/`
    // folder is a targeted candidate exactly like an engram: without this a
    // `git pull` or a hand-dropped screenshot would wait for the next full
    // scan, since every other non-markdown file is ignored below. Only an
    // attachable name qualifies - the walk skips a disallowed extension, so
    // waking a pass for one would find nothing to do.
    // The folder is matched case-insensitively, as the walk and the engine's
    // refusals match it: on APFS and NTFS a directory differing only in case is
    // the same directory, and the targeted pass folds the path back to the one
    // spelling rows are keyed by.
    let is_asset = class == crystalline_core::PathClass::EngramAsset
        && crystalline_core::asset_mime(&rel).is_some();
    if path.exists() {
        // An existing non-markdown regular file is never indexed (directories
        // were escalated above), so ignore it; a markdown file or an
        // allowlisted attachment is a targeted candidate, resolved against the
        // stamps and the attachment rows by scan_paths.
        if is_md || is_asset {
            DirtyKind::Path(rel)
        } else {
            DirtyKind::Ignore
        }
    } else if is_md || is_asset {
        // A vanished markdown file or attachment is a targeted delete
        // candidate.
        DirtyKind::Path(rel)
    } else {
        // A vanished non-markdown path is ambiguous - it may have been a
        // directory whose markdown children notify never reported - so escalate
        // to a full rescan, the convergent safe side.
        DirtyKind::Escalate
    }
}

/// The domain-relative path of `path` under `root`, joined with `/` to match the
/// stamp keys, or `None` when the path is the root itself or holds any non-normal
/// component (`..`, a prefix), which must escalate instead.
fn clean_rel(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

// --- config + path resolution -----------------------------------------------

/// Resolve the HTTP bind address from the flag then the config.
///
/// The endpoint is ON by default, at [`DEFAULT_HTTP_ADDR`]: a daemon nobody
/// configured still serves the web UI, the JSON API and MCP over loopback, which
/// is what makes the UI zero-config. `serve --http off` wins over everything, and
/// `service.http: false` (or `CRYSTALLINE_SERVICE_HTTP=false`) is the config-file
/// opt-out; every other spelling names an address or asks for the default one.
pub(crate) fn resolve_http(flag: Option<&str>, config: &GlobalConfig) -> Option<String> {
    if let Some(f) = flag {
        let f = f.trim();
        return match f {
            "" | "true" | "on" => Some(DEFAULT_HTTP_ADDR.to_string()),
            "false" | "off" => None,
            addr => Some(addr.to_string()),
        };
    }
    // Explicitly on, and unset, are the same answer: the loopback default.
    config.configured_http()
}

/// The effective `auth.mcp` for an HTTP endpoint that binds `http` (`None`:
/// no HTTP endpoint): `auth.mcp` when set, else on exactly when other
/// machines can reach the server: `http` is not loopback, or
/// `service.public_url` names another host (a reverse proxy in front).
/// Resolved once per start from the address the endpoint actually binds and
/// pinned on the engine, which every other reader asks.
fn resolve_mcp_auth(config: &GlobalConfig, http: Option<&str>) -> McpAuth {
    McpAuth::resolve_published(config.auth_mcp_setting(), http, config.service_public_url())
}

/// Say at start what MCP sign-in is on a reachable bind: the WARN for an
/// explicit `auth.mcp: false` ([`open_mcp_warning`]), or one INFO line when
/// sign-in is on there ([`mcp_sign_in_line`]), with `source` saying whether
/// it was set or is the default. An operator who upgraded and now sees 401s
/// finds the reason in the log.
fn announce_mcp_auth(mcp: &McpAuth) {
    let Some(addr) = mcp.http.as_deref() else {
        return;
    };
    let warning = match &mcp.published {
        Some(host) if !mcp.listens_on_network() => published_mcp_warning(host, mcp.on),
        _ => open_mcp_warning(addr, mcp.on),
    };
    if let Some(line) = warning {
        tracing::warn!("{line}");
    }
    if let Some(line) = mcp_sign_in_line(mcp) {
        tracing::info!(source = mcp.source(), "{line}");
    }
}

/// The INFO line for MCP sign-in on a server other machines can reach: by
/// its bind, or else by the host of its public URL (only the host, never the
/// full URL). `None` on loopback with no public URL, without HTTP and with
/// sign-in off.
fn mcp_sign_in_line(mcp: &McpAuth) -> Option<String> {
    let addr = mcp.http.as_deref()?;
    if !mcp.on {
        return None;
    }
    if mcp.listens_on_network() {
        return Some(format!(
            "MCP sign-in is on because this server listens on {addr}"
        ));
    }
    mcp.published
        .as_deref()
        .map(|host| format!("MCP sign-in is on because this server is published at {host}"))
}

/// Resolve the HTTP `Host` allow-list from the flag then the config. The
/// repeatable `--allowed-host` flag wins over the comma-separated
/// `service.allowed_hosts` setting; both normalize the same way. An empty
/// result means loopback-only (the secure default).
fn resolve_allowed_hosts(flag: &[String], config: &GlobalConfig) -> Vec<String> {
    let split = |entries: &[String]| -> Vec<String> {
        entries
            .iter()
            .flat_map(|s| crate::settings::parse_allowed_hosts(s))
            .collect()
    };
    if !flag.is_empty() {
        return split(flag);
    }
    config
        .service
        .as_ref()
        .and_then(|s| s.allowed_hosts.as_deref())
        .map(split)
        .unwrap_or_default()
}

/// The startup notice for an exposure flag that contradicts configuration.
///
/// `None` when the flag asks for exactly what configuration already resolves
/// to, because only a *difference* is worth a line: a container whose command
/// repeats its own configured address would otherwise print this on every
/// start.
///
/// **A notice, never a refusal.** A one-off `serve` on a different port is a
/// real thing to want, and the flags keep winning for the invocation that
/// passes them. What this says is the thing the 2026-09-10 outage turned on:
/// a flag configures one process, while every other daemon on the machine -
/// an autostarted one included - binds whatever configuration says.
///
/// One template, two keys, so the verb comes from the caller: an address is
/// *bound* and a `Host` allow-list is *accepted*, and a line that told an
/// operator their serve "binds muthur.lan" would be describing something the
/// daemon does not do. `asked` is the whole opening clause, verb included
/// ("binds 0.0.0.0:7411", "turns the HTTP endpoint off", "accepts the Host
/// values muthur.lan"), because one value does not take the key's verb at all:
/// `--http off` asks for no endpoint, and "binds off" describes nothing. `verb`
/// repeats the key's verb for the other daemons ("binds", "accepts"); the
/// repo's own wording for an allow-list lives in `lock_held_message`, in
/// `instance.rs`.
fn exposure_override_notice(
    key: &str,
    asked: &str,
    verb: &str,
    from_flag: &str,
    from_config: &str,
    set_value: &str,
) -> Option<String> {
    (from_flag != from_config).then(|| {
        format!(
            "this serve {asked} because a flag asked for it, for this invocation only. {key} says \
             {from_config}, and that is what every other daemon on this machine {verb}, including \
             one a connecting agent starts. Make it the machine's answer with: crystalline config \
             set {key} {set_value}"
        )
    })
}

/// The startup warning for a daemon that serves MCP over HTTP with no sign-in
/// on an address other machines can reach: `auth.mcp` off and a bind that is
/// not loopback. Since 0.40.0 an unset `auth.mcp` is on there, so only an
/// explicit `false` gets here. `None` otherwise.
///
/// A warning, not a refusal: a trusted network is a real reason to keep the
/// open tier. What the line does is say out
/// loud, at every start, what that default means, because the one guard in
/// front of the open tier (the `Host` allow-list) stops a browser and nothing
/// else. Loopback is read with [`bind_is_loopback`], the same question the
/// setup token asks.
fn open_mcp_warning(addr: &str, auth_mcp: bool) -> Option<String> {
    if auth_mcp || bind_is_loopback(addr) {
        return None;
    }
    Some(format!(
        "the HTTP endpoint binds {addr}, which other machines can reach, and auth.mcp is off \
         because it is set to false. Any client that reaches this port is served over MCP with \
         no sign-in: it can read and change every shared domain, register folders and change \
         settings. The Host allow-list is not access control. Turn sign-in on with \
         crystalline config unset auth.mcp (or CRYSTALLINE_AUTH_MCP=true), then give each agent \
         a token with crystalline users mcp-token <name>"
    ))
}

/// The startup warning for a daemon that binds loopback behind a reverse
/// proxy (`service.public_url` names `host`, another machine) with
/// `auth.mcp` set to false. `None` while sign-in is on.
fn published_mcp_warning(host: &str, auth_mcp: bool) -> Option<String> {
    (!auth_mcp).then(|| {
        format!(
            "this server is published at {host} through service.public_url, and auth.mcp is off \
             because it is set to false. Any client that reaches that address is served over MCP \
             with no sign-in: it can read and change every shared domain, register folders and \
             change settings. Turn sign-in on with crystalline config unset auth.mcp (or \
             CRYSTALLINE_AUTH_MCP=true), then give each agent a token with crystalline users \
             mcp-token <name>"
        )
    })
}

/// Render an HTTP resolution for the notice above: an address, or the words
/// for a closed endpoint. Not the bare word "off", which reads as a value the
/// other daemons bind ("that is what every other daemon on this machine
/// binds") rather than as the absence it is.
fn describe_http(resolved: Option<&String>) -> String {
    resolved
        .map(|a| a.to_string())
        .unwrap_or_else(|| "no HTTP endpoint".to_string())
}

/// What this invocation did about the endpoint, as the clause that opens the
/// notice. An address is bound; a closed endpoint is turned off, because
/// nothing is bound when there is no endpoint to bind.
fn http_clause(resolved: Option<&String>) -> String {
    match resolved {
        Some(addr) => format!("binds {addr}"),
        None => "turns the HTTP endpoint off".to_string(),
    }
}

/// Render a `Host` allow-list for the notice above. Empty is loopback only,
/// which is the secure default rather than an absence.
fn describe_hosts(hosts: &[String]) -> String {
    if hosts.is_empty() {
        "loopback only".to_string()
    } else {
        hosts.join(", ")
    }
}

/// Build the streamable-HTTP config, applying the DNS-rebinding `Host` and
/// `Origin` guards and dropping the SSE priming frame. Both lists come from
/// `crate::rest::host_guard`, the resolver the JSON API's own `Host` guard
/// reads: loopback, the configured hosts and the host of `service.public_url`
/// (an empty `allowed_hosts` is therefore loopback only, rmcp's own default,
/// plus that host), while a single `*` turns both guards off.
///
/// The `Origin` guard is rmcp's: a request that carries an `Origin` must name
/// one of the allowed hosts, over `http` or `https`; a request without one,
/// which is every client that is not a browser, is not affected.
///
/// The priming frame (SEP-1699: an empty `data:` event carrying only an `id:`
/// and a `retry:` reconnection hint, sent ahead of the real JSON-RPC response)
/// is dropped unconditionally by clearing `sse_retry`. Strict SSE parsers -
/// AWS Bedrock AgentCore Gateway among them - reject the optional `retry:`
/// field and the empty `data:` line outright, breaking every tool call behind
/// such a gateway. The MCP Python SDK never emits it, so a single-`data:`-event
/// stream is the compatibility baseline the ecosystem already assumes; the
/// reconnection hint itself is worthless for the sub-second request/response
/// streams this server produces.
///
/// Two further settings are spelled out rather than inherited.
///
/// `legacy_session_mode` is rmcp's own default (`tower.rs:169`), written down
/// so an upstream flip cannot silently take the `Mcp-Session-Id` routing away
/// from every client that speaks a revision below 2026-07-28 - the only branch
/// that inserts that header (`tower.rs:1911`).
///
/// The body limit is a **new refusal boundary**, not a default being pinned.
/// rmcp 2.2.0 had no limit at all: its `expect_json(body)` collected the whole
/// body unbounded and `max_request_body_bytes` did not exist. rmcp 3.1.2
/// introduces the cap and defaults it to 4 MiB
/// (`DEFAULT_MAX_REQUEST_BODY_BYTES`, `tower.rs:55`), which would start
/// refusing engram writes that succeed today: bodies of 2.5 MB and 8.8 MB are
/// documented in this project's own corpus. So we pick the number, and we pick
/// [`crate::rest::MAX_TOOL_BODY_BYTES`] (15 MiB), read from that constant
/// rather than spelled again here: the REST API's 10 MiB plus room for a
/// 10 MiB file an agent uploads as base64 (13,981,016 bytes) and the
/// JSON-RPC envelope. A text write between 10 and 15 MiB is served here and
/// refused by REST, a deliberate difference. A body past it is refused with
/// `413 Payload Too Large: request body exceeds {max} bytes` before any
/// handler runs.
fn http_config(
    allowed_hosts: &[String],
    public_url: Option<&str>,
) -> rmcp::transport::streamable_http_server::tower::StreamableHttpServerConfig {
    use crate::rest::host_guard::{effective_hosts, mcp_allowed_origins};
    use rmcp::transport::streamable_http_server::tower::StreamableHttpServerConfig;
    let base = StreamableHttpServerConfig::default()
        .with_sse_retry(None)
        .with_legacy_session_mode(true)
        .with_max_request_body_bytes(crate::rest::MAX_TOOL_BODY_BYTES);
    match (
        effective_hosts(allowed_hosts, public_url),
        mcp_allowed_origins(allowed_hosts, public_url),
    ) {
        (Some(hosts), Some(origins)) => base
            .with_allowed_hosts(hosts)
            .with_allowed_origins(origins)
            .enforce_origin_validation(),
        _ => base.disable_allowed_hosts().disable_allowed_origins(),
    }
}

pub(crate) fn resolve_db(db: Option<&Path>) -> anyhow::Result<PathBuf> {
    match db {
        Some(p) => Ok(p.to_path_buf()),
        None => Ok(config::index_db_path()?),
    }
}

/// How long a daemon that holds ownership waits for the index database to come
/// free before it gives up.
///
/// A predecessor removes its ownership record before the index lock goes, so a
/// successor can take ownership while the file is still held. From this
/// release on that gap is the few instructions between [`Departure`] removing
/// the files and the process exiting, which is when the kernel drops the index
/// lock, and that holds for a shutdown its watchdog ends too. Older daemons
/// are why the wait is still ten seconds and not a moment: they
/// removed the record first and then waited for their runtime to wind down,
/// which on a loaded CI runner was long enough for a successor to fail
/// outright, and they are what an upgrade meets. A holder that is not leaving
/// still fails the start, as before, and says who holds it.
const STORE_LOCK_WAIT: Duration = Duration::from_secs(10);

/// How often the owner asks again while it waits.
const STORE_LOCK_POLL: Duration = Duration::from_millis(50);

/// The store open, for the one caller that holds the ownership lock.
///
/// Holding ownership is what makes waiting correct. Another process on the
/// index file at that point is either a predecessor that has already given up
/// ownership and is on its way out, or a short daemonless command, and either
/// lets go by itself. A predecessor of this version is gone within moments of
/// giving up ownership (see [`Departure`]); an older one may still be winding
/// down its runtime, and the retry is kept for it. Every other caller of
/// `crystalline_index::open_store` fails fast, which is right for them: they hold nothing, and
/// the answer they need is who does.
async fn open_store_as_owner(
    cfg: &GlobalConfig,
    db: Option<&Path>,
) -> anyhow::Result<Arc<StoreLock<dyn Store>>> {
    let database = cfg.database();
    Ok(retry_while_locked(STORE_LOCK_WAIT, STORE_LOCK_POLL, || {
        crystalline_index::open_store(&database, db, false)
    })
    .await?)
}

/// Run `open` until it succeeds, fails for a reason other than another process
/// holding the file, or `budget` has passed. The last lock failure is what a
/// spent budget returns, so the caller's message about the holder is unchanged.
async fn retry_while_locked<T, F, Fut>(
    budget: Duration,
    poll: Duration,
    mut open: F,
) -> crystalline_index::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = crystalline_index::Result<T>>,
{
    let start = tokio::time::Instant::now();
    let mut waited = false;
    loop {
        match open().await {
            Ok(value) => {
                if waited {
                    tracing::info!(
                        waited_ms = start.elapsed().as_millis() as u64,
                        "the index database came free; a previous daemon had not yet let go of it"
                    );
                }
                return Ok(value);
            }
            Err(err) if err.is_locked_by_another_process() && start.elapsed() < budget => {
                if !waited {
                    tracing::info!(
                        "the index database is still held by another process; waiting up to {budget:?} for it to let go"
                    );
                    waited = true;
                }
                tokio::time::sleep(poll).await;
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    /// A base path the document moves is said at the start, with both
    /// paths; the same path is not.
    #[test]
    fn a_moved_base_path_is_said_at_the_start() {
        use crystalline_core::base::BasePath;
        let root = BasePath::parse("/").unwrap();
        let kb = BasePath::parse("/crystalline").unwrap();
        assert_eq!(super::base_path_moved_warning(&kb, &kb), None);
        assert_eq!(super::base_path_moved_warning(&root, &root), None);
        let line = super::base_path_moved_warning(&root, &kb).unwrap();
        assert!(
            line.starts_with(
                "the configuration in the database sets service.public_url with the base path /crystalline, but config.yaml and the environment give /;"
            ),
            "{line}"
        );
        let line = super::base_path_moved_warning(&kb, &root).unwrap();
        assert!(
            line.contains("base path /, but config.yaml and the environment give /crystalline"),
            "{line}"
        );
    }

    use super::*;

    /// The stop may not wait for a free blocking thread: with none left the
    /// last metrics never start to be sent.
    #[test]
    fn the_wait_for_the_last_metrics_ends_when_every_blocking_thread_is_busy() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            // Long, so a machine under load still starts the thread in time.
            let wait = Duration::from_secs(60);
            assert!(last_metrics_ended(|| true, wait).await);
            assert!(!last_metrics_ended(|| false, wait).await);

            let wait = Duration::from_millis(50);
            let (free, busy) = std::sync::mpsc::channel::<()>();
            tokio::task::spawn_blocking(move || busy.recv());
            let ended = last_metrics_ended(|| true, wait);
            let ended = tokio::time::timeout(Duration::from_secs(5), ended).await;
            drop(free);
            assert_eq!(ended, Ok(false));
        });
    }

    /// A domain the watcher already watches, handed to it again because
    /// this daemon took its lock back from another instance, gets one
    /// catch-up sync: what changed on disk while another host held it was
    /// never walked here, and its watch saw nothing new.
    #[tokio::test]
    async fn a_domain_taken_back_gets_a_catch_up_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("a.md"),
            "---\ntype: engram\ntitle: A\npermalink: a\nstatus: stable\n---\n\n# A\n",
        )
        .unwrap();
        let mut cfg = crystalline_core::config::GlobalConfig::default();
        cfg.domains.insert(
            "eng".to_string(),
            crystalline_core::config::DomainEntry::file(root.clone()),
        );
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let (watch_tx, watch_rx) = tokio::sync::mpsc::unbounded_channel();
        let engine = Arc::new(
            Engine::new(
                Arc::new(crystalline_index::StoreLock::new(store)),
                cfg,
                None,
                Some(tmp.path().join("config.yaml")),
            )
            .with_instance_id("this-machine".to_string())
            .with_watch_channel(watch_tx.clone()),
        );
        let (stop, stopped) = watch::channel(false);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let watcher = tokio::spawn(run_watcher(
            engine.clone(),
            vec![("eng".to_string(), root.clone())],
            false,
            stopped,
            watch_rx,
            ready_tx,
        ));
        ready_rx.await.unwrap();
        let indexed = || async {
            let store = engine.store();
            let store = store.lock().await;
            match store.domain_id("eng").await.unwrap() {
                Some(id) => store.file_stamps(id).await.unwrap().contains_key("a.md"),
                None => false,
            }
        };
        assert!(!indexed().await, "arming a watch walks nothing");
        watch_tx
            .send(WatchEvent::Add("eng".to_string(), root.clone()))
            .unwrap();
        let mut walked = false;
        for _ in 0..100 {
            if indexed().await {
                walked = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = stop.send(true);
        let _ = watcher.await;
        assert!(walked, "the domain taken back is walked once");
    }

    /// The name adoption waits for `domain_admin`, which a registration holds
    /// across a whole download. The look goes on meanwhile.
    #[tokio::test]
    async fn a_long_registration_holds_up_no_look() {
        use crystalline_core::config::{self, DomainEntry, GlobalConfig};
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        config::save_yaml(&path, &GlobalConfig::default()).unwrap();
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Arc::new(Engine::new(
            Arc::new(crystalline_index::StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            Some(path.clone()),
        ));
        let (stop, stopped) = watch::channel(false);
        let looking = tokio::spawn(run_config_look(
            engine.clone(),
            engine.start_config_look(),
            Duration::from_millis(20),
            stopped,
        ));
        let registration = engine.domain_admin().await;
        for name in ["one", "two"] {
            let root = tmp.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("a.md"),
                "---\ntype: engram\ntitle: A\nstatus: stable\n---\n\n# A\n",
            )
            .unwrap();
            let mut cfg: GlobalConfig = config::load_yaml(&path).unwrap();
            cfg.domains
                .insert(name.to_string(), DomainEntry::file(root));
            config::save_yaml(&path, &cfg).unwrap();
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                {
                    let store = engine.store();
                    let store = store.lock().await;
                    if let Some(id) = store.domain_id(name).await.unwrap()
                        && store.file_stamps(id).await.unwrap().contains_key("a.md")
                    {
                        break;
                    }
                }
                assert!(Instant::now() < deadline, "'{name}' is never served");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        drop(registration);
        let _ = stop.send(true);
        looking.await.unwrap();
    }

    /// A domain whose folder could not be watched is armed by the next `Add`:
    /// a file written there afterwards is indexed with no one asking.
    #[tokio::test]
    async fn a_folder_that_could_not_be_watched_is_armed_by_the_next_add() {
        #[derive(Clone, Default)]
        struct Log(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Log {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Log {
            fn text(&self) -> String {
                String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
            }
        }
        let log = Log::default();
        let sink = log.clone();
        // This thread runs the watcher too, so its lines land here.
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || sink.clone())
                .finish(),
        );
        let tmp = tempfile::tempdir().unwrap();
        // Events name the real path, as a registered folder does.
        let root = std::fs::canonicalize(tmp.path()).unwrap().join("eng");
        let mut cfg = crystalline_core::config::GlobalConfig::default();
        cfg.domains.insert(
            "eng".to_string(),
            crystalline_core::config::DomainEntry::file(root.clone()),
        );
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let (watch_tx, watch_rx) = tokio::sync::mpsc::unbounded_channel();
        let engine = Arc::new(Engine::new(
            Arc::new(crystalline_index::StoreLock::new(store)),
            cfg,
            None,
            Some(tmp.path().join("config.yaml")),
        ));
        let (stop, stopped) = watch::channel(false);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let watcher = tokio::spawn(run_watcher(
            engine.clone(),
            Vec::new(),
            false,
            stopped,
            watch_rx,
            ready_tx,
        ));
        ready_rx.await.unwrap();
        let indexed = async |file: &str| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while Instant::now() < deadline {
                {
                    let store = engine.store();
                    let store = store.lock().await;
                    if let Some(id) = store.domain_id("eng").await.unwrap()
                        && store.file_stamps(id).await.unwrap().contains_key(file)
                    {
                        return true;
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        };
        let engram = |title: &str| {
            format!("---\ntype: engram\ntitle: {title}\nstatus: stable\n---\n\n# {title}\n")
        };
        let add = || {
            watch_tx
                .send(WatchEvent::Add("eng".to_string(), root.clone()))
                .unwrap()
        };
        add();
        // The folder may only appear after the first `Add` was handled.
        let deadline = Instant::now() + Duration::from_secs(60);
        while !log.text().contains("could not watch new domain 'eng'") {
            assert!(Instant::now() < deadline, "the first add fails to watch");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.md"), engram("A")).unwrap();
        add();
        assert!(indexed("a.md").await, "the second add walks the folder");
        std::fs::write(root.join("b.md"), engram("B")).unwrap();
        assert!(indexed("b.md").await, "and its watch is live");
        let _ = stop.send(true);
        let _ = watcher.await;
    }

    /// The default filter quiets the model download library's crates, which
    /// log every transfer step at info (dozens of lines a second during a
    /// download), and keeps the daemon's own info lines and the library's
    /// warnings. The targets are the ones a real download wrote to
    /// daemon.log; `xet` matches each of them as a prefix.
    #[test]
    fn the_default_log_filter_keeps_xet_at_warn() {
        #[derive(Clone, Default)]
        struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Captured {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .with_env_filter(tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "crystalline_service::daemon", "own info line");
            tracing::info!(target: "xet::xet_session::session", "xet session info");
            tracing::info!(target: "xet_client::common::http_client", "xet client info");
            tracing::info!(target: "xet_data::file_reconstruction::run_state", "xet data info");
            tracing::info!(target: "xet_runtime::error_printer", "xet runtime info");
            tracing::info!(target: "xet_core_structures::x", "xet structures info");
            tracing::warn!(target: "xet_client::cas_client::retry_wrapper", "xet warning");
        });
        let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("own info line"), "{text}");
        assert!(text.contains("xet warning"), "{text}");
        for quiet in [
            "xet session info",
            "xet client info",
            "xet data info",
            "xet runtime info",
            "xet structures info",
        ] {
            assert!(!text.contains(quiet), "{quiet} passed the filter: {text}");
        }
    }

    /// The default filter drops the MCP library's info lines (one session
    /// start, end and handshake after another while an agent works) and keeps
    /// its warnings and the daemon's own info lines. The targets are the ones
    /// rmcp writes those lines under.
    #[test]
    fn the_default_log_filter_keeps_rmcp_at_warn() {
        #[derive(Clone, Default)]
        struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Captured {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .with_env_filter(tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "crystalline_service::mcp", "own info line");
            tracing::info!(target: "rmcp::service", "Service started as server");
            tracing::info!(target: "rmcp::service", "input stream terminated");
            tracing::info!(
                target: "rmcp::transport::streamable_http_server::session::local",
                "create new session"
            );
            tracing::warn!(target: "rmcp::service", "rmcp warning");
        });
        let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("own info line"), "{text}");
        assert!(text.contains("rmcp warning"), "{text}");
        for quiet in [
            "Service started as server",
            "input stream terminated",
            "create new session",
        ] {
            assert!(!text.contains(quiet), "{quiet} passed the filter: {text}");
        }
    }

    /// The one `ready` line names what an operator asks first: the version,
    /// the backend, the embedding provider and model, the sign-in modes in
    /// effect, the GitHub mode, read-only, the HTTP address and the domain
    /// count, all as fields.
    #[test]
    fn the_ready_line_names_the_effective_setup() {
        #[derive(Clone, Default)]
        struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Captured {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let quiet = GlobalConfig::default();
        let facts = ready_facts(
            &quiet,
            &McpAuth::resolve(None, None),
            false,
            false,
            None,
            42,
            Duration::from_millis(1500),
        );
        assert_eq!(facts.backend, "turso");
        assert_eq!(
            facts.embedding,
            format!("local:{}", crystalline_index::embed::DEFAULT_MODEL_ID)
        );
        assert_eq!(facts.auth, "none");
        assert_eq!(facts.github, "off");
        assert_eq!(facts.http, "off");
        assert_eq!(facts.domains, 0);

        let mut shared: GlobalConfig = serde_yaml_ng::from_str(
            "embeddings:\n  provider: openai-compatible\n  model: text-embed-3\n  endpoint: http://e.test\n\
             github:\n  enabled: true\n\
             auth:\n  oauth: true\n  oidc:\n    issuer: https://idp.test\n",
        )
        .unwrap();
        shared.domains.insert(
            "eng".to_string(),
            serde_yaml_ng::from_str("path: /tmp/eng").unwrap(),
        );
        // Nobody set `auth.mcp`: the reachable bind turns it on.
        let facts = ready_facts(
            &shared,
            &McpAuth::resolve(None, Some("0.0.0.0:7411")),
            true,
            true,
            Some("0.0.0.0:7411"),
            42,
            Duration::from_millis(1500),
        );
        assert_eq!(facts.embedding, "openai-compatible:text-embed-3");
        assert_eq!(facts.auth, "mcp,oauth,oidc");
        assert_eq!(facts.github, "app");
        assert_eq!(facts.http, "0.0.0.0:7411");
        assert_eq!(facts.domains, 1);
        assert!(facts.read_only);
        let token = ready_facts(
            &shared,
            &McpAuth::resolve(Some(true), None),
            false,
            false,
            None,
            42,
            Duration::ZERO,
        );
        assert_eq!(token.github, "token");

        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || log_ready(&facts, 3));
        let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains(" INFO "), "{text}");
        assert!(text.contains(" ready "), "{text}");
        for field in [
            format!("version=\"{}\"", env!("CARGO_PKG_VERSION")),
            "pid=42".to_string(),
            "backend=\"turso\"".to_string(),
            "embedding=\"openai-compatible:text-embed-3\"".to_string(),
            "auth=\"mcp,oauth,oidc\"".to_string(),
            "github=\"app\"".to_string(),
            "read_only=true".to_string(),
            "http=\"0.0.0.0:7411\"".to_string(),
            "domains=1".to_string(),
            "elapsed=1.5s".to_string(),
            "workers=3".to_string(),
        ] {
            assert!(text.contains(&field), "{field} missing: {text}");
        }
    }

    #[test]
    fn exit_codes_are_distinct() {
        assert_ne!(EXIT_FENCED, crate::EXIT_LOCK_HELD);
        for code in [EXIT_FENCED, crate::EXIT_LOCK_HELD] {
            assert!(![0, 1, 2].contains(&code));
        }
    }

    async fn get_status(router: &axum::Router, path: &str) -> (u16, String) {
        use tower_service::Service;
        let response = router
            .clone()
            .call(
                axum::http::Request::get(path)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    fn probe_router() -> axum::Router {
        axum::Router::new()
            .route("/health", axum::routing::get(health))
            .route("/ready", axum::routing::get(ready))
    }

    #[tokio::test]
    async fn ready_and_health_answer_under_the_base_path() {
        let _globals = PROCESS_STATE_LOCK.lock().await;
        set_ready(true);
        let wrapped = under_base_path(
            probe_router(),
            crystalline_core::base::BasePath::parse("/crystalline").unwrap(),
        );
        assert_eq!(get_status(&wrapped, "/crystalline/ready").await.0, 200);
        assert_eq!(get_status(&wrapped, "/crystalline/health").await.0, 200);
    }

    #[tokio::test]
    async fn health_reports_role_active_on_turso() {
        let _globals = PROCESS_STATE_LOCK.lock().await;
        set_role(Role::Active);
        let (status, body) = get_status(&probe_router(), "/health").await;
        assert_eq!(status, 200);
        let json: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["status"], "ok");
        assert_eq!(json["role"], "active");
    }

    /// `/ready` answers 503 until the full router serves and again once the
    /// endpoint stopped: a standby, a start still opening the store and a
    /// stopped endpoint are all not ready.
    #[tokio::test]
    async fn ready_answers_503_while_not_ready() {
        let _globals = PROCESS_STATE_LOCK.lock().await;
        set_ready(false);
        assert_eq!(get_status(&probe_router(), "/ready").await.0, 503);
        set_ready(true);
        assert_eq!(get_status(&probe_router(), "/ready").await.0, 200);
        set_ready(false);
    }

    /// The endpoint that stops turns `/ready` back to 503.
    #[tokio::test]
    async fn a_stopped_endpoint_is_not_ready() {
        let _globals = PROCESS_STATE_LOCK.lock().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (stop, rx) = watch::channel(false);
        let served = tokio::spawn(run_http(listener, probe_router(), rx));
        tokio::task::yield_now().await;
        stop.send_replace(true);
        served.await.unwrap().unwrap();
        assert_eq!(get_status(&probe_router(), "/ready").await.0, 503);
    }

    #[tokio::test]
    async fn http_slot_swaps_router_without_rebind() {
        use tower_service::Service;
        let first = axum::Router::new().route("/x", axum::routing::get(|| async { "one" }));
        let second = axum::Router::new().route("/x", axum::routing::get(|| async { "two" }));
        let slot = HttpSlot::new(first);
        let mut service = slot.clone();
        let request = || {
            axum::http::Request::get("/x")
                .body(axum::body::Body::empty())
                .unwrap()
        };
        let body = |r: axum::response::Response| async move {
            axum::body::to_bytes(r.into_body(), 16).await.unwrap()
        };
        assert_eq!(
            &body(service.call(request()).await.unwrap()).await[..],
            b"one"
        );
        slot.swap(second);
        assert_eq!(
            &body(service.call(request()).await.unwrap()).await[..],
            b"two"
        );
    }

    /// The bare `/crystalline` prefix is stripped. MCP is the router's
    /// fallback, so a test that only checks that `/crystalline` reaches MCP
    /// passes with or without the strip. A fallback that answers the path it
    /// saw tells the two apart: the bare prefix arrives as `/`, a look-alike
    /// unchanged.
    #[tokio::test]
    async fn the_bare_prefix_reaches_the_fallback_as_the_root() {
        use tower_service::Service;
        let router = axum::Router::new()
            .route("/health", axum::routing::get(|| async { "health" }))
            .fallback(|uri: axum::http::Uri| async move { uri.path().to_string() });
        let wrapped = under_base_path(
            router,
            crystalline_core::base::BasePath::parse("/crystalline").unwrap(),
        );
        for (sent, seen) in [
            ("/crystalline", "/"),
            ("/crystalline/", "/"),
            ("/crystalline/health", "health"),
            ("/crystallinex", "/crystallinex"),
        ] {
            let response = wrapped
                .clone()
                .call(
                    axum::http::Request::get(sent)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            assert_eq!(std::str::from_utf8(&body).unwrap(), seen, "{sent}");
        }
    }

    /// The sign-in settle never spends what the watchdog keeps for the end
    /// of a departure: at most half the deadline, and always the margin
    /// short of what is left, down to nothing once the store took it all.
    #[test]
    fn the_sign_in_settle_never_reaches_the_watchdog() {
        let deadline = SHUTDOWN_DEADLINE;
        assert_eq!(settle_budget(deadline, Duration::ZERO), deadline / 2);
        assert_eq!(
            settle_budget(deadline, Duration::from_secs(7)),
            Duration::from_secs(1)
        );
        assert_eq!(
            settle_budget(deadline, Duration::from_secs(9)),
            Duration::ZERO
        );
        assert_eq!(settle_budget(deadline, deadline * 2), Duration::ZERO);
        for ms in (0..10_000).step_by(250) {
            let elapsed = Duration::from_millis(ms);
            let end = elapsed + settle_budget(deadline, elapsed);
            assert!(
                end + SETTLE_MARGIN <= deadline || settle_budget(deadline, elapsed).is_zero(),
                "{elapsed:?}"
            );
        }
    }

    /// Both handshake tokens parse to their gate, the verified one wins when
    /// both arrive, and a bare line or an unknown option serves everything.
    #[test]
    fn the_handshake_options_parse_to_the_harness_gate() {
        use crate::instance::HarnessGate;
        use crystalline_core::SkillDelivery;
        let verified = HarnessGate {
            hook_installed: true,
            onboarding_verified: true,
            unattended: false,
            run_domain: None,
            run_loop: None,
            skill_delivery: Some(SkillDelivery::Files),
            skills_mcp_off: false,
        };
        let conditional = HarnessGate {
            hook_installed: true,
            onboarding_verified: false,
            unattended: false,
            run_domain: None,
            run_loop: None,
            skill_delivery: None,
            skills_mcp_off: false,
        };
        assert_eq!(
            harness_gate_from_options(&["skills=off"]),
            verified,
            "an old bridge's verified line means files"
        );
        assert_eq!(
            harness_gate_from_options(&["routing=conditional"]),
            conditional
        );
        assert_eq!(
            harness_gate_from_options(&["routing=conditional", "skills=off"]),
            verified
        );
        assert_eq!(harness_gate_from_options(&[]), HarnessGate::default());
        assert_eq!(
            harness_gate_from_options(&["future=1"]),
            HarnessGate::default()
        );
        // The unattended mark travels beside the harness tokens.
        let marked = harness_gate_from_options(&["skills=off", "unattended"]);
        assert!(marked.unattended && marked.verified());
        assert!(harness_gate_from_options(&["unattended"]).unattended);
        assert!(!harness_gate_from_options(&["skills=off"]).unattended);
        assert_eq!(
            harness_gate_from_options(&["unattended", "domain=eng"]).run_domain,
            Some("eng".to_string())
        );
        // The loop travels beside the domain, and a word that is no loop
        // binds nothing.
        assert_eq!(
            harness_gate_from_options(&["unattended", "domain=eng", "loop=evolve"]).run_loop,
            Some(crystalline_core::automation::Loop::Evolve)
        );
        assert_eq!(
            harness_gate_from_options(&["unattended", "loop=both"]).run_loop,
            None
        );
    }

    /// The delivery and the override travel on the line. `routing=minimal`
    /// is a verified harness on MCP, a delivery this binary does not know is
    /// no delivery, and the override flag stands on its own.
    #[test]
    fn harness_gate_from_options_follows_the_delivery_tokens() {
        use crate::instance::HarnessGate;
        use crystalline_core::SkillDelivery;
        let old_bridge = harness_gate_from_options(&["skills=off"]);
        assert!(old_bridge.verified());
        assert_eq!(old_bridge.skill_delivery, Some(SkillDelivery::Files));
        assert!(!old_bridge.skills_mcp_off);

        let on_mcp = harness_gate_from_options(&["routing=minimal", "delivery=mcp"]);
        assert!(on_mcp.verified());
        assert_eq!(on_mcp.skill_delivery, Some(SkillDelivery::Mcp));
        let minimal_alone = harness_gate_from_options(&["routing=minimal"]);
        assert!(minimal_alone.verified());
        assert_eq!(
            minimal_alone.skill_delivery,
            Some(SkillDelivery::Mcp),
            "routing=minimal never hides the surface"
        );

        assert_eq!(
            harness_gate_from_options(&["delivery=sideways"]),
            HarnessGate::default()
        );
        let conditional = harness_gate_from_options(&["routing=conditional", "delivery=files"]);
        assert!(conditional.conditional());
        assert_eq!(conditional.skill_delivery, Some(SkillDelivery::Files));
        let unhooked = harness_gate_from_options(&["delivery=mcp"]);
        assert!(!unhooked.hook_installed);
        assert_eq!(unhooked.skill_delivery, Some(SkillDelivery::Mcp));

        let off = harness_gate_from_options(&["skills-mcp=off"]);
        assert!(off.skills_mcp_off);
        assert_eq!(
            off,
            HarnessGate {
                skills_mcp_off: true,
                ..HarnessGate::default()
            }
        );
    }

    async fn bare_engine() -> Arc<Engine> {
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        Arc::new(Engine::new(
            Arc::new(StoreLock::new(store)),
            crystalline_core::config::GlobalConfig::default(),
            None,
            None,
        ))
    }

    /// With usage off nobody is counted and nothing is written. Only what is
    /// older than 30 days goes, with usage on or off.
    #[tokio::test]
    async fn with_the_switch_off_no_row_is_written() {
        use crystalline_core::metrics::Action;
        use crystalline_identity::usage::Door;
        for (count, expected) in [(true, vec!["newer", "web"]), (false, vec!["newer"])] {
            let (_dir, path) = accounts_db(true).await;
            let auth = Arc::new(crate::rest::AuthStore::open(&path).await.unwrap());
            let now = crystalline_core::time::now().unix_seconds();
            for (program, days) in [("older", 31), ("newer", 29)] {
                let at = now - days * 86_400;
                auth.note_account_use("ada", program, at, at).await.unwrap();
                auth.note_account_day("ada", at / 86_400).await.unwrap();
            }
            let engine = bare_engine().await;
            let (_stop, shutdown) = watch::channel(false);
            start_usage(&engine, &auth, count, shutdown);
            assert_eq!(engine.usage().is_some(), count);
            if let Some(usage) = engine.usage() {
                usage.acted("ada", Door::Web, Action::Read);
            }
            let begin = Instant::now();
            loop {
                let uses = auth.account_uses(0).await.unwrap();
                let left: Vec<&str> = uses.iter().map(|used| used.program.as_str()).collect();
                let days = auth.account_days(0..=i64::MAX).await.unwrap();
                if left == expected && days == [expected.len() as u32] {
                    break;
                }
                assert!(
                    begin.elapsed() < Duration::from_secs(30),
                    "{left:?} {days:?}"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    /// What people did before a stop is counted when the last metrics are
    /// sent. Without usage there is nothing to wait for.
    #[tokio::test]
    async fn the_last_people_are_counted_before_the_last_metrics() {
        use crystalline_core::metrics::{Action, Options, testing::record_all};
        use crystalline_identity::usage::Door;
        let recording = record_all(Options { domains: false });
        let (_dir, path) = accounts_db(true).await;
        let auth = Arc::new(crate::rest::AuthStore::open(&path).await.unwrap());
        let engine = bare_engine().await;
        last_people_counted(&engine).await;

        let (stop, shutdown) = watch::channel(false);
        start_usage(&engine, &auth, true, shutdown);
        for _ in 0..50 {
            let usage = engine.usage().unwrap();
            usage.acted("ada", Door::Web, Action::Write);
        }
        stop.send(true).unwrap();
        last_people_counted(&engine).await;
        assert_eq!(recording.points("crystalline.users.actions").len(), 50);
    }

    /// A new server has no accounts file until its HTTP surface makes one.
    /// Its people are counted from then on, not from the next start.
    #[tokio::test]
    async fn a_new_server_counts_from_its_first_start() {
        for count in [true, false] {
            let (_dir, path) = accounts_db(false).await;
            let engine = bare_engine().await;
            let (_stop, shutdown) = watch::channel(false);
            let _router = http_service_at(
                &path,
                Vec::new(),
                engine.clone(),
                Arc::new(AtomicUsize::new(0)),
                None,
                shutdown,
                None,
                count,
            )
            .await
            .unwrap();
            assert_eq!(engine.usage().is_some(), count);
        }
    }

    /// The router `run_serve` builds ends an open event stream when the
    /// daemon's shutdown watch flips. Catches `http_service`
    /// building the router without the watch, where a stream would hold
    /// the drain until its browser hung up.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_served_router_ends_an_event_stream_on_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let config = crystalline_core::config::GlobalConfig {
            auth: Some(crystalline_core::config::AuthConfig {
                anonymous: Some(true),
                ..crystalline_core::config::AuthConfig::default()
            }),
            ..crystalline_core::config::GlobalConfig::default()
        };
        let engine = Arc::new(Engine::new(
            Arc::new(StoreLock::new(store)),
            config,
            None,
            None,
        ));
        let (flip, rx) = watch::channel(false);
        let router = http_service_at(
            &dir.path().join("web-auth.db"),
            Vec::new(),
            engine,
            Arc::new(AtomicUsize::new(0)),
            None,
            rx,
            None,
            false,
        )
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let mut resp = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{addr}/api/v1/events"))
            .header("accept", "text/event-stream")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        // Not unwrapped: a router that dropped the watch has no receiver
        // left, and the stream that never ends is the failure to see.
        let _ = flip.send(true);
        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            while let Ok(Some(_)) = resp.chunk().await {}
        })
        .await;
        assert!(ended.is_ok(), "the body closes on shutdown");
    }

    /// Five requests while the first run is held: one run at a time, and
    /// exactly one follow-up for the four that came in during it. The caller
    /// never waits.
    #[tokio::test]
    async fn a_coalesced_job_runs_once_at_a_time_and_queues_one_more() {
        use std::sync::atomic::AtomicUsize;
        let queue = Arc::new(Coalesced::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let (gate_tx, gate_rx) = watch::channel(false);
        let job = {
            let (runs, active, most) = (runs.clone(), active.clone(), most.clone());
            move || {
                let (runs, active, most) = (runs.clone(), active.clone(), most.clone());
                let mut gate = gate_rx.clone();
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    runs.fetch_add(1, Ordering::SeqCst);
                    while !*gate.borrow_and_update() {
                        gate.changed().await.unwrap();
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            }
        };
        for _ in 0..5 {
            queue.request(job.clone());
        }
        let settled = |want: usize| {
            let runs = runs.clone();
            let queue = queue.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        let idle = *queue.state.lock().unwrap() == (false, false);
                        if runs.load(Ordering::SeqCst) == want && (want == 1 || idle) {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("the queue settles");
            }
        };
        settled(1).await;
        assert_eq!(*queue.state.lock().unwrap(), (true, true));
        gate_tx.send(true).unwrap();
        settled(2).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert_eq!(most.load(Ordering::SeqCst), 1, "never two at once");
    }

    fn locked() -> crystalline_index::IndexError {
        // The shape turso actually raises, catch-all variant and all.
        crystalline_index::IndexError::db(
            "Locking error: Failed locking file 'index.db'. File is locked by another process",
        )
    }

    /// The owner waits out a predecessor that has not yet let go of the file.
    #[tokio::test(start_paused = true)]
    async fn the_owner_waits_for_a_departing_holder() {
        let mut calls = 0;
        let got = retry_while_locked(Duration::from_secs(10), Duration::from_millis(50), || {
            calls += 1;
            let n = calls;
            async move { if n < 4 { Err(locked()) } else { Ok(n) } }
        })
        .await;
        assert_eq!(got.unwrap(), 4, "the fourth attempt found the file free");
    }

    /// Anything other than a held file fails at once, exactly as before.
    #[tokio::test(start_paused = true)]
    async fn any_other_failure_is_not_retried() {
        let mut calls = 0;
        let got: crystalline_index::Result<()> =
            retry_while_locked(Duration::from_secs(10), Duration::from_millis(50), || {
                calls += 1;
                async { Err(crystalline_index::IndexError::Migration("bad".into())) }
            })
            .await;
        assert!(got.is_err());
        assert_eq!(
            calls, 1,
            "a damaged or misconfigured store is not a holder to wait out"
        );
    }

    /// A holder that is not leaving still fails the start, with the lock error
    /// itself, once the budget is spent.
    #[tokio::test(start_paused = true)]
    async fn a_holder_that_stays_fails_the_start_after_the_budget() {
        let started = tokio::time::Instant::now();
        let got: crystalline_index::Result<()> = retry_while_locked(
            Duration::from_secs(10),
            Duration::from_millis(50),
            || async { Err(locked()) },
        )
        .await;
        let err = got.unwrap_err();
        assert!(
            err.is_locked_by_another_process(),
            "the holder is still named: {err}"
        );
        assert!(started.elapsed() >= Duration::from_secs(10));
        assert!(
            started.elapsed() < Duration::from_secs(11),
            "and not much longer"
        );
    }

    /// The idle exit waits while a share job runs: the grace starts over
    /// until the share has ended, then the daemon goes.
    #[tokio::test(start_paused = true)]
    async fn idle_exit_waits_while_a_share_runs() {
        let (_sessions_tx, sessions_rx) = watch::channel(0usize);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let trip = shutdown_tx.clone();
        let sharing = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let busy = sharing.clone();
        let task = tokio::spawn(run_idle_exit(
            sessions_rx,
            Duration::from_secs(5),
            shutdown_tx.subscribe(),
            move || busy.load(Ordering::SeqCst),
            move || {
                let _ = trip.send(true);
            },
        ));
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(!*shutdown_rx.borrow(), "not while the share runs");
        sharing.store(false, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(11), shutdown_rx.wait_for(|v| *v))
            .await
            .expect("the idle exit trips once the share ended")
            .expect("the shutdown sender is alive");
        task.await.unwrap();
    }

    /// The idle exit on a paused clock: with no session it trips the shutdown
    /// once the grace has elapsed, and not before.
    #[tokio::test(start_paused = true)]
    async fn idle_exit_trips_shutdown_after_the_grace_with_no_session() {
        let (_sessions_tx, sessions_rx) = watch::channel(0usize);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let trip = shutdown_tx.clone();
        let task = tokio::spawn(run_idle_exit(
            sessions_rx,
            Duration::from_secs(5),
            shutdown_tx.subscribe(),
            || false,
            move || {
                let _ = trip.send(true);
            },
        ));
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!*shutdown_rx.borrow(), "not before the grace");
        tokio::time::timeout(Duration::from_secs(10), shutdown_rx.wait_for(|v| *v))
            .await
            .expect("the idle exit trips within the grace")
            .expect("the shutdown sender is alive");
        task.await.unwrap();
    }

    /// A live session holds the daemon indefinitely; the grace only starts
    /// once the last one is gone.
    #[tokio::test(start_paused = true)]
    async fn idle_exit_waits_while_a_session_is_live() {
        let (sessions_tx, sessions_rx) = watch::channel(1usize);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let trip = shutdown_tx.clone();
        let task = tokio::spawn(run_idle_exit(
            sessions_rx,
            Duration::from_secs(5),
            shutdown_tx.subscribe(),
            || false,
            move || {
                let _ = trip.send(true);
            },
        ));
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(!*shutdown_rx.borrow(), "a live session holds the daemon");
        sessions_tx.send(0).unwrap();
        tokio::time::timeout(Duration::from_secs(10), shutdown_rx.wait_for(|v| *v))
            .await
            .expect("the grace starts when the last session ends")
            .unwrap();
        task.await.unwrap();
    }

    /// A client that comes back inside the grace cancels the exit: Claude
    /// Desktop restarting its server must find the same daemon.
    #[tokio::test(start_paused = true)]
    async fn idle_exit_is_cancelled_by_a_session_arriving_inside_the_grace() {
        let (sessions_tx, sessions_rx) = watch::channel(0usize);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let trip = shutdown_tx.clone();
        let task = tokio::spawn(run_idle_exit(
            sessions_rx,
            Duration::from_secs(5),
            shutdown_tx.subscribe(),
            || false,
            move || {
                let _ = trip.send(true);
            },
        ));
        tokio::time::sleep(Duration::from_secs(3)).await;
        sessions_tx.send(1).unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(
            !*shutdown_rx.borrow(),
            "the returning client kept the daemon"
        );
        sessions_tx.send(0).unwrap();
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(
            !*shutdown_rx.borrow(),
            "a fresh grace, not the remainder of the old one"
        );
        tokio::time::timeout(Duration::from_secs(10), shutdown_rx.wait_for(|v| *v))
            .await
            .expect("the idle exit trips after the fresh grace")
            .unwrap();
        task.await.unwrap();
    }

    /// A shutdown from anywhere else (a signal, `ctl shutdown`) ends the task
    /// without it sending anything of its own.
    #[tokio::test(start_paused = true)]
    async fn idle_exit_stops_on_an_external_shutdown() {
        let (sessions_tx, sessions_rx) = watch::channel(1usize);
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let trip = shutdown_tx.clone();
        let task = tokio::spawn(run_idle_exit(
            sessions_rx,
            Duration::from_secs(5),
            shutdown_tx.subscribe(),
            || false,
            move || {
                let _ = trip.send(true);
            },
        ));
        tokio::task::yield_now().await;
        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("the task ends on shutdown")
            .unwrap();
        drop(sessions_tx);
    }

    /// Every path rmcp ends a session on runs through `close_session`, so
    /// releasing the identity claim there is what keeps the gate's map in step
    /// with rmcp's own sessions. A client `DELETE` is one of those paths and is
    /// covered end to end in `tests/auth/mcp_auth.rs`; the other two - the 300 second
    /// idle keep-alive and a worker error - are reached from inside
    /// `spawn_session_worker`, with no seam a test can drive without standing up
    /// a real session and waiting out a timer that is not on a pausable clock
    /// from out here. So this drives `close_session` itself, which is the single
    /// point all three arrive at (rmcp 3.17.1 `tower.rs:1912`, `:1920` and
    /// `:2764`).
    #[tokio::test]
    async fn closing_a_session_releases_the_identity_that_claimed_it() {
        use rmcp::transport::streamable_http_server::session::SessionManager;
        use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;

        let owners = Arc::new(crate::mcp_gate::SessionOwners::default());
        let manager = CountingSessions::new(
            LocalSessionManager::default(),
            Arc::new(AtomicUsize::new(0)),
            owners.clone(),
            Arc::new(crate::join::Joins::default()),
        );
        let (id, _transport) = manager.create_session().await.unwrap();
        owners.claim(id.to_string(), "ada".to_string());
        assert_eq!(owners.owner(&id).as_deref(), Some("ada"));

        manager.close_session(&id).await.unwrap();
        assert_eq!(
            owners.owner(&id),
            None,
            "a session rmcp has given up on leaves no claim behind"
        );
    }

    /// A message for a session that has just closed is "session gone", which
    /// rmcp answers with a 404 so the client starts a new session. The trait's
    /// default for [`is_session_gone`] is `false`, so a wrapper that does not
    /// pass the question on turns that 404 back into a 500.
    ///
    /// [`is_session_gone`]: rmcp::transport::streamable_http_server::session::SessionManager::is_session_gone
    #[tokio::test]
    async fn a_message_for_a_closed_session_reads_as_session_gone() {
        use rmcp::transport::streamable_http_server::session::SessionManager;
        use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;

        let manager = CountingSessions::new(
            LocalSessionManager::default(),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(crate::mcp_gate::SessionOwners::default()),
            Arc::new(crate::join::Joins::default()),
        );
        let (id, _transport) = manager.create_session().await.unwrap();
        manager.close_session(&id).await.unwrap();

        let Err(error) = manager.create_standalone_stream(&id).await else {
            panic!("a closed session opens no stream");
        };
        assert!(manager.is_session_gone(&error), "{error}");
    }

    /// A legacy session's draft join ends WITH THE SESSION, on every path rmcp
    /// ends one.
    ///
    /// `tests/mcp/mcp_modern_era.rs` drives the client `DELETE` end to end, and on
    /// that path the service object dies with the connection, so the join would
    /// also go through `SessionJoins`' own drop. The other two endings - the 300
    /// second idle keep-alive and a worker error - reach `close_session` from
    /// inside `spawn_session_worker` with no drop of ours guaranteed alongside,
    /// so a join left behind on those would stand until the registry's idle
    /// window swept it half an hour later. This is the seam all three arrive
    /// at, which is why the registry is threaded through here beside the claim
    /// map rather than left to the service object's lifetime.
    #[tokio::test]
    async fn closing_a_session_ends_the_draft_joins_it_held() {
        use rmcp::transport::streamable_http_server::session::SessionManager;
        use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;

        let owners = Arc::new(crate::mcp_gate::SessionOwners::default());
        let joins = Arc::new(crate::join::Joins::default());
        let manager = CountingSessions::new(
            LocalSessionManager::default(),
            Arc::new(AtomicUsize::new(0)),
            owners.clone(),
            joins.clone(),
        );
        let (id, _transport) = manager.create_session().await.unwrap();

        // One person, two callers, one draft: the session that is about to end
        // and a window of theirs that is not.
        let session = crate::join::Holder::McpSession(id.to_string());
        let window = crate::join::Holder::Browser("a-window".to_string());
        for holder in [session.clone(), window.clone()] {
            joins
                .open(crate::join::Join {
                    account: "ada".to_string(),
                    holder,
                    domain: "eng".to_string(),
                    path: "notes".to_string(),
                    owner: "ada".to_string(),
                    expires_at: None,
                })
                .unwrap();
        }

        manager.close_session(&id).await.unwrap();

        assert!(
            !joins.holds("ada", &session, "eng", "ada", "notes"),
            "the session ended, so the join it held did"
        );
        assert!(
            joins.holds("ada", &window, "eng", "ada", "notes"),
            "and the window beside it is still inside the draft"
        );
    }

    // These pin down the exact resolution semantics containers rely on: a
    // container must bind 0.0.0.0 (not the 127.0.0.1 default) to be reachable
    // from outside its network namespace, so an explicit address such as
    // 0.0.0.0:7411 has to pass through unchanged rather than only accepting
    // the bare toggle spellings, whichever way it arrives - a flag or
    // CRYSTALLINE_SERVICE_HTTP.

    #[test]
    fn resolve_http_passes_through_an_explicit_non_loopback_address() {
        let config = GlobalConfig::default();
        assert_eq!(
            resolve_http(Some("0.0.0.0:7411"), &config),
            Some("0.0.0.0:7411".to_string())
        );
    }

    #[test]
    fn resolve_http_bare_toggle_still_defaults_to_loopback() {
        let config = GlobalConfig::default();
        assert_eq!(
            resolve_http(Some(""), &config),
            Some(DEFAULT_HTTP_ADDR.to_string())
        );
        assert_eq!(
            resolve_http(Some("true"), &config),
            Some(DEFAULT_HTTP_ADDR.to_string())
        );
    }

    #[test]
    fn resolve_http_off_disables_regardless_of_config() {
        let mut config = GlobalConfig::default();
        config.service = Some(crystalline_core::config::ServiceConfig {
            http: Some(crystalline_core::config::HttpSetting::Address(
                "0.0.0.0:7411".to_string(),
            )),
            ..Default::default()
        });
        assert_eq!(resolve_http(Some("off"), &config), None);
    }

    #[test]
    fn resolve_http_falls_back_to_config_address_without_a_flag() {
        let mut config = GlobalConfig::default();
        config.service = Some(crystalline_core::config::ServiceConfig {
            http: Some(crystalline_core::config::HttpSetting::Address(
                "0.0.0.0:7411".to_string(),
            )),
            ..Default::default()
        });
        assert_eq!(
            resolve_http(None, &config),
            Some("0.0.0.0:7411".to_string())
        );
    }

    /// The zero-config shape: no flag, no setting, and the endpoint still comes
    /// up on loopback. This is the whole point of the default - the web UI is
    /// there without anybody asking for it - and the address is the loopback one
    /// so nothing is reachable from the network without a deliberate bind.
    #[test]
    fn resolve_http_defaults_to_loopback_without_flag_or_config() {
        let config = GlobalConfig::default();
        assert_eq!(
            resolve_http(None, &config),
            Some(DEFAULT_HTTP_ADDR.to_string())
        );
    }

    /// `service.http: false` is the opt-out. Before the default flipped it was
    /// indistinguishable from an unset setting; now it is the only way to say
    /// "no HTTP" in the config file, so it gets its own pin.
    #[test]
    fn resolve_http_config_false_disables() {
        let mut config = GlobalConfig::default();
        config.service = Some(crystalline_core::config::ServiceConfig {
            http: Some(crystalline_core::config::HttpSetting::Enabled(false)),
            ..Default::default()
        });
        assert_eq!(resolve_http(None, &config), None);
    }

    /// The flag still wins, including against the default nobody configured:
    /// `serve --http off` on an untouched config serves no HTTP.
    #[test]
    fn resolve_http_flag_off_still_wins_over_default() {
        let config = GlobalConfig::default();
        assert_eq!(resolve_http(Some("off"), &config), None);
        assert_eq!(resolve_http(Some("false"), &config), None);
    }

    /// The other direction of the same precedence, and the one every serve
    /// spawning test harness leans on: an address on the flag beats
    /// `service.http: false` (which is what `CRYSTALLINE_SERVICE_HTTP=false`
    /// resolves to), so a harness can turn the endpoint off for its daemons and
    /// still ask one of them for an endpoint on a port it picked itself.
    #[test]
    fn resolve_http_flag_address_wins_over_a_config_that_turned_it_off() {
        let mut config = GlobalConfig::default();
        config.service = Some(crystalline_core::config::ServiceConfig {
            http: Some(crystalline_core::config::HttpSetting::Enabled(false)),
            ..Default::default()
        });
        assert_eq!(
            resolve_http(Some("127.0.0.1:9999"), &config),
            Some("127.0.0.1:9999".to_string())
        );
        assert_eq!(
            resolve_http(Some("true"), &config),
            Some(DEFAULT_HTTP_ADDR.to_string())
        );
    }

    /// A config carrying the two HTTP-surface toggles.
    fn config_with_ui(ui: Option<bool>, api: Option<bool>) -> GlobalConfig {
        GlobalConfig {
            service: Some(crystalline_core::config::ServiceConfig {
                ui,
                api,
                ..Default::default()
            }),
            ..GlobalConfig::default()
        }
    }

    // The startup line is how an operator learns which of the four states this
    // daemon is in without opening a browser: serving, off by its own key, off
    // because the API it needs is off, or built without a bundle. Each is
    // reported for the reason that actually applies, so the line names the key
    // to change.

    #[test]
    fn the_ui_startup_line_names_the_key_that_turned_it_off() {
        assert_eq!(
            ui_startup_line(&config_with_ui(Some(false), None), "127.0.0.1:7411"),
            "web UI off (service.ui=false)"
        );
        assert_eq!(
            ui_startup_line(&config_with_ui(None, Some(false)), "127.0.0.1:7411"),
            "web UI off (service.api=false)",
            "the API is the reason here, not the UI key: reporting service.ui \
             would send the operator to flip a key that is already on"
        );
        assert_eq!(
            ui_startup_line(&config_with_ui(Some(true), Some(false)), "127.0.0.1:7411"),
            "web UI off (service.api=false)",
            "even with the UI asked for explicitly, since a shell without its \
             API can only render a login error"
        );
    }

    #[test]
    fn the_ui_startup_line_points_at_the_address_when_a_bundle_is_served() {
        let line = ui_startup_line(&config_with_ui(None, None), "0.0.0.0:7411");
        #[cfg(feature = "fluid-ui")]
        {
            let expected = if crate::ui::ui_available::<crate::ui::FluidAssets>() {
                // The bind is a wildcard, which is an address nothing can
                // dial: the line prints what a browser on this machine opens.
                "crystalline web UI at http://127.0.0.1:7411"
            } else {
                // A tree whose `fluid/dist` was never built: the embed is
                // empty and the line says so rather than pointing a browser at
                // a 503.
                "web UI not built into this binary"
            };
            assert_eq!(line, expected);
        }
        #[cfg(not(feature = "fluid-ui"))]
        assert_eq!(
            line, "web UI not built into this binary",
            "a binary built without the feature carries no bundle at all"
        );
    }

    /// Where an operator has said what address people reach this instance at,
    /// that is the address the line prints: the bind is this process's own
    /// business and says nothing about how anybody gets here.
    #[test]
    fn the_ui_startup_line_prints_the_public_url_when_one_is_configured() {
        let mut config = config_with_ui(None, None);
        config.service.as_mut().unwrap().public_url = Some("https://kb.example.com".to_string());
        let line = ui_startup_line(&config, "0.0.0.0:7411");
        #[cfg(feature = "fluid-ui")]
        {
            let expected = if crate::ui::ui_available::<crate::ui::FluidAssets>() {
                "crystalline web UI at https://kb.example.com"
            } else {
                "web UI not built into this binary"
            };
            assert_eq!(line, expected);
        }
        #[cfg(not(feature = "fluid-ui"))]
        assert_eq!(line, "web UI not built into this binary");
    }

    /// A binary with no consent page in it says so when OAuth is on, rather
    /// than serving a flow that cannot complete in silence.
    ///
    /// The combination is unsupported rather than guarded against: see the
    /// second startup guard in `http_base` for why detecting the bundle there
    /// would cost more than this case is worth.
    #[test]
    fn a_start_with_oauth_on_and_no_bundle_says_so() {
        let mut config = config_with_ui(None, None);
        config.auth = Some(crystalline_core::config::AuthConfig {
            mcp: Some(true),
            ..Default::default()
        });
        let oauth = config.auth_oauth_configured();
        assert!(oauth, "derived on where the UI is served");
        // Both arms, decided rather than detected, so neither depends on
        // whether the machine running this test happens to hold a bundle.
        let warned = consent_page_warning(&config, oauth, false).expect("no bundle, so a warning");
        assert!(
            warned.contains("auth.oauth"),
            "the warning names the key to change: {warned}"
        );
        assert!(
            !warned.contains("  "),
            "a wrapped literal that lost its continuations reads with gaps in it: {warned}"
        );
        assert!(
            consent_page_warning(&config, oauth, true).is_none(),
            "and an ordinary build says nothing"
        );
        assert_eq!(
            oauth_without_a_consent_page(&config, oauth).is_some(),
            !ui_bundled(),
            "the production predicate answers for this binary's own bundle"
        );

        // Never for an instance that is not serving OAuth at all.
        let off = config_with_ui(None, None);
        assert!(!off.auth_oauth_configured());
        assert!(consent_page_warning(&off, false, false).is_none());
    }

    fn config_with_allowed_hosts(hosts: Vec<String>) -> GlobalConfig {
        let mut config = GlobalConfig::default();
        config.service = Some(crystalline_core::config::ServiceConfig {
            allowed_hosts: Some(hosts),
            ..Default::default()
        });
        config
    }

    #[test]
    fn resolve_allowed_hosts_flag_wins_and_splits_commas() {
        let config = config_with_allowed_hosts(vec!["ignored.example".to_string()]);
        // A single flag value may itself carry a comma-separated list.
        let flag = vec!["muthur.lan, mcp.example.com".to_string()];
        assert_eq!(
            resolve_allowed_hosts(&flag, &config),
            vec!["muthur.lan".to_string(), "mcp.example.com".to_string()]
        );
    }

    #[test]
    fn resolve_allowed_hosts_falls_back_to_config() {
        let config = config_with_allowed_hosts(vec!["muthur.lan".to_string()]);
        assert_eq!(
            resolve_allowed_hosts(&[], &config),
            vec!["muthur.lan".to_string()]
        );
    }

    #[test]
    fn resolve_allowed_hosts_empty_without_flag_or_config() {
        let config = GlobalConfig::default();
        assert!(resolve_allowed_hosts(&[], &config).is_empty());
    }

    /// The sweep says a declined pass once and then stops saying it: an
    /// environment-only container declines every pass for the life of the
    /// process, and an hourly warning about a state that cannot change is
    /// noise rather than news.
    #[test]
    fn a_declined_sweep_is_announced_once_and_then_kept_quiet() {
        let said = AtomicBool::new(false);
        assert!(first_time(&said), "the first pass warns");
        assert!(!first_time(&said), "the second does not");
        assert!(!first_time(&said), "and neither does any after it");
    }

    /// What the sweep reads to know a pass declined, and what it reads on a
    /// pass that ran: the engine states the reason in words, and there is no
    /// reason at all when there is nothing to explain.
    #[test]
    fn a_declined_sweep_is_read_from_the_reason_the_engine_gave() {
        let declined = serde_json::json!({
            "stamped": 0,
            "collected": [],
            "skipped": "the configuration could not be read",
        });
        assert_eq!(
            declined_sweep(&declined),
            Some("the configuration could not be read")
        );
        let ran = serde_json::json!({ "stamped": 3, "collected": [] });
        assert_eq!(
            declined_sweep(&ran),
            None,
            "a pass that ran explains nothing"
        );
    }

    /// `--http off` asks for no endpoint, and nothing is bound when there is
    /// no endpoint to bind. The old line said "this serve binds off", which
    /// describes nothing a daemon does; the value has to carry its own verb
    /// wherever it appears in the sentence.
    #[test]
    fn exposure_override_notice_turns_the_endpoint_off_rather_than_binding_off() {
        let line = exposure_override_notice(
            "service.http",
            &http_clause(None),
            "binds",
            &describe_http(None),
            "127.0.0.1:7411",
            "false",
        )
        .expect("a difference is worth a line");
        assert!(
            line.contains("this serve turns the HTTP endpoint off"),
            "{line}"
        );
        assert!(
            !line.contains("binds off"),
            "nothing anywhere in the line binds a value that is an absence: {line}"
        );
        assert!(
            line.contains("crystalline config set service.http false"),
            "and the command is the one that writes that down: {line}"
        );

        // The other direction: configuration is the side that is off.
        let reverse = exposure_override_notice(
            "service.http",
            &http_clause(Some(&"0.0.0.0:7411".to_string())),
            "binds",
            "0.0.0.0:7411",
            &describe_http(None),
            "0.0.0.0:7411",
        )
        .expect("a difference is worth a line");
        assert!(
            reverse.contains("service.http says no HTTP endpoint"),
            "an absent endpoint is named as one on that side too: {reverse}"
        );
        assert!(!reverse.contains("binds off"), "{reverse}");
    }

    /// A flag that asks for exactly what configuration already says is not an
    /// override, and a line about it would be noise on every container start.
    #[test]
    fn exposure_override_notice_is_silent_when_the_flag_agrees_with_configuration() {
        assert_eq!(
            exposure_override_notice(
                "service.http",
                "binds 127.0.0.1:7411",
                "binds",
                "127.0.0.1:7411",
                "127.0.0.1:7411",
                "127.0.0.1:7411"
            ),
            None
        );
    }

    /// A daemon that serves MCP with no sign-in on an address other machines
    /// can reach says so, and names the setting that closes it.
    #[test]
    fn an_open_mcp_tier_on_a_reachable_bind_is_warned_about() {
        let line = open_mcp_warning("0.0.0.0:7411", false).expect("a warning");
        assert!(line.contains("0.0.0.0:7411"), "{line}");
        assert!(line.contains("auth.mcp is off"), "{line}");
        assert!(line.contains("set to false"), "{line}");
        assert!(line.contains("CRYSTALLINE_AUTH_MCP=true"), "{line}");
        assert!(line.contains("not access control"), "{line}");
        assert!(open_mcp_warning("192.168.1.20:7411", false).is_some());
        assert!(open_mcp_warning("[::]:7411", false).is_some());
        assert!(open_mcp_warning("muthur.lan:7411", false).is_some());
    }

    /// What a start says follows the effective value: an explicit `false` on
    /// a reachable bind keeps the warning and has no INFO line; unset there
    /// is on, with the INFO line and no warning; loopback and no HTTP say
    /// nothing at all.
    #[test]
    fn the_start_lines_follow_the_effective_value() {
        let mut off = GlobalConfig::default();
        crate::settings::apply(&mut off, "auth.mcp", "false").unwrap();
        let set_off = resolve_mcp_auth(&off, Some("0.0.0.0:7411"));
        assert!(!set_off.on && set_off.explicit);
        assert!(open_mcp_warning("0.0.0.0:7411", set_off.on).is_some());
        assert_eq!(mcp_sign_in_line(&set_off), None);

        let unset = resolve_mcp_auth(&GlobalConfig::default(), Some("0.0.0.0:7411"));
        assert!(unset.on && !unset.explicit);
        assert_eq!(unset.source(), "default");
        assert_eq!(open_mcp_warning("0.0.0.0:7411", unset.on), None);
        assert_eq!(
            mcp_sign_in_line(&unset).as_deref(),
            Some("MCP sign-in is on because this server listens on 0.0.0.0:7411")
        );

        let mut on = GlobalConfig::default();
        crate::settings::apply(&mut on, "auth.mcp", "true").unwrap();
        let set_on = resolve_mcp_auth(&on, Some("[::]:7411"));
        assert_eq!(set_on.source(), "config");
        assert!(mcp_sign_in_line(&set_on).is_some());

        for http in [Some("127.0.0.1:7411"), None] {
            let quiet = resolve_mcp_auth(&GlobalConfig::default(), http);
            assert!(!quiet.on, "{http:?}");
            assert_eq!(mcp_sign_in_line(&quiet), None, "{http:?}");
        }
        // Behind a public URL on another host: the INFO line names the
        // host only, and an explicit false warns.
        let mut published = GlobalConfig::default();
        crate::settings::apply(
            &mut published,
            "service.public_url",
            "https://kb.example.com/kb",
        )
        .unwrap();
        let behind = resolve_mcp_auth(&published, Some("127.0.0.1:7411"));
        assert!(behind.on);
        assert_eq!(
            mcp_sign_in_line(&behind).as_deref(),
            Some("MCP sign-in is on because this server is published at kb.example.com")
        );
        crate::settings::apply(&mut published, "auth.mcp", "false").unwrap();
        let behind_off = resolve_mcp_auth(&published, Some("127.0.0.1:7411"));
        assert!(!behind_off.on);
        assert_eq!(mcp_sign_in_line(&behind_off), None);
        let line = published_mcp_warning("kb.example.com", behind_off.on).expect("a warning");
        assert!(line.contains("published at kb.example.com"), "{line}");
        assert!(!line.contains("https://"), "{line}");
        assert_eq!(published_mcp_warning("kb.example.com", true), None);

        // A flag that binds a reachable address over a loopback config is
        // what decides, not the config's own address.
        let flagged = resolve_mcp_auth(
            &GlobalConfig::default(),
            resolve_http(Some("0.0.0.0:7411"), &GlobalConfig::default()).as_deref(),
        );
        assert!(flagged.on);
    }

    /// Loopback is the machine owner's own port, and with `auth.mcp` on every
    /// agent signs in: neither is warned about.
    #[test]
    fn no_warning_on_loopback_or_with_agent_sign_in_on() {
        for addr in ["127.0.0.1:7411", "localhost:7411", "[::1]:7411"] {
            assert_eq!(open_mcp_warning(addr, false), None, "{addr}");
        }
        assert_eq!(open_mcp_warning("0.0.0.0:7411", true), None);
    }

    /// The line names both values and the key, and gives the command that makes
    /// the flag's answer the machine's answer. It is a notice: nothing in it
    /// refuses, because a one-off serve on another port is a real thing to want.
    #[test]
    fn exposure_override_notice_names_both_values_and_the_key() {
        let line = exposure_override_notice(
            "service.http",
            "binds 0.0.0.0:7411",
            "binds",
            "0.0.0.0:7411",
            "127.0.0.1:7411",
            "0.0.0.0:7411",
        )
        .expect("a difference is worth a line");
        assert!(line.contains("0.0.0.0:7411"), "{line}");
        assert!(line.contains("127.0.0.1:7411"), "{line}");
        assert!(line.contains("service.http"), "{line}");
        assert!(
            line.contains("crystalline config set service.http 0.0.0.0:7411"),
            "it gives the command that makes it permanent: {line}"
        );
        assert!(
            !line.contains("refus") && !line.contains("Error"),
            "it is a notice, not a refusal: {line}"
        );
        assert!(
            !line.contains("HTTP endpoint failed on"),
            "it must not collide with the bind-failure line the e2e smoke script greps for: {line}"
        );
    }

    /// The allow-list flag gets the same treatment, with the comma-separated
    /// spelling the setting takes rather than the flag's repeated form.
    #[test]
    fn exposure_override_notice_uses_the_settable_spelling_for_the_allow_list() {
        let line = exposure_override_notice(
            "service.allowed_hosts",
            "accepts the Host values muthur.lan, host.docker.internal",
            "accepts",
            "muthur.lan, host.docker.internal",
            "loopback only",
            "muthur.lan,host.docker.internal",
        )
        .expect("a difference is worth a line");
        assert!(line.contains("loopback only"), "{line}");
        // An allow-list is accepted, never bound: one template serves both
        // keys, so the verb has to come from the key rather than from the
        // address case that happened to be written first.
        assert!(
            line.contains("accepts the Host values muthur.lan, host.docker.internal"),
            "a Host allow-list is accepted, not bound: {line}"
        );
        assert!(
            line.contains(
                "crystalline config set service.allowed_hosts muthur.lan,host.docker.internal"
            ),
            "{line}"
        );
    }

    #[test]
    fn http_config_empty_keeps_loopback_only_default() {
        let cfg = http_config(&[], None);
        assert_eq!(cfg.allowed_hosts, vec!["localhost", "127.0.0.1", "::1"]);
    }

    #[test]
    fn http_config_star_disables_the_guard() {
        let cfg = http_config(&["*".to_string()], None);
        assert!(
            cfg.allowed_hosts.is_empty(),
            "an empty allow-list makes rmcp accept any Host"
        );
    }

    /// The two `http_config` settings that are decisions rather than
    /// inherited defaults, pinned together because they fail for different
    /// reasons.
    ///
    /// `legacy_session_mode` is today's default (rmcp 3.1.2 `tower.rs:169`)
    /// spelled out, so an upstream flip cannot silently drop every legacy
    /// client's session. That half passes before and after the pin exists.
    ///
    /// The body limit is the real assertion. rmcp 2.2.0 had **no** limit:
    /// `expect_json(body)` collected the whole body unbounded
    /// (`rmcp-2.2.0/src/transport/common/server_side_http.rs:171-201`) and
    /// `max_request_body_bytes` did not exist. So this is a new refusal
    /// boundary we are introducing, not a default we inherited, and 3.1.2's
    /// own default of 4 MiB (`DEFAULT_MAX_REQUEST_BODY_BYTES`, `tower.rs:55`)
    /// would refuse writes that succeed today - engram bodies of 2.5 MB and
    /// 8.8 MB are documented in this project's own corpus
    /// (`research/2026-07-28-turso-sorter-spill.md`).
    ///
    /// Asserting equality with `crate::rest::MAX_TOOL_BODY_BYTES` rather than with
    /// a literal is the whole divergence guard: it fails the moment someone
    /// spells the number a second time. The MCP and REST surfaces differ on
    /// purpose (15 MiB against 10 MiB, room for a base64 file upload), so the
    /// guard is against a second spelling of this number, not against that
    /// difference.
    #[test]
    fn http_config_pins_the_session_mode_and_the_body_limit() {
        let cfg = http_config(&[], None);
        assert!(
            cfg.legacy_session_mode,
            "legacy clients keep their Mcp-Session-Id routing"
        );
        assert_eq!(
            cfg.max_request_body_bytes,
            crate::rest::MAX_TOOL_BODY_BYTES,
            "the MCP transport takes the tool body size, room for a full-size file"
        );
    }

    #[test]
    fn http_config_merges_loopback_with_configured_hosts() {
        let cfg = http_config(&["muthur.lan".to_string()], None);
        assert_eq!(
            cfg.allowed_hosts,
            vec!["localhost", "127.0.0.1", "::1", "muthur.lan"]
        );
    }

    /// The host of `service.public_url` is the operator's own name for this
    /// instance, so the transport answers it like a listed host.
    #[test]
    fn http_config_answers_the_public_url_host() {
        let cfg = http_config(&[], Some("https://kb.example/crystalline"));
        assert_eq!(
            cfg.allowed_hosts,
            vec!["localhost", "127.0.0.1", "::1", "kb.example"]
        );
        assert!(
            cfg.allowed_origins
                .contains(&"https://kb.example:*".to_string()),
            "{:?}",
            cfg.allowed_origins
        );
    }

    /// Origin validation is on wherever the `Host` guard is, with an origin
    /// list drawn from the same hosts, and off together with it under `*`.
    #[test]
    fn http_config_validates_the_origin_against_the_same_hosts() {
        let cfg = http_config(&["muthur.lan".to_string()], None);
        for origin in [
            "http://localhost:*",
            "http://[::1]:*",
            "https://muthur.lan:*",
        ] {
            assert!(
                cfg.allowed_origins.contains(&origin.to_string()),
                "{origin} in {:?}",
                cfg.allowed_origins
            );
        }
        let open = http_config(&["*".to_string()], None);
        assert!(open.allowed_origins.is_empty());
    }

    // classify_event: the raw prefix match must short-circuit before any
    // canonicalize syscall and the canonicalize fallback must still resolve an
    // event path reached through a symlinked root - the same matching the old
    // domains_for had - and each matched event reduces to the right DirtyKind.

    fn as_path(kind: &DirtyKind) -> Option<&str> {
        match kind {
            DirtyKind::Path(p) => Some(p.as_str()),
            _ => None,
        }
    }

    #[test]
    fn classify_event_matches_via_raw_prefix_without_canonicalizing() {
        // A path that does not exist on disk still matches through the raw
        // check, proving the fallback canonicalize call is never reached; a
        // vanished markdown path is a targeted delete candidate.
        let root = PathBuf::from("/some/canonical/root");
        let domains = vec![("domain".to_string(), root.clone())];
        let event_path = root.join("sub/does-not-exist.md");
        let hits = classify_event(&event_path, &domains);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "domain");
        assert_eq!(as_path(&hits[0].1), Some("sub/does-not-exist.md"));
    }

    /// A domain under the default root `~/.crystalline` has a hidden parent.
    /// The watcher classifies relative to the domain root, so a change in it
    /// is an ordinary path, live or vanished, and only a hidden segment below
    /// the root is ignored.
    #[test]
    fn classify_event_treats_a_domain_under_a_hidden_parent_as_ordinary() {
        let dir = tempfile::Builder::new().prefix("dotted").tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path())
            .unwrap()
            .join(".crystalline")
            .join("dom");
        std::fs::create_dir_all(root.join("topics")).unwrap();
        std::fs::write(root.join("topics/note.md"), "body").unwrap();
        let domains = vec![("dom".to_string(), root.clone())];

        let live = classify_event(&root.join("topics/note.md"), &domains);
        assert_eq!(live.len(), 1);
        assert_eq!(as_path(&live[0].1), Some("topics/note.md"));
        assert_eq!(
            as_path(&classify_in_root(&root.join("gone.md"), &root)),
            Some("gone.md")
        );

        std::fs::write(root.join(".hidden.md"), "x").unwrap();
        let hidden = classify_event(&root.join(".hidden.md"), &domains);
        assert!(matches!(hidden[0].1, DirtyKind::Ignore));
    }

    #[test]
    fn classify_event_returns_empty_when_no_root_matches() {
        let root = PathBuf::from("/some/canonical/root");
        let domains = vec![("domain".to_string(), root)];
        let event_path = PathBuf::from("/completely/unrelated/path/file.md");
        assert!(classify_event(&event_path, &domains).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn classify_event_matches_a_symlinked_event_path_via_canonicalize_fallback() {
        let base = tempfile::tempdir().unwrap();
        let real_root = base.path().join("real");
        std::fs::create_dir(&real_root).unwrap();
        std::fs::write(real_root.join("note.md"), "body").unwrap();
        // domain_roots stores the already-canonicalized root, so mirror that
        // here rather than the raw pre-canonicalize path.
        let canonical_root = std::fs::canonicalize(&real_root).unwrap();

        let link = base.path().join("link");
        std::os::unix::fs::symlink(&real_root, &link).unwrap();

        let domains = vec![("domain".to_string(), canonical_root)];
        // The event path travels through the symlink, so it does not textually
        // start with the canonical root: only the canonicalize fallback resolves
        // it, and the resolved markdown file is a targeted path.
        let event_path = link.join("note.md");

        let hits = classify_event(&event_path, &domains);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "domain");
        assert_eq!(as_path(&hits[0].1), Some("note.md"));
    }

    #[test]
    fn classify_event_escalates_on_a_directory() {
        // A directory event can hide markdown children notify never reports
        // individually, so it must fall back to a full rescan.
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let subdir = root.join("sub");
        std::fs::create_dir(&subdir).unwrap();
        let domains = vec![("domain".to_string(), root)];
        let hits = classify_event(&subdir, &domains);
        assert_eq!(hits.len(), 1);
        assert!(matches!(hits[0].1, DirtyKind::Escalate));
    }

    #[test]
    fn classify_event_ignores_a_live_non_markdown_file_and_hidden_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("scratch.txt"), "x").unwrap();
        std::fs::write(root.join(".hidden.md"), "x").unwrap();
        let domains = vec![("domain".to_string(), root.clone())];

        // A live non-markdown file is never indexed, so it is ignored.
        let txt = classify_event(&root.join("scratch.txt"), &domains);
        assert_eq!(txt.len(), 1);
        assert!(matches!(txt[0].1, DirtyKind::Ignore));

        // A hidden markdown file is pruned by the scan walk, so it is ignored.
        let hidden = classify_event(&root.join(".hidden.md"), &domains);
        assert_eq!(hidden.len(), 1);
        assert!(matches!(hidden[0].1, DirtyKind::Ignore));
    }

    #[test]
    fn classify_tracks_attachments_under_the_assets_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("assets/deep")).unwrap();
        std::fs::write(root.join("assets/shot.png"), "x").unwrap();
        std::fs::write(root.join("assets/deep/deck.pdf"), "x").unwrap();
        std::fs::write(root.join("assets/tool.exe"), "x").unwrap();
        std::fs::write(root.join("scratch.txt"), "x").unwrap();

        // An attachment that arrived behind the index (a pull, an editor) is a
        // targeted candidate, nested or not.
        assert!(
            matches!(classify_in_root(&root.join("assets/shot.png"), &root), DirtyKind::Path(p) if p == "assets/shot.png")
        );
        assert!(
            matches!(classify_in_root(&root.join("assets/deep/deck.pdf"), &root), DirtyKind::Path(p) if p == "assets/deep/deck.pdf")
        );
        // A vanished one is a targeted delete candidate rather than a full
        // rescan.
        assert!(
            matches!(classify_in_root(&root.join("assets/gone.png"), &root), DirtyKind::Path(p) if p == "assets/gone.png")
        );
        // A file the allowlist refuses is invisible to the walk either way, so
        // it never wakes a pass; neither does a non-markdown file outside the
        // reserved folder.
        assert!(matches!(
            classify_in_root(&root.join("assets/tool.exe"), &root),
            DirtyKind::Ignore
        ));
        assert!(matches!(
            classify_in_root(&root.join("scratch.txt"), &root),
            DirtyKind::Ignore
        ));
    }

    /// The Reflection's files wake a targeted pass, present or gone, as an
    /// engram attachment does; its baseline and a stray file never do.
    #[test]
    fn classify_tracks_files_under_the_reflection_assets_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("reflections/assets/deep")).unwrap();
        std::fs::create_dir_all(root.join("reflections/.reflected")).unwrap();
        std::fs::write(root.join("reflections/assets/deep/flow.png"), "x").unwrap();
        std::fs::write(root.join("reflections/assets/tool.exe"), "x").unwrap();
        std::fs::write(root.join("reflections/picture.png"), "x").unwrap();
        std::fs::write(root.join("reflections/.reflected/a.md"), "x").unwrap();
        assert!(matches!(
            classify_in_root(&root.join("reflections/assets/deep/flow.png"), &root),
            DirtyKind::Path(p) if p == "reflections/assets/deep/flow.png"
        ));
        assert!(matches!(
            classify_in_root(&root.join("reflections/assets/gone.png"), &root),
            DirtyKind::Path(p) if p == "reflections/assets/gone.png"
        ));
        assert!(matches!(
            classify_in_root(&root.join("reflections/assets/tool.exe"), &root),
            DirtyKind::Ignore
        ));
        assert!(matches!(
            classify_in_root(&root.join("reflections/picture.png"), &root),
            DirtyKind::Ignore
        ));
        assert!(matches!(
            classify_in_root(&root.join("reflections/.reflected/a.md"), &root),
            DirtyKind::Ignore
        ));
        assert!(matches!(
            classify_in_root(&root.join("reflections/.reflected/gone.md"), &root),
            DirtyKind::Ignore
        ));
        // Markdown that is no page is an engram while the switch is off, so
        // it wakes a pass as it did before the Reflection existed.
        std::fs::write(root.join("reflections/assets/notes.md"), "x").unwrap();
        assert!(matches!(
            classify_in_root(&root.join("reflections/assets/notes.md"), &root),
            DirtyKind::Path(p) if p == "reflections/assets/notes.md"
        ));
    }

    #[test]
    fn classify_event_escalates_on_a_vanished_non_markdown_path() {
        // A vanished non-markdown path is ambiguous - it may have been a
        // directory whose markdown children notify never reported - so it
        // escalates to a full rescan, the convergent safe side.
        let root = PathBuf::from("/some/canonical/root");
        let domains = vec![("domain".to_string(), root.clone())];
        let hits = classify_event(&root.join("was-a-dir"), &domains);
        assert_eq!(hits.len(), 1);
        assert!(matches!(hits[0].1, DirtyKind::Escalate));
    }

    // DirtyPaths: distinct paths accumulate until the cap, an overflow escalates
    // to a full rescan and full is sticky (a later path never un-escalates it).

    #[test]
    fn dirty_paths_accumulates_distinct_paths_under_the_cap() {
        let mut d = DirtyPaths::default();
        d.add("a.md".to_string());
        d.add("b.md".to_string());
        d.add("a.md".to_string()); // a duplicate does not double-count
        assert!(!d.full);
        assert_eq!(d.paths.len(), 2);
    }

    #[test]
    fn dirty_paths_overflow_past_the_cap_escalates_to_full() {
        let mut d = DirtyPaths::default();
        for i in 0..=MAX_DIRTY_PATHS {
            d.add(format!("f{i}.md"));
        }
        assert!(
            d.full,
            "past {MAX_DIRTY_PATHS} distinct paths the batch is full"
        );
        assert!(d.paths.is_empty(), "the paths are dropped once full");
    }

    #[test]
    fn dirty_paths_full_is_sticky() {
        let mut d = DirtyPaths::default();
        d.mark_full();
        d.add("a.md".to_string());
        assert!(d.full, "a later path never un-escalates a full batch");
        assert!(d.paths.is_empty());
    }

    // is_change: reads (opens, reads, a close after reading) are no change, so
    // the daemon's own sync walk cannot wake the watcher again; writes, creates,
    // removals and kinds a backend cannot name are.
    #[test]
    fn is_change_drops_reads_and_keeps_writes() {
        use notify::EventKind;
        use notify::event::{
            AccessKind, AccessMode, CreateKind, DataChange, ModifyKind, RemoveKind,
        };
        let reads = [
            EventKind::Access(AccessKind::Open(AccessMode::Any)),
            EventKind::Access(AccessKind::Open(AccessMode::Read)),
            EventKind::Access(AccessKind::Open(AccessMode::Write)),
            EventKind::Access(AccessKind::Read),
            EventKind::Access(AccessKind::Any),
            EventKind::Access(AccessKind::Other),
            EventKind::Access(AccessKind::Close(AccessMode::Read)),
            EventKind::Access(AccessKind::Close(AccessMode::Execute)),
        ];
        for kind in reads {
            assert!(!is_change(&kind), "{kind:?} is a read, not a change");
        }
        let changes = [
            EventKind::Access(AccessKind::Close(AccessMode::Write)),
            EventKind::Access(AccessKind::Close(AccessMode::Any)),
            EventKind::Create(CreateKind::File),
            EventKind::Create(CreateKind::Folder),
            EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            EventKind::Modify(ModifyKind::Any),
            EventKind::Remove(RemoveKind::File),
            EventKind::Any,
            EventKind::Other,
        ];
        for kind in changes {
            assert!(is_change(&kind), "{kind:?} may be a change");
        }
    }

    // watch_callback: a rescan notice queues a full rescan whatever its kind,
    // even on a read kind whose paths are dropped.
    #[test]
    fn watch_callback_never_drops_a_rescan_notice() {
        use notify::event::{AccessKind, AccessMode, Event, EventKind, Flag};
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let overflow = Arc::new(AtomicBool::new(false));
        let mut callback = watch_callback(tx, overflow.clone());
        callback(Ok(Event::new(EventKind::Access(AccessKind::Open(
            AccessMode::Any,
        )))
        .add_path(PathBuf::from("/roots/a/MANIFEST.md"))
        .set_flag(Flag::Rescan)));
        assert!(matches!(rx.try_recv(), Ok(WatchTick::Rescan)));
        assert!(rx.try_recv().is_err(), "the read's path is not queued");
        assert!(!overflow.load(Ordering::Relaxed));
    }

    // watch_callback: a read queues nothing, a write queues its path.
    #[test]
    fn watch_callback_forwards_writes_and_drops_reads() {
        use notify::event::{AccessKind, AccessMode, DataChange, Event, EventKind, ModifyKind};
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut callback = watch_callback(tx, Arc::new(AtomicBool::new(false)));
        let path = PathBuf::from("/roots/a/note.md");
        callback(Ok(Event::new(EventKind::Access(AccessKind::Open(
            AccessMode::Any,
        )))
        .add_path(path.clone())));
        callback(Ok(Event::new(EventKind::Access(AccessKind::Close(
            AccessMode::Read,
        )))
        .add_path(path.clone())));
        assert!(rx.try_recv().is_err(), "reads queue nothing");
        callback(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(path.clone())));
        assert!(matches!(rx.try_recv(), Ok(WatchTick::Path(p)) if p == path));
    }

    /// Regression for the Linux sync loop: inotify reports every open of a
    /// file or folder under a watched root, and the daemon's sync walk opens
    /// `MANIFEST.md` and every subfolder. Those events used to reach the
    /// debounce channel, a folder path escalated to a full rescan, and the
    /// rescan's own opens woke the watcher again, about three times a second
    /// on an idle domain. A real watcher on a domain with a subfolder must
    /// queue no tick while the domain is only read (a walk like a sync's),
    /// and must still queue one when a file is written.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reading_a_watched_domain_queues_no_tick() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        let sub = root.join("notes");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("MANIFEST.md"), "# Eng\n").unwrap();
        std::fs::write(sub.join("a.md"), "# A\n").unwrap();
        // Read everything once before the watch is armed, so a first-read
        // access-time update cannot show up as a change below.
        let walk = || {
            for dir in [&root, &sub] {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_file() {
                        let _ = std::fs::read_to_string(&path).unwrap();
                    }
                }
            }
        };
        walk();

        let (tx, mut rx) = tokio::sync::mpsc::channel(WATCH_TICK_CAPACITY);
        let overflow = Arc::new(AtomicBool::new(false));
        let mut watcher =
            notify::recommended_watcher(watch_callback(tx, overflow.clone())).unwrap();
        watcher.watch(&root, RecursiveMode::Recursive).unwrap();

        // Read the domain the way a sync walk does, three times over.
        for _ in 0..3 {
            walk();
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let mut stray = Vec::new();
        while let Ok(tick) = rx.try_recv() {
            stray.push(match tick {
                WatchTick::Path(path) => path.display().to_string(),
                WatchTick::Rescan => "rescan".to_string(),
            });
        }
        assert!(stray.is_empty(), "reads queued ticks: {stray:?}");
        assert!(!overflow.load(Ordering::Relaxed));

        // A write still reaches the channel, so the silence above is the
        // filter and not a watch that never fired.
        std::fs::write(sub.join("a.md"), "# A changed\n").unwrap();
        let tick = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("a write queues a tick")
            .unwrap();
        assert!(matches!(tick, WatchTick::Path(p) if p.ends_with("a.md")));
        drop(watcher);
    }

    // accumulate_tick: a rescan/overflow signal marks every watched domain full;
    // a single markdown event targets exactly that path.

    #[test]
    fn accumulate_tick_rescan_marks_every_watched_domain_full() {
        let domains = vec![
            ("a".to_string(), PathBuf::from("/roots/a")),
            ("b".to_string(), PathBuf::from("/roots/b")),
        ];
        let mut dirty: HashMap<String, DirtyPaths> = HashMap::new();
        accumulate_tick(&mut dirty, WatchTick::Rescan, &domains);
        assert!(dirty["a"].full);
        assert!(dirty["b"].full);
    }

    /// A domain whose folder cannot be watched is still walked by a full
    /// rescan, and counts as not armed until a watch works.
    #[test]
    fn a_rescan_covers_a_domain_whose_watch_is_not_armed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("late");
        let mut watcher = notify::recommended_watcher(|_| {}).unwrap();
        let mut watched = Watched::default();
        assert!(watched.add(&mut watcher, "late", root.clone()).is_err());
        assert!(!watched.is_armed("late", &root));
        let mut dirty: HashMap<String, DirtyPaths> = HashMap::new();
        accumulate_tick(&mut dirty, WatchTick::Rescan, &watched.domains);
        assert!(dirty.get("late").is_some_and(|work| work.full));

        std::fs::create_dir_all(&root).unwrap();
        watched.remove(&mut watcher, "late");
        assert!(watched.add(&mut watcher, "late", root.clone()).is_ok());
        assert!(watched.is_armed("late", &root));
        assert!(!watched.is_armed("late", tmp.path()), "another folder");
        assert_eq!(watched.domains.len(), 1);
    }

    // drain_overflow: a set flag escalates the flush to a full rescan of every
    // watched domain and clears itself; an unset flag leaves the flush alone.

    #[test]
    fn overflow_escalates_the_flush_to_a_full_rescan() {
        let domains = vec![
            ("a".to_string(), PathBuf::from("/roots/a")),
            ("b".to_string(), PathBuf::from("/roots/b")),
        ];
        let mut dirty: HashMap<String, DirtyPaths> = HashMap::new();
        // One targeted path was queued before the burst overflowed.
        accumulate_tick(
            &mut dirty,
            WatchTick::Path(PathBuf::from("/roots/a/note.md")),
            &domains,
        );
        let overflow = AtomicBool::new(true);

        assert!(drain_overflow(&overflow, &mut dirty, &domains));
        assert!(dirty["a"].full, "the domain with queued paths goes full");
        assert!(dirty["b"].full, "every watched domain goes full");
        assert!(dirty["a"].paths.is_empty(), "targeted paths are dropped");
        assert!(
            !overflow.load(Ordering::Relaxed),
            "the flag is cleared as it is read"
        );

        // A following flush with no new overflow stays targeted.
        let mut next: HashMap<String, DirtyPaths> = HashMap::new();
        accumulate_tick(
            &mut next,
            WatchTick::Path(PathBuf::from("/roots/a/note.md")),
            &domains,
        );
        assert!(!drain_overflow(&overflow, &mut next, &domains));
        assert!(!next["a"].full);
        assert!(next["a"].paths.contains("note.md"));
        assert!(!next.contains_key("b"), "untouched domains stay untouched");
    }

    #[test]
    fn a_full_watch_channel_sets_the_overflow_flag() {
        // The capacity is what the callback pushes into; a burst past it must set
        // the flag rather than block a notify thread or drop a change silently.
        let (tx, _rx) = tokio::sync::mpsc::channel::<WatchTick>(2);
        let overflow = AtomicBool::new(false);
        for i in 0..3 {
            if tx
                .try_send(WatchTick::Path(PathBuf::from(format!("/x/{i}.md"))))
                .is_err()
            {
                overflow.store(true, Ordering::Relaxed);
            }
        }
        assert!(overflow.load(Ordering::Relaxed), "the third push overflows");
    }

    #[test]
    fn accumulate_tick_a_single_markdown_event_targets_that_path() {
        let root = PathBuf::from("/roots/a");
        let domains = vec![("a".to_string(), root.clone())];
        let mut dirty: HashMap<String, DirtyPaths> = HashMap::new();
        // A vanished markdown path (delete candidate) is targeted, not full.
        accumulate_tick(&mut dirty, WatchTick::Path(root.join("note.md")), &domains);
        assert!(!dirty["a"].full);
        assert!(dirty["a"].paths.contains("note.md"));
    }

    /// An edit of a domain's root MANIFEST reaches the targeted sync as the
    /// exact relative path `MANIFEST.md`, which is what that pass looks for
    /// to refresh the name the domain declares.
    #[test]
    fn a_root_manifest_edit_targets_the_manifest_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("MANIFEST.md"), "---\ntype: manifest\n---\n").unwrap();
        let domains = vec![("a".to_string(), root.clone())];
        let mut dirty: HashMap<String, DirtyPaths> = HashMap::new();
        accumulate_tick(
            &mut dirty,
            WatchTick::Path(root.join("MANIFEST.md")),
            &domains,
        );
        assert!(!dirty["a"].full);
        assert_eq!(
            dirty["a"].paths.iter().collect::<Vec<_>>(),
            vec!["MANIFEST.md"]
        );
    }

    #[test]
    fn classify_ignores_the_okf_reserved_filenames() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("runbooks")).unwrap();
        std::fs::write(root.join("index.md"), "# Contents\n").unwrap();
        std::fs::write(root.join("runbooks/log.md"), "# Log\n").unwrap();
        std::fs::write(root.join("runbooks/a.md"), "---\ntype: engram\n---\n").unwrap();

        // A generated index file (and a log file) must never feed the dirty-path
        // loop; an ordinary engram beside them still does.
        assert!(matches!(
            classify_in_root(&root.join("index.md"), root),
            DirtyKind::Ignore
        ));
        assert!(matches!(
            classify_in_root(&root.join("runbooks/log.md"), root),
            DirtyKind::Ignore
        ));
        assert!(
            matches!(classify_in_root(&root.join("runbooks/a.md"), root), DirtyKind::Path(p) if p == "runbooks/a.md")
        );
        // A vanished reserved file is ignored too, rather than escalating to a
        // full rescan or being taken for a delete candidate.
        assert!(matches!(
            classify_in_root(&root.join("runbooks/index.md"), root),
            DirtyKind::Ignore
        ));
    }

    // The one-time setup token exists for exactly one reason: on a bind other
    // machines can reach there is no loopback peer to trust, so the wizard needs
    // a secret the operator reads off the startup output. A bind only this
    // machine can reach protects nothing by having one, so it gets none, and an
    // instance that already has an account has no wizard left to protect.

    /// An accounts database path inside a temporary directory, with the first
    /// admin already created when `seeded`. The file is the same shape
    /// `web_auth_db_path()` names in a real state directory; the directory is
    /// this test's own, so nothing here can reach the one a person serves from.
    async fn accounts_db(seeded: bool) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("web-auth.db");
        if seeded {
            let store = crate::rest::AuthStore::open(&path)
                .await
                .expect("opening a fresh accounts database");
            assert!(
                store
                    .add_first_admin("ada", "Ada", "correct horse battery")
                    .await
                    .expect("creating the first admin"),
                "the first admin is created by this call"
            );
        }
        (dir, path)
    }

    fn assert_is_a_setup_token(token: &str) {
        assert_eq!(token.len(), 32, "32 hex characters: {token}");
        assert!(
            token.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
            "lower-case hex, nothing a terminal font can confuse: {token}"
        );
    }

    /// The value `setup_token_for` hands the HTTP surface, with no operator
    /// token set: the minted one.
    async fn minted(addr: &str, accounts: Option<&Path>) -> Option<String> {
        setup_token_for(addr, accounts, None)
            .await
            .map(|t| t.value().to_string())
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    fn no_files(_: &Path) -> std::io::Result<String> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such file",
        ))
    }

    const LONG: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn the_setup_token_is_read_plain_and_from_a_file() {
        assert_eq!(configured_setup_token(env(&[]), no_files).unwrap(), None);
        let plain = configured_setup_token(env(&[("CRYSTALLINE_SETUP_TOKEN", LONG)]), no_files)
            .unwrap()
            .unwrap();
        assert_eq!(
            (plain.value(), plain.var()),
            (LONG, "CRYSTALLINE_SETUP_TOKEN")
        );
        let file = configured_setup_token(
            env(&[("CRYSTALLINE_SETUP_TOKEN_FILE", "/run/secrets/setup")]),
            |p: &Path| {
                assert_eq!(p, Path::new("/run/secrets/setup"));
                Ok(format!("{LONG}\r\n"))
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (file.value(), file.var()),
            (LONG, "CRYSTALLINE_SETUP_TOKEN_FILE")
        );
        let both = configured_setup_token(
            env(&[
                ("CRYSTALLINE_SETUP_TOKEN", LONG),
                ("CRYSTALLINE_SETUP_TOKEN_FILE", "/run/secrets/setup"),
            ]),
            no_files,
        )
        .unwrap_err();
        assert_eq!(
            both,
            "CRYSTALLINE_SETUP_TOKEN and CRYSTALLINE_SETUP_TOKEN_FILE are both set; keep one"
        );
    }

    #[test]
    fn a_setup_token_under_thirty_two_characters_is_refused_naming_the_variable() {
        let short = &LONG[..31];
        let err = configured_setup_token(env(&[("CRYSTALLINE_SETUP_TOKEN", short)]), no_files)
            .unwrap_err();
        assert_eq!(
            err,
            "CRYSTALLINE_SETUP_TOKEN is shorter than 32 characters; set one with at least 32"
        );
        assert!(!err.contains(short), "the value is never repeated: {err}");
        let err = configured_setup_token(
            env(&[("CRYSTALLINE_SETUP_TOKEN_FILE", "/s")]),
            |_: &Path| Ok("short\n".to_string()),
        )
        .unwrap_err();
        assert!(
            err.starts_with("CRYSTALLINE_SETUP_TOKEN_FILE is shorter than 32"),
            "{err}"
        );
    }

    #[test]
    fn a_whitespace_only_setup_token_is_refused_naming_the_variable() {
        let blank = " ".repeat(40);
        let err = configured_setup_token(env(&[("CRYSTALLINE_SETUP_TOKEN", &blank)]), no_files)
            .unwrap_err();
        assert_eq!(err, "CRYSTALLINE_SETUP_TOKEN is empty; set a real token");
        let err = configured_setup_token(
            env(&[("CRYSTALLINE_SETUP_TOKEN_FILE", "/s")]),
            |_: &Path| Ok(format!("{blank}\n")),
        )
        .unwrap_err();
        assert_eq!(
            err,
            "CRYSTALLINE_SETUP_TOKEN_FILE is empty; set a real token"
        );
    }

    /// A set token is used where a minted one would be, and only there: a
    /// loopback bind needs none, an instance with an account has no setup
    /// left. It is never printed, so it is not a minted one.
    #[tokio::test]
    async fn a_configured_setup_token_is_used_instead_of_a_minted_one() {
        let configured =
            || configured_setup_token(env(&[("CRYSTALLINE_SETUP_TOKEN", LONG)]), no_files).unwrap();
        let (dir, accounts) = accounts_db(false).await;
        let token = setup_token_for("0.0.0.0:7411", Some(&accounts), configured())
            .await
            .unwrap();
        assert_eq!(token.value(), LONG);
        assert_eq!(token.shown(), None, "a set token is never printed");
        assert!(
            setup_token_for("127.0.0.1:7411", Some(&accounts), configured())
                .await
                .is_none()
        );
        drop(dir);
        let (dir, accounts) = accounts_db(true).await;
        assert!(
            setup_token_for("0.0.0.0:7411", Some(&accounts), configured())
                .await
                .is_none(),
            "it stops working once the first admin exists"
        );
        drop(dir);
        let minted = setup_token_for("0.0.0.0:7411", None, None).await.unwrap();
        assert_eq!(
            minted.shown(),
            Some(minted.value()),
            "a minted token is printed once"
        );
    }

    #[test]
    fn the_configured_setup_line_names_the_variable_only() {
        assert_eq!(
            configured_setup_line("http://0.0.0.0:7411", "CRYSTALLINE_SETUP_TOKEN_FILE"),
            "first-run setup (create the first admin at http://0.0.0.0:7411) takes the setup token from CRYSTALLINE_SETUP_TOKEN_FILE"
        );
    }

    /// A reachable bind on an instance with no account yet is the case the
    /// whole feature exists for: the token is minted, and the accounts database
    /// that does not exist yet is the normal first-run state rather than a
    /// failure to report.
    #[tokio::test]
    async fn a_reachable_bind_mints_a_token_while_no_account_exists() {
        let (dir, accounts) = accounts_db(false).await;
        assert!(
            !accounts.exists(),
            "the first run this test is about starts with no accounts database at all"
        );
        // A host name that is not the literal `localhost` is treated as
        // reachable: the token is additive (a loopback peer never needs it), so
        // the unknown case fails towards having one.
        for addr in [
            "0.0.0.0:7411",
            "192.168.1.5:7411",
            "[::]:7411",
            "[2001:db8::1]:7411",
            "fluid.example:7411",
        ] {
            let token = minted(addr, Some(&accounts))
                .await
                .unwrap_or_else(|| panic!("{addr} is reachable from elsewhere and needs a token"));
            assert_is_a_setup_token(&token);
        }
        assert_ne!(
            minted("0.0.0.0:7411", Some(&accounts)).await,
            minted("0.0.0.0:7411", Some(&accounts)).await,
            "drawn fresh every time, so one serve process's token is its own"
        );
        drop(dir);
    }

    /// The bug this gate fixes: a reachable bind on an instance that already
    /// has an account minted a fresh secret into the log on every restart,
    /// under a line offering a first admin that `POST /auth/setup` answers
    /// `410 Gone` to. Nothing is drawn there now.
    #[tokio::test]
    async fn a_reachable_bind_mints_nothing_once_an_account_exists() {
        let (dir, accounts) = accounts_db(true).await;
        for addr in [
            "0.0.0.0:7411",
            "192.168.1.5:7411",
            "[::]:7411",
            "fluid.example:7411",
        ] {
            assert_eq!(
                minted(addr, Some(&accounts)).await,
                None,
                "{addr} serves an instance whose first-run setup is closed for good"
            );
        }
        drop(dir);
    }

    /// A bind only this machine can reach gets no token whatever the accounts
    /// database says, and is answered without opening it: the setup handler
    /// authorizes a loopback peer on the peer address itself.
    #[tokio::test]
    async fn a_loopback_bind_mints_nothing_either_way() {
        for seeded in [false, true] {
            let (dir, accounts) = accounts_db(seeded).await;
            for addr in [
                "127.0.0.1:7411",
                "127.0.0.1:0",
                "127.7.7.7:7411",
                "[::1]:7411",
                "localhost:7411",
            ] {
                assert_eq!(
                    minted(addr, Some(&accounts)).await,
                    None,
                    "{addr} can only be reached from this machine"
                );
            }
            if !seeded {
                assert!(
                    !accounts.exists(),
                    "a loopback bind is answered before the accounts database is opened"
                );
            }
            drop(dir);
        }
    }

    /// An accounts database that cannot be read is answered the way a first run
    /// is, so a remote operator is never locked out of the wizard by a broken
    /// file. Printing a token that cannot be spent is noise; withholding one
    /// that can be is the failure that matters. A directory where the file
    /// belongs is the portable way to make `open` fail, and the assertion above
    /// the call pins that it really does.
    #[tokio::test]
    async fn an_unreadable_accounts_database_still_mints_a_token() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let accounts = dir.path().join("web-auth.db");
        std::fs::create_dir(&accounts).expect("a directory where the database belongs");
        assert!(
            crate::rest::AuthStore::open(&accounts).await.is_err(),
            "a directory at the database path is a database that cannot be opened"
        );
        let token = minted("0.0.0.0:7411", Some(&accounts))
            .await
            .expect("a database that cannot be read must not withhold the first-run secret");
        assert_is_a_setup_token(&token);
        // The same fail-open answer with no path to ask at all, which is what a
        // machine with no resolvable state directory hands in.
        let token = minted("0.0.0.0:7411", None)
            .await
            .expect("no accounts path to ask is not an answer of 'an account exists'");
        assert_is_a_setup_token(&token);
    }

    #[test]
    fn the_setup_token_lines_name_the_address_and_say_it_is_said_once() {
        let lines = setup_token_lines("http://0.0.0.0:7411", "a1b2c3d4e5f60718293a4b5c6d7e8f90");
        assert_eq!(
            lines[0],
            "first-run setup token (create the first admin at http://0.0.0.0:7411): a1b2c3d4e5f60718293a4b5c6d7e8f90"
        );
        assert_eq!(
            lines[1],
            "this token is not shown again; a restart mints a new one"
        );
        assert!(
            !lines[1].contains("a1b2c3d4e5f60718293a4b5c6d7e8f90"),
            "the caveat line carries no secret of its own"
        );
    }

    /// That line is read by a person on another machine, so it names the
    /// public address where there is one and the bind as given otherwise -
    /// never the loopback rewrite, which is right only for this machine.
    #[test]
    fn the_setup_token_line_names_the_public_url_when_one_is_configured() {
        let mut config = GlobalConfig::default();
        assert_eq!(
            setup_address(&config, "0.0.0.0:7411"),
            "http://0.0.0.0:7411"
        );

        config.service = Some(crystalline_core::config::ServiceConfig {
            public_url: Some("https://kb.example.com".to_string()),
            ..Default::default()
        });
        assert_eq!(
            setup_address(&config, "0.0.0.0:7411"),
            "https://kb.example.com"
        );
    }

    /// The foreground banner's copyright line, printed right after
    /// `crystalline {version} serving on ...` outside the `is_terminal`
    /// guard so a redirected foreground run's stderr still carries it (see
    /// [`COPYRIGHT_LINE`] for why `--daemon` does not). Names the same
    /// copyright holder, license and source `crates/cli/src/main.rs`'s
    /// `VERSION_BLOCK` does, both read from the environment so a Cargo.toml
    /// change carries.
    #[test]
    fn the_banner_copyright_line_names_the_license_and_the_source() {
        assert_eq!(
            COPYRIGHT_LINE,
            format!(
                "Copyright (C) 2026 Jordi Böhme - {} - {}",
                env!("CARGO_PKG_LICENSE"),
                env!("CARGO_PKG_REPOSITORY")
            )
        );
    }

    /// Every file the setup token lives in, with the name a failure message
    /// says out loud. `include_str!` resolves against this file, so the two
    /// `rest` entries are the token's other two homes: `rest/mod.rs` stores it
    /// (`RestState::setup_token`, `with_setup_token`, `setup_token()`) and
    /// `rest/auth.rs` is its only reader (`SetupBody::token`,
    /// `authorize_setup`). Neither writes any output today, which is exactly
    /// when a guard is worth installing: the gap is vacuous now and would not
    /// be noticed the day somebody fills it.
    const TOKEN_BEARING_SOURCES: [(&str, &str); 3] = [
        ("daemon.rs", include_str!("daemon.rs")),
        ("rest/mod.rs", include_str!("../../rest/src/lib.rs")),
        ("rest/auth.rs", include_str!("../../rest/src/auth.rs")),
    ];

    /// The output macros none of those three files may spell the token into.
    /// `say_err!` is in the list even though the startup banner prints the
    /// token with it: the banner prints the strings [`setup_token_lines`]
    /// built, so no output macro anywhere needs the secret's own name, and
    /// under `--daemon` stderr IS the daemon log file.
    ///
    /// `eprintln!` sits ahead of `println!` because it ends in one: a scan for
    /// the shorter name matches inside the longer one, and this order is what
    /// makes a failure name the macro that is actually written there.
    const OUTPUT_CALLS: [&str; 9] = [
        "tracing::",
        "log::",
        "say_err!",
        "say_out!",
        "say::err(",
        "say::out(",
        "eprintln!",
        "println!",
        "dbg!",
    ];

    /// Security invariant 3, guarded at the source: the token is named in the
    /// startup output and nowhere else. The startup emission goes through
    /// [`setup_token_lines`], whose text the test above pins, so an output call
    /// that spells the variable itself is by definition a second appearance.
    ///
    /// The scan rejects the bare name `token` as well as `setup_token`, because
    /// the HTTP spawn arm rebinds the secret as `token` before handing it to
    /// [`http_service`] and the endpoint's own failure warnings sit right beside
    /// that binding: a log line there spelling `{token}` would leak the secret
    /// into the daemon log with every test in the tree still green.
    ///
    /// Two predicates, unioned, because neither alone covers the ways these
    /// files actually write an output call:
    ///
    /// 1. Per INVOCATION: from the macro path to the balanced close of its
    ///    argument list. The warnings in that arm are multi-line (rustfmt keeps
    ///    them that way, the sentences being long), so their format string sits
    ///    on a different line from the `tracing::` that opens the call, and a
    ///    per-line scan sails straight past the edit this guard exists to catch.
    ///    Delimiting on the next `;` instead would be worse than useless here:
    ///    all three warnings in that arm carry a semicolon INSIDE their format
    ///    string, so the slice would end after ~78 characters and everything
    ///    after the remedy's semicolon - exactly where a careless edit lands -
    ///    would go unread.
    /// 2. Per LINE, the predicate this guard shipped with: an output call and
    ///    `token` on one line. Kept so a call the paren walk delimits
    ///    differently, or skips, can never regress out of coverage.
    ///
    /// What the scan deliberately does NOT read is comment-only lines, blanked
    /// by [`served_source`] before either predicate runs. A comment emits
    /// nothing at runtime, so flagging one is a false positive - and the
    /// alternative is worse than a false positive: `rest/auth.rs` carries a doc
    /// comment that names `tracing::debug!` and the token in one sentence
    /// precisely to warn the next person off deriving [`Debug`] for
    /// `SetupBody`, and rewording that warning to please a source scan would
    /// trade the documentation of the hazard for the check on it. The next test
    /// pins that trade shut. Blanking keeps the line numbering, so a failure
    /// still names the right line.
    ///
    /// Honest about the rest of it, so nobody mistakes a limit for a hole:
    ///
    /// - The paren walk counts parentheses without parsing string literals, so
    ///   a literal holding an unmatched `(` or `)` would skew it. The literals
    ///   here balance (`({err})`, `(os error 48)`), and an unbalanced one panics
    ///   with the offending text rather than silently truncating the slice.
    /// - A path that is not a macro call (`tracing::Level::INFO`) is skipped by
    ///   predicate 1 and left to predicate 2.
    /// - Only comment-ONLY lines are blanked, never a `//` inside a line, which
    ///   in these files is always a `http://` in a string literal. Block
    ///   comments are not handled and none of the three files uses one; a
    ///   stripper for them would be actively dangerous here, since the `*/*`
    ///   inside daemon.rs's own doc comments would open one and swallow the
    ///   rest of the file.
    /// - A source scan cannot see the token under another name: rebind it, move
    ///   it into a struct field read as `self.secret`, and no text search finds
    ///   it. That residual is accepted. The guard catches the careless edit,
    ///   which is the one that actually happens.
    #[test]
    fn the_setup_token_is_never_spelled_into_a_log_call() {
        for (file, source) in TOKEN_BEARING_SOURCES {
            assert_no_logged_token(file, &served_source(source));
        }
    }

    /// The comment above is a load-bearing part of the guard, so this pins both
    /// halves of it: `rest/auth.rs` still carries a comment naming an output
    /// call and the token in one breath, and the guard is green with it there.
    /// Deleting that warning to quiet a scan is the swap this test exists to
    /// make visible; if it moves or is reworded, point this test at the new
    /// wording rather than dropping it, because without such a line nothing
    /// proves the comment blanking works at all.
    #[test]
    fn a_comment_naming_a_log_call_and_the_token_is_prose_the_guard_reads_past() {
        let auth = include_str!("../../rest/src/auth.rs");
        let warning = auth.lines().find(|line| {
            line.trim_start().starts_with("//")
                && line.contains("token")
                && OUTPUT_CALLS.iter().any(|call| line.contains(call))
        });
        assert!(
            warning.is_some(),
            "rest/auth.rs no longer warns, in a comment, that the token is one output call away \
             from a log file - that warning is why nobody derives Debug for SetupBody"
        );
        assert_no_logged_token("rest/auth.rs", &served_source(auth));
    }

    /// A daemon that left its console holds no standard handle any more. One
    /// that is kept has a number Windows gives out again, so a print fails
    /// with "access denied" or lands in another file (issue #268).
    #[cfg(windows)]
    #[test]
    fn leaving_the_console_leaves_no_standard_handle_behind() {
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
        };
        let all = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
        // SAFETY: the calls only read and write this process's table of
        // standard handles; the test's own ones are put back before anything
        // is printed.
        let (before, after) = unsafe {
            let before = all.map(|which| GetStdHandle(which));
            leave_console();
            let after = all.map(|which| GetStdHandle(which));
            for (which, handle) in all.into_iter().zip(before) {
                SetStdHandle(which, handle);
            }
            (before, after)
        };
        assert!(before.iter().any(|h| !h.is_null()), "{before:?}");
        assert!(after.iter().all(|h| h.is_null()), "{after:?}");
    }

    /// The guard finds the token in every way to print a line, also when the
    /// name stands on another line than the call.
    #[test]
    fn the_guard_reads_every_output_call() {
        for call in OUTPUT_CALLS {
            let open = match call {
                "tracing::" | "log::" => format!("{call}info!("),
                call if call.ends_with('(') => call.to_string(),
                call => format!("{call}("),
            };
            let source = format!("fn f() {{\n    {open}\n        \"{{token}}\"\n    );\n}}");
            let caught = std::panic::catch_unwind(|| assert_no_logged_token("sample.rs", &source));
            assert!(caught.is_err(), "the guard reads past {call}");
        }
    }

    /// The part of a source file that runs in a daemon: everything above its
    /// `#[cfg(test)]` module, with comment-only lines blanked out so the guard
    /// reads code rather than prose. A file with no test module is taken whole,
    /// which `split` gives for free; all three have one today. Blanking rather
    /// than dropping keeps every following line at its own number.
    fn served_source(source: &str) -> String {
        source
            .split("#[cfg(test)]")
            .next()
            .unwrap()
            .lines()
            .map(|line| {
                if line.trim_start().starts_with("//") {
                    ""
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The guard's predicate over one file's served region, split out from the
    /// test so the same code can be run over a scratch copy of any of the three
    /// files when the guard's own coverage is being proved. `file` is carried
    /// rather than hardcoded because "daemon.rs:403" says nothing useful when
    /// the hit is in `rest/auth.rs`.
    fn assert_no_logged_token(file: &str, served: &str) {
        for macro_path in OUTPUT_CALLS {
            for (at, _) in served.match_indices(macro_path) {
                let Some(call) = output_call(&served[at..]) else {
                    continue;
                };
                assert!(
                    !call.contains("token"),
                    "{file}:{} logs the setup token: {}",
                    served[..at].lines().count(),
                    call.split_whitespace().collect::<Vec<_>>().join(" ")
                );
            }
        }
        for (n, line) in served.lines().enumerate() {
            let Some(macro_path) = OUTPUT_CALLS.iter().find(|call| line.contains(**call)) else {
                continue;
            };
            assert!(
                !line.contains("token"),
                "{file}:{} logs the setup token through {macro_path}: {}",
                n + 1,
                line.trim()
            );
        }
    }

    /// The text of the output macro invocation that starts at `rest[0]`, from
    /// the macro name through the balanced close of its argument list. `None`
    /// when it opens no argument list at all, which is a path
    /// (`tracing::Level::INFO`) rather than a call.
    /// `say::err(` and `say::out(` are functions and are read like the macros.
    fn output_call(rest: &str) -> Option<&str> {
        let open = rest.find('(')?;
        let name = rest[..open].trim_end();
        if !name.ends_with('!') && !matches!(name, "say::err" | "say::out") {
            return None;
        }
        let mut depth = 0usize;
        for (i, ch) in rest[open..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&rest[..open + i + 1]);
                    }
                }
                _ => {}
            }
        }
        panic!(
            "an output call's parentheses never balance, so this guard cannot read it: {}",
            &rest[..rest.len().min(200)]
        );
    }

    /// Serializes the tests of this binary that install a vault, which is
    /// process-global, and clears the registry on both ends, so a threaded
    /// `cargo test` never shows one test's vault to another.
    #[cfg(feature = "postgres")]
    struct VaultGuard {
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    #[cfg(feature = "postgres")]
    impl VaultGuard {
        fn take() -> VaultGuard {
            static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            crystalline_remote::vault::clear();
            VaultGuard { _serial: serial }
        }
    }

    #[cfg(feature = "postgres")]
    impl Drop for VaultGuard {
        fn drop(&mut self) {
            crystalline_remote::vault::clear();
        }
    }

    /// A sign-in a server rotates while the daemon stops lands in the vault
    /// before the database is released: after the stop the row holds the
    /// rotated pair. The side channel answers only while the lock is held,
    /// so a save after the release would have been lost.
    #[cfg(feature = "postgres")]
    #[tokio::test(flavor = "multi_thread")]
    async fn rotated_server_credential_saved_before_release() {
        use crystalline_index::postgres::{
            Acquired, OwnerIdentity, PgOwner, PgTarget, PostgresStore, ScratchSchema,
        };
        use crystalline_remote::sealed::SealKey;
        use crystalline_remote::{
            Connection, CredentialKind, ServerCredential, ServerCredentialStore, SourceRecord,
            vault,
        };

        let Some(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL")
            .ok()
            .filter(|u| !u.is_empty())
        else {
            eprintln!("skipped: CRYSTALLINE_TEST_POSTGRES_URL is not set");
            return;
        };
        let scratch = ScratchSchema::new(&url, "rotsave");
        drop(
            PostgresStore::open_in_schema_with_readers(&url, scratch.name(), 0)
                .await
                .unwrap(),
        );
        let target = PgTarget {
            url: url.clone(),
            schema: Some(scratch.name().to_string()),
            iam: None,
        };
        let identity = |tag: &str| OwnerIdentity {
            instance_id: format!("{tag}-0000-4000-8000-000000000000"),
            label: tag.to_string(),
            command: None,
            version: "0.33.0-test".to_string(),
        };
        let key = || SealKey::from_bytes([9; 32]);
        let owner = Arc::new(PgOwner::start(target.clone(), identity("rotsavea")).unwrap());
        assert!(matches!(
            owner.try_acquire().await.unwrap(),
            Acquired::Held { .. }
        ));
        let _guard = VaultGuard::take();
        vault::install(
            Arc::new(crystalline_engine::vault::PgVault::new(
                owner.side(),
                key().key_id(),
            )),
            key(),
        );

        // A token endpoint that rotates the pair, slowly enough that the
        // call which started the refresh gives up first.
        let live = Arc::new(std::sync::Mutex::new("cor_0".to_string()));
        let fake_live = live.clone();
        let app = axum::Router::new().route(
            "/api/v1/oauth/token",
            axum::routing::post(move |body: String| {
                let live = fake_live.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let presented = body
                        .split('&')
                        .find_map(|p| p.strip_prefix("refresh_token="))
                        .unwrap_or("")
                        .to_string();
                    let mut live = live.lock().unwrap();
                    if presented != *live {
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            axum::Json(serde_json::json!({ "error": "invalid_grant" })),
                        );
                    }
                    *live = "cor_1".to_string();
                    (
                        axum::http::StatusCode::OK,
                        axum::Json(serde_json::json!({
                            "access_token": "coa_1",
                            "token_type": "Bearer",
                            "expires_in": 3600,
                            "refresh_token": "cor_1",
                        })),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let record = SourceRecord {
            url: server.clone(),
            name: "acme".to_string(),
            account: "keeper".to_string(),
            kind: CredentialKind::Oauth,
            token_endpoint: Some(format!("{server}/api/v1/oauth/token")),
            revocation_endpoint: None,
            connected_at: crystalline_core::time::now(),
            mounts: Vec::new(),
            domains: None,
            from_env: false,
        };
        let tmp = tempfile::tempdir().unwrap();
        let remote_dir = tmp.path().to_path_buf();
        let expired = ServerCredential::oauth(
            "coa_0".to_string(),
            "cor_0".to_string(),
            3600,
            "coc_test".to_string(),
            server.clone(),
            "keeper".to_string(),
            crystalline_core::time::now() - crystalline_core::time::hours(2),
        );
        let (opened, dir) = (record.clone(), remote_dir.clone());
        let connection = tokio::task::spawn_blocking(move || {
            ServerCredentialStore::save_resolving(&opened.key(), &opened.host_dir(&dir), &expired)
                .unwrap();
            Connection::open(opened, &dir).unwrap()
        })
        .await
        .unwrap();

        // The call gives up; its refresh goes on and is still running when
        // the stop begins.
        let gave_up = connection
            .ctl_within(
                serde_json::json!({ "v": 1, "cmd": "status" }),
                Duration::from_millis(50),
            )
            .await;
        assert!(gave_up.is_err(), "{gave_up:?}");
        let departure = Departure::begin_held(
            Arc::new(std::sync::Mutex::new(None)),
            Duration::from_secs(3600),
        );
        settle_sign_ins_then_release(
            &departure,
            Some(&crate::standby::PgHeld::holding(owner.clone())),
        )
        .await;
        assert_eq!(*live.lock().unwrap(), "cor_1", "the server rotated");
        drop(owner);

        // After the stop, the next owner reads the rotated pair.
        let next = PgOwner::start(target, identity("rotsaveb")).unwrap();
        for _ in 0..100 {
            if matches!(next.try_acquire().await.unwrap(), Acquired::Held { .. }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        vault::install(
            Arc::new(crystalline_engine::vault::PgVault::new(
                next.side(),
                key().key_id(),
            )),
            key(),
        );
        let saved = tokio::task::spawn_blocking(move || {
            ServerCredentialStore::resolve_and_load(&record.key(), &record.host_dir(&remote_dir))
                .unwrap()
        })
        .await
        .unwrap();
        assert_eq!(saved.0.kind(), "vault");
        let saved = saved.1.expect("the row exists after the stop");
        assert_eq!(saved.refresh_token.as_deref(), Some("cor_1"));
        assert_eq!(saved.access_token, "coa_1");
        next.release().await.unwrap();
    }
}
