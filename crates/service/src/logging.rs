//! Log format and embedding thread count, both chosen from the environment
//! because they are needed before the config overlay loads.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

pub use crystalline_core::log_format::{LOG_FORMAT_VAR, LogFormat, parse_log_format};

/// Set once the JSON subscriber is the one installed.
static JSON_LOGS: AtomicBool = AtomicBool::new(false);

/// Whether this process logs JSON, so plain stderr lines would break it.
pub fn json_logs() -> bool {
    JSON_LOGS.load(Ordering::Relaxed)
}

/// Prints a console line to stderr, or logs it at info level in JSON mode.
pub fn console_line(line: &str) {
    if json_logs() {
        tracing::info!(target: "crystalline_service::daemon", "{line}");
    } else {
        crystalline_core::say_err!("{line}");
    }
}

/// Like [`console_line`] for a warning. Text mode prints the
/// `crystalline warning: ` prefix; JSON mode logs at warn level without it.
pub fn console_warning(line: &str) {
    if json_logs() {
        tracing::warn!(target: "crystalline_service::daemon", "{line}");
    } else {
        crystalline_core::say_err!("crystalline warning: {line}");
    }
}

/// Logs a panic as an error event instead of the default hook's plain
/// stderr text, in both formats, so a panic reaches the same log as every
/// other line. The panic itself still unwinds or aborts as before.
///
/// A panic is never lost: when the event would go nowhere (a filter turns
/// off target `crystalline` at ERROR, or the panic happened inside the
/// subscriber or its writer, where tracing drops the event), the hook that
/// was installed before runs instead, which by default prints to stderr.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(panic_hook(previous));
}

/// The hook [`install_panic_hook`] installs, in front of `previous`.
type PanicHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static>;

fn panic_hook(previous: PanicHook) -> PanicHook {
    Box::new(move |info| {
        if !log_panic(info) {
            previous(info);
        }
    })
}

/// One ERROR `panic` line: the thread, where it panicked, what it said, and
/// a backtrace when `RUST_BACKTRACE` asks for one. `false` when the line
/// would go nowhere, so the caller can say it another way.
fn log_panic(info: &std::panic::PanicHookInfo<'_>) -> bool {
    // Inside the subscriber (a panic in it or its writer) tracing hands
    // the event to a dispatcher that drops it.
    let live = tracing::dispatcher::get_default(|dispatch| {
        !dispatch.is::<tracing::subscriber::NoSubscriber>()
    });
    if !live || !tracing::enabled!(target: "crystalline", tracing::Level::ERROR) {
        return false;
    }
    let payload = crystalline_engine::request_id::panic_payload(info.payload());
    let location = info
        .location()
        .map(|at| format!("{}:{}:{}", at.file(), at.line(), at.column()));
    let thread = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_string();
    let backtrace = std::backtrace::Backtrace::capture();
    let backtrace = (backtrace.status() == std::backtrace::BacktraceStatus::Captured)
        .then(|| backtrace.to_string());
    tracing::error!(
        target: "crystalline",
        thread,
        location,
        payload,
        backtrace,
        "panic"
    );
    true
}

/// Drops one rmcp line: the ERROR `fail to response message` whose error is
/// `channel closed`. rmcp writes it when a client went away before its
/// answer was sent (a closed tab, a cancelled call, a client that timed
/// out), which is normal and says nothing an operator can act on. The same
/// message with any other cause, and every other rmcp line, still pass.
pub(crate) struct RmcpClosedChannel;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for RmcpClosedChannel {
    fn event_enabled(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) -> bool {
        !is_closed_channel_answer(event)
    }
}

/// Whether `event` is rmcp's answer to a client that left.
fn is_closed_channel_answer(event: &tracing::Event<'_>) -> bool {
    #[derive(Default)]
    struct Seen {
        message: bool,
        closed: bool,
    }
    impl tracing::field::Visit for Seen {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            let text = format!("{value:?}");
            match field.name() {
                "message" => self.message = text == "fail to response message",
                "error" => self.closed = text.to_ascii_lowercase().contains("channel closed"),
                _ => {}
            }
        }
    }
    if event.metadata().target() != "rmcp::service" {
        return false;
    }
    let mut seen = Seen::default();
    event.record(&mut seen);
    seen.message && seen.closed
}

/// The ids a log search finds a whole request or share job by, as a span
/// carries them: its own, or else its parent's.
#[derive(Clone, Default)]
struct Lifted {
    request_id: Option<String>,
    job: Option<String>,
}

/// Keeps the `request_id` and `job` of each span, so [`Lifting`] can put
/// them on every JSON line written inside it. Both are set when the span is
/// made (the request span, the share job span), so no later record is read.
struct LiftIds;

impl<S> tracing_subscriber::Layer<S> for LiftIds
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        struct Ids(Lifted);
        impl tracing::field::Visit for Ids {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                match field.name() {
                    "request_id" => self.0.request_id = Some(value.to_string()),
                    "job" => self.0.job = Some(value.to_string()),
                    _ => {}
                }
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                match field.name() {
                    "request_id" => self.0.request_id = Some(format!("{value:?}")),
                    "job" => self.0.job = Some(format!("{value:?}")),
                    _ => {}
                }
            }
        }
        let Some(span) = ctx.span(id) else {
            return;
        };
        let mut ids = Ids(Lifted::default());
        attrs.record(&mut ids);
        let mut lifted = ids.0;
        if let Some(parent) = span.parent()
            && let Some(outer) = parent.extensions().get::<Lifted>()
        {
            lifted.request_id = lifted.request_id.or_else(|| outer.request_id.clone());
            lifted.job = lifted.job.or_else(|| outer.job.clone());
        }
        if lifted.request_id.is_some() || lifted.job.is_some() {
            span.extensions_mut().insert(lifted);
        }
    }
}

/// The JSON event format with `request_id` and `job` of the nearest span
/// that has them at the top level of the line, so one filter finds every
/// line of a request or a share job, also one written inside a library's
/// span. A key the event has itself wins and is not repeated.
struct Lifting(tracing_subscriber::fmt::format::Format<tracing_subscriber::fmt::format::Json>);

impl<S, N> tracing_subscriber::fmt::FormatEvent<S, N> for Lifting
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> tracing_subscriber::fmt::FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &tracing_subscriber::fmt::FmtContext<'_, S, N>,
        mut writer: tracing_subscriber::fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        let mut line = String::new();
        self.0.format_event(
            ctx,
            tracing_subscriber::fmt::format::Writer::new(&mut line),
            event,
        )?;
        let lifted = ctx.event_scope().and_then(|scope| {
            scope
                .into_iter()
                .find_map(|span| span.extensions().get::<Lifted>().cloned())
        });
        let mut keys = String::new();
        if let Some(lifted) = lifted {
            let fields = event.metadata().fields();
            for (name, value) in [("request_id", lifted.request_id), ("job", lifted.job)] {
                if let Some(value) = value
                    && fields.field(name).is_none()
                    && let Ok(value) = serde_json::to_string(&value)
                {
                    keys.push_str(&format!("\"{name}\":{value},"));
                }
            }
        }
        match line.strip_prefix('{') {
            Some(rest) if !keys.is_empty() => write!(writer, "{{{keys}{rest}"),
            _ => writer.write_str(&line),
        }
    }
}

/// The JSON subscriber the daemon installs, with `filter` and `writer`.
pub(crate) fn json_subscriber<W>(
    writer: W,
    filter: EnvFilter,
) -> impl tracing::Subscriber + Send + Sync
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    use tracing_subscriber::layer::SubscriberExt as _;
    tracing_subscriber::fmt()
        .log_internal_errors(false)
        .json()
        .flatten_event(true)
        .event_format(Lifting(
            tracing_subscriber::fmt::format().json().flatten_event(true),
        ))
        .with_writer(writer)
        .with_env_filter(filter)
        .finish()
        .with(LiftIds)
        .with(RmcpClosedChannel)
}

/// Installs the global subscriber with the format from the environment.
/// `ansi` is `Some(false)` for a log file. The first subscriber installed
/// stays, as with a plain `try_init`.
///
/// `log_internal_errors` is off in both formats: with it a log line that
/// cannot be written is reported with `eprintln!`, which panics when stderr
/// refuses too, in whatever task wanted to log.
pub fn init_subscriber<W>(writer: W, ansi: Option<bool>, filter: EnvFilter)
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    let (format, warning) = parse_log_format(std::env::var(LOG_FORMAT_VAR).ok().as_deref());
    let installed = match format {
        LogFormat::Json => json_subscriber(writer, filter).try_init().is_ok(),
        LogFormat::Text => {
            let builder = tracing_subscriber::fmt()
                .with_writer(writer)
                .log_internal_errors(false)
                .with_env_filter(filter);
            match ansi {
                Some(on) => builder
                    .with_ansi(on)
                    .finish()
                    .with(RmcpClosedChannel)
                    .try_init()
                    .is_ok(),
                None => builder.finish().with(RmcpClosedChannel).try_init().is_ok(),
            }
        }
    };
    if installed && format == LogFormat::Json {
        JSON_LOGS.store(true, Ordering::Relaxed);
    }
    if installed {
        install_panic_hook();
    }
    if installed && let Some(warning) = warning {
        tracing::warn!("{warning}");
    }
}

/// The variable that sets the embedding thread count.
pub const EMBED_THREADS_VAR: &str = "CRYSTALLINE_EMBED_THREADS";

/// Set beside `RAYON_NUM_THREADS` when this binary chose the count, as
/// `<source>:<value>`, so a daemon the CLI started (which inherits both)
/// names the real source. See `crystalline_core::thread_env`.
pub use crystalline_core::thread_env::EMBED_THREADS_FROM_VAR;

/// Where the embedding thread count came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadSource {
    /// `RAYON_NUM_THREADS` was already set and wins.
    RayonEnv,
    /// `CRYSTALLINE_EMBED_THREADS`.
    EmbedThreadsEnv,
    /// The CPU limit: `available_parallelism` below the physical core count.
    CpuLimit,
    /// Left to candle (macOS, `CANDLE_CPU_MASK`, or no CPU limit).
    CandleDefault,
}

impl ThreadSource {
    /// The source part of `CRYSTALLINE_EMBED_THREADS_FROM` for this source.
    pub fn marker(&self) -> &'static str {
        match self {
            ThreadSource::RayonEnv => "rayon",
            ThreadSource::EmbedThreadsEnv => crystalline_core::thread_env::SOURCE_EMBED_THREADS,
            ThreadSource::CpuLimit => crystalline_core::thread_env::SOURCE_CPU_LIMIT,
            ThreadSource::CandleDefault => "default",
        }
    }
}

/// What `main` should do about the thread count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadPlan {
    /// The value for `RAYON_NUM_THREADS`, when it is to be set.
    pub set: Option<usize>,
    /// The count in effect, when it is known: `set`, or a valid
    /// `RAYON_NUM_THREADS`. `None` means the model runtime picks it.
    pub count: Option<usize>,
    pub source: ThreadSource,
    /// Problems with `CRYSTALLINE_EMBED_THREADS`, to log once logging is up.
    pub warning: Option<String>,
}

impl ThreadPlan {
    /// The value of the marker variable, when the plan sets the count.
    pub fn marker_value(&self) -> Option<String> {
        self.set.map(|n| format!("{}:{n}", self.source.marker()))
    }
}

/// The CPU counts and platform facts the plan depends on.
#[derive(Debug, Clone, Copy)]
pub struct Cpus {
    /// What this process may use (`available_parallelism`, which honours a
    /// cgroup quota and the affinity mask).
    pub available: usize,
    /// The physical core count as candle counts it (`num_cpus::get_physical`,
    /// which does not honour a quota).
    pub physical: usize,
    pub is_macos: bool,
    /// Whether `CANDLE_CPU_MASK` is set.
    pub candle_cpu_mask: bool,
}

fn positive(raw: &str) -> Option<usize> {
    raw.trim().parse::<usize>().ok().filter(|n| *n > 0)
}

/// Decides the embedding thread count. Pure: the caller passes the three
/// variables and the CPU facts.
///
/// A positive `RAYON_NUM_THREADS` always stays. The marker is trusted only
/// when its value equals it. A value that is not a positive whole number
/// counts as unset.
pub fn plan_embed_threads(
    rayon_env: Option<&str>,
    from_env: Option<&str>,
    embed_env: Option<&str>,
    cpus: Cpus,
) -> ThreadPlan {
    if let Some(n) = rayon_env.and_then(positive) {
        let source = match crystalline_core::thread_env::marker_source(from_env, rayon_env) {
            Some(m) if m == crystalline_core::thread_env::SOURCE_EMBED_THREADS => {
                ThreadSource::EmbedThreadsEnv
            }
            Some(_) => ThreadSource::CpuLimit,
            None => ThreadSource::RayonEnv,
        };
        let warning = (source == ThreadSource::RayonEnv && embed_env.is_some()).then(|| {
            format!("{EMBED_THREADS_VAR} is ignored because RAYON_NUM_THREADS={n} is set and wins.")
        });
        return ThreadPlan {
            set: None,
            count: Some(n),
            source,
            warning,
        };
    }
    let mut warning = None;
    if let Some(raw) = embed_env {
        match positive(raw) {
            Some(n) => {
                let max = cpus.available.saturating_mul(4).max(1);
                if n > max {
                    warning = Some(format!(
                        "{EMBED_THREADS_VAR}={n} is more than 4 times the {} CPUs this process may use. {max} is used.",
                        cpus.available
                    ));
                }
                let n = n.min(max);
                return ThreadPlan {
                    set: Some(n),
                    count: Some(n),
                    source: ThreadSource::EmbedThreadsEnv,
                    warning,
                };
            }
            None => {
                warning = Some(format!(
                    "{EMBED_THREADS_VAR}={raw:?} is not a positive whole number and is ignored."
                ));
            }
        }
    }
    // candle picks the performance cores on Apple Silicon and honours
    // `CANDLE_CPU_MASK` on Linux. A count from here would override both.
    // Only a CPU limit that really applies is worth overriding candle for.
    if !cpus.is_macos && !cpus.candle_cpu_mask && cpus.available < cpus.physical {
        let n = cpus.available.max(1);
        return ThreadPlan {
            set: Some(n),
            count: Some(n),
            source: ThreadSource::CpuLimit,
            warning,
        };
    }
    ThreadPlan {
        set: None,
        count: None,
        source: ThreadSource::CandleDefault,
        warning,
    }
}

static THREAD_PLAN: OnceLock<ThreadPlan> = OnceLock::new();

/// Remembers the plan `main` applied, for the daemon's start-up log line.
pub fn record_thread_plan(plan: ThreadPlan) {
    let _ = THREAD_PLAN.set(plan);
}

/// Logs the embedding thread count once, with where it came from.
pub fn log_thread_plan() {
    let Some(plan) = THREAD_PLAN.get() else {
        return;
    };
    if let Some(warning) = &plan.warning {
        tracing::warn!("{warning}");
    }
    tracing::info!("{}", thread_plan_line(plan));
}

/// The start-up line for a plan. Never prints an empty count.
fn thread_plan_line(plan: &ThreadPlan) -> String {
    let count = plan
        .count
        .map_or_else(|| "automatic".to_string(), |n| n.to_string());
    let origin = match plan.source {
        ThreadSource::RayonEnv => "RAYON_NUM_THREADS",
        ThreadSource::EmbedThreadsEnv => EMBED_THREADS_VAR,
        ThreadSource::CpuLimit => "the CPU limit",
        ThreadSource::CandleDefault => "the default of the model runtime",
    };
    format!("embedding threads: {count} (from {origin})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[test]
    fn log_format_parses_case_insensitively() {
        assert_eq!(parse_log_format(Some("json")), (LogFormat::Json, None));
        assert_eq!(parse_log_format(Some("JSON")), (LogFormat::Json, None));
        assert_eq!(parse_log_format(Some("Text")), (LogFormat::Text, None));
        assert_eq!(parse_log_format(None), (LogFormat::Text, None));
    }

    #[test]
    fn an_unknown_log_format_keeps_text_and_warns() {
        let (format, warning) = parse_log_format(Some("yaml"));
        assert_eq!(format, LogFormat::Text);
        let warning = warning.expect("a warning");
        assert!(warning.contains(LOG_FORMAT_VAR));
        assert!(warning.contains("json") && warning.contains("text"));
    }

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for Buf {
        type Writer = Buf;
        fn make_writer(&'a self) -> Buf {
            self.clone()
        }
    }

    /// The JSON lines the daemon writes, as `init_subscriber` builds them.
    fn json_lines(work: impl FnOnce()) -> Vec<String> {
        let buf = Buf::default();
        let subscriber = json_subscriber(buf.clone(), EnvFilter::new("trace"));
        tracing::subscriber::with_default(subscriber, work);
        String::from_utf8(buf.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// A line written inside a library's span under the request span still
    /// carries the request id at the top level, once; a line with an id of
    /// its own keeps its own; a share job's lines carry `job` too.
    #[test]
    fn every_json_line_carries_request_id_and_job_at_the_top_level() {
        let lines = json_lines(|| {
            let request = tracing::error_span!("request", request_id = %"req-1", method = "GET");
            let _request = request.enter();
            let inner = tracing::debug_span!("hyper", conn = 7);
            let _inner = inner.enter();
            tracing::debug!("nested line");
            tracing::error!(request_id = "req-1", "request failed");
            tracing::warn!(request_id = "own-id", "a line with its own id");
            drop(_inner);
            drop(_request);
            let job = tracing::error_span!(
                parent: None,
                "share_job",
                job = "j-9",
                domain = "kb",
                request_id = Some("req-2")
            );
            let _job = job.enter();
            tracing::warn!("share refused");
            tracing::info!("outside a request");
        });
        let parsed: Vec<serde_json::Value> = lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let by_message = |message: &str| -> (&String, &serde_json::Value) {
            let i = parsed
                .iter()
                .position(|v| v["message"] == message)
                .unwrap_or_else(|| panic!("no {message}: {lines:#?}"));
            (&lines[i], &parsed[i])
        };
        let (_, nested) = by_message("nested line");
        assert_eq!(nested["request_id"], "req-1", "{nested}");
        let (raw, failed) = by_message("request failed");
        assert_eq!(failed["request_id"], "req-1", "{failed}");
        assert!(
            !raw.starts_with("{\"request_id\""),
            "the event's own key is not repeated: {raw}"
        );
        let (_, own) = by_message("a line with its own id");
        assert_eq!(own["request_id"], "own-id", "{own}");
        let (_, share) = by_message("share refused");
        assert_eq!(share["job"], "j-9", "{share}");
        assert_eq!(share["request_id"], "req-2", "{share}");
    }

    /// A line outside any request or job has neither key.
    #[test]
    fn a_line_outside_a_request_has_no_request_id() {
        let lines = json_lines(|| tracing::info!("alone"));
        let line: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert!(line.get("request_id").is_none(), "{line}");
        assert!(line.get("job").is_none(), "{line}");
        assert_eq!(line["message"], "alone");
    }

    #[test]
    fn a_json_line_carries_the_top_level_fields_datadog_reads() {
        let buf = Buf::default();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_writer(buf.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || tracing::info!("hello world"));
        let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let line: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert!(line["timestamp"].is_string());
        assert_eq!(line["level"], "INFO");
        assert_eq!(line["message"], "hello world");
        assert!(line["target"].is_string());
    }

    /// rmcp's ERROR for an answer it could not send because the client had
    /// already gone (`fail to response message` with `channel closed`) is
    /// dropped; the same message with another cause, and every other rmcp
    /// line, still pass.
    #[test]
    fn an_answer_to_a_client_that_left_is_dropped_and_other_rmcp_lines_pass() {
        use tracing_subscriber::layer::SubscriberExt as _;
        let buf = Buf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(buf.clone())
            .finish()
            .with(super::RmcpClosedChannel);
        tracing::subscriber::with_default(subscriber, || {
            tracing::error!(
                target: "rmcp::service",
                error = %"Channel closed: Some(3)",
                "fail to response message"
            );
            tracing::error!(
                target: "rmcp::service",
                error = %"broken pipe",
                "fail to response message"
            );
            tracing::warn!(target: "rmcp::service", "another rmcp line");
            tracing::error!(
                target: "crystalline_service::mcp",
                error = %"channel closed",
                "fail to response message"
            );
        });
        let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(!text.contains("Channel closed: Some(3)"), "{text}");
        assert!(text.contains("broken pipe"), "{text}");
        assert!(text.contains("another rmcp line"), "{text}");
        assert!(text.contains("crystalline_service::mcp"), "{text}");
    }

    /// A panic is one ERROR `panic` line with its thread, its location and
    /// what it said, in the JSON format as in text.
    #[test]
    fn a_panic_is_logged_with_thread_location_and_payload() {
        let buf = Buf::default();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_writer(buf.clone())
            .finish();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|info| {
            assert!(super::log_panic(info), "the line goes to the log");
        }));
        let caught = tracing::subscriber::with_default(subscriber, || {
            std::panic::catch_unwind(|| panic!("the index is gone"))
        });
        std::panic::set_hook(previous);
        assert!(caught.is_err());
        let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let line: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(line["level"], "ERROR");
        assert_eq!(line["message"], "panic");
        assert_eq!(line["payload"], "the index is gone");
        assert!(line["thread"].is_string(), "{line}");
        assert!(
            line["location"].as_str().unwrap().contains("logging.rs"),
            "{line}"
        );
    }

    /// A filter that turns everything off must not swallow a panic: the
    /// hook installed before (the default one prints to stderr) runs.
    #[test]
    fn a_panic_under_a_filter_that_disables_everything_still_reaches_stderr() {
        let subscriber = tracing_subscriber::fmt()
            .with_writer(Buf::default())
            .with_env_filter(EnvFilter::new("off"))
            .finish();
        let fell_back = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = fell_back.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(super::panic_hook(Box::new(move |_| {
            seen.store(true, std::sync::atomic::Ordering::SeqCst);
        })));
        let caught = tracing::subscriber::with_default(subscriber, || {
            std::panic::catch_unwind(|| panic!("nobody is listening"))
        });
        std::panic::set_hook(previous);
        assert!(caught.is_err());
        assert!(
            fell_back.load(std::sync::atomic::Ordering::SeqCst),
            "the previous hook ran"
        );
    }

    fn cpus(available: usize, physical: usize) -> Cpus {
        Cpus {
            available,
            physical,
            is_macos: false,
            candle_cpu_mask: false,
        }
    }

    #[test]
    fn rayon_env_wins() {
        let p = plan_embed_threads(Some("3"), None, None, cpus(2, 8));
        assert_eq!(
            (p.set, p.count, p.source),
            (None, Some(3), ThreadSource::RayonEnv)
        );
        assert!(p.warning.is_none());
    }

    #[test]
    fn embed_threads_losing_to_rayon_env_warns_once() {
        let p = plan_embed_threads(Some("3"), None, Some("5"), cpus(2, 8));
        assert_eq!(p.source, ThreadSource::RayonEnv);
        let w = p.warning.expect("a warning");
        assert!(w.contains(EMBED_THREADS_VAR) && w.contains("RAYON_NUM_THREADS=3"));
    }

    #[test]
    fn embed_threads_sets_the_count() {
        let p = plan_embed_threads(None, None, Some("4"), cpus(2, 8));
        assert_eq!(
            (p.set, p.source.clone()),
            (Some(4), ThreadSource::EmbedThreadsEnv)
        );
        assert_eq!(p.marker_value().as_deref(), Some("embed-threads:4"));
        assert!(p.warning.is_none());
    }

    #[test]
    fn an_invalid_embed_threads_warns_and_falls_back() {
        for bad in ["0", "many", "-2", ""] {
            let p = plan_embed_threads(None, None, Some(bad), cpus(2, 8));
            assert_eq!((p.set, p.source.clone()), (Some(2), ThreadSource::CpuLimit));
            assert!(p.warning.is_some(), "{bad:?}");
        }
    }

    #[test]
    fn an_embed_threads_far_above_the_cpus_is_clamped_with_a_warning() {
        let p = plan_embed_threads(None, None, Some("100000"), cpus(2, 8));
        assert_eq!(
            (p.set, p.source.clone()),
            (Some(8), ThreadSource::EmbedThreadsEnv)
        );
        let w = p.warning.expect("a warning");
        assert!(w.contains(EMBED_THREADS_VAR) && w.contains("100000") && w.contains('8'));
        // Exactly 4 times is fine, and the clamp is at least 1.
        let p = plan_embed_threads(None, None, Some("8"), cpus(2, 8));
        assert_eq!((p.set, p.warning), (Some(8), None));
    }

    #[test]
    fn a_cpu_limit_below_the_physical_cores_sets_that_limit() {
        let p = plan_embed_threads(None, None, None, cpus(2, 8));
        assert_eq!((p.set, p.source.clone()), (Some(2), ThreadSource::CpuLimit));
        assert_eq!(p.marker_value().as_deref(), Some("cpu-limit:2"));
    }

    #[test]
    fn without_a_cpu_limit_candle_keeps_its_choice() {
        for (a, ph) in [(8, 8), (16, 8)] {
            let p = plan_embed_threads(None, None, None, cpus(a, ph));
            assert_eq!((p.set, p.source), (None, ThreadSource::CandleDefault));
        }
    }

    #[test]
    fn a_candle_cpu_mask_is_left_alone() {
        let c = Cpus {
            candle_cpu_mask: true,
            ..cpus(2, 8)
        };
        let p = plan_embed_threads(None, None, None, c);
        assert_eq!((p.set, p.source), (None, ThreadSource::CandleDefault));
        // An explicit count still wins over the mask.
        assert_eq!(plan_embed_threads(None, None, Some("3"), c).set, Some(3));
    }

    #[test]
    fn an_inherited_count_keeps_the_source_its_parent_chose() {
        let p = plan_embed_threads(Some("2"), Some("cpu-limit:2"), None, cpus(2, 8));
        assert_eq!((p.set, p.source), (None, ThreadSource::CpuLimit));
        let p = plan_embed_threads(Some("4"), Some("embed-threads:4"), Some("4"), cpus(2, 8));
        assert_eq!(p.source, ThreadSource::EmbedThreadsEnv);
        assert!(p.warning.is_none());
        let p = plan_embed_threads(Some("4"), Some("junk"), None, cpus(2, 8));
        assert_eq!(p.source, ThreadSource::RayonEnv);
    }

    #[test]
    fn a_marker_whose_value_differs_from_rayon_env_is_not_trusted() {
        let p = plan_embed_threads(Some("6"), Some("cpu-limit:2"), None, cpus(2, 8));
        assert_eq!(p.source, ThreadSource::RayonEnv);
        let p = plan_embed_threads(Some("6"), Some("embed-threads"), None, cpus(2, 8));
        assert_eq!(p.source, ThreadSource::RayonEnv);
    }

    #[test]
    fn a_rayon_env_that_is_not_a_positive_number_counts_as_unset() {
        for bad in ["0", "many", "", "-1"] {
            let p = plan_embed_threads(Some(bad), Some("cpu-limit:2"), None, cpus(2, 8));
            assert_eq!(
                (p.set, p.source),
                (Some(2), ThreadSource::CpuLimit),
                "{bad:?}"
            );
        }
        let p = plan_embed_threads(Some("0"), None, Some("3"), cpus(2, 8));
        assert_eq!((p.set, p.source), (Some(3), ThreadSource::EmbedThreadsEnv));
    }

    #[test]
    fn macos_keeps_candles_choice() {
        let mac = Cpus {
            is_macos: true,
            ..cpus(4, 8)
        };
        let p = plan_embed_threads(None, None, None, mac);
        assert_eq!((p.set, p.source), (None, ThreadSource::CandleDefault));
        assert_eq!(plan_embed_threads(None, None, Some("3"), mac).set, Some(3));
    }

    #[test]
    fn the_log_line_never_prints_an_empty_count() {
        for (rayon, embed, c) in [
            (None, None, cpus(8, 8)),
            (Some(""), None, cpus(8, 8)),
            (Some("x"), None, cpus(2, 8)),
            (Some("3"), None, cpus(2, 8)),
            (None, Some("2"), cpus(2, 8)),
        ] {
            let line = thread_plan_line(&plan_embed_threads(rayon, None, embed, c));
            assert!(!line.contains(": ("), "{line}");
            assert!(line.starts_with("embedding threads: "), "{line}");
        }
        let line = thread_plan_line(&plan_embed_threads(None, None, None, cpus(8, 8)));
        assert!(line.contains("automatic"));
    }
}
