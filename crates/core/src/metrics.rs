//! Every metric of the product: its name, unit, buckets and allowed tags in
//! one table ([`SPECS`]), and the functions the other crates call when
//! something happened. No other crate names a metric or builds a tag, which
//! keeps logins, paths and engram names out of what is sent.
//!
//! Nothing is recorded until [`install`] was called. Until then a recording
//! function reads one atomic flag and returns. A recording function never
//! fails, never panics in a release build and never waits on I/O.
//!
//! Gauges are read when metrics are sent, on the sending thread. What they
//! read is kept in `gauges`, either as a reading somebody set or as a
//! closure that is asked. `testing` keeps what a test recorded.
//!
//! This module only names the `opentelemetry` API. What sends the numbers is
//! in `crystalline-service`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use opentelemetry::metrics::{AsyncInstrument, Counter, Histogram, Meter};

use crate::automation::{Loop, ModelUsage, OTHER_MODEL, RunOutcome, clean_model};

use self::gauges::{Gauges, Reading, Watch, change_gauge, watch_gauge};

mod gauges;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

/// What `crystalline-service` needs to describe this server and to get a
/// [`Meter`] for [`install`], so only this crate names `opentelemetry`.
pub use opentelemetry::{KeyValue, metrics::MeterProvider};

/// What a metric is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The distribution of single values.
    Histogram,
    /// A sum of whole numbers that only grows.
    Counter,
    /// A sum of fractions that only grows.
    FloatCounter,
    /// A value that is read when metrics are sent.
    ObservableGauge,
    /// A value that is read when metrics are sent and makes sense added up
    /// over servers.
    ObservableUpDownCounter,
}

impl Kind {
    /// Whether the value is read when metrics are sent.
    fn is_observable(self) -> bool {
        matches!(self, Kind::ObservableGauge | Kind::ObservableUpDownCounter)
    }
}

/// One metric.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    pub name: &'static str,
    pub kind: Kind,
    pub unit: &'static str,
    /// The only tags the metric may carry.
    pub tags: &'static [&'static str],
    /// The bucket boundaries of a histogram, empty for every other kind.
    pub buckets: &'static [f64],
}

/// The tag that is only sent when [`Options::domains`] is set.
const DOMAIN: &str = "domain";

/// OpenTelemetry's boundaries for HTTP requests.
const HTTP: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
];
/// OpenTelemetry's boundaries for MCP operations.
const MCP: &[f64] = &[
    0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
];
const LATE: &[f64] = &[
    0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
];
const DB: &[f64] = &[
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];
const LONG: &[f64] = &[
    0.1, 0.5, 1.0, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1200.0, 1800.0,
];

/// A histogram of seconds.
const fn seconds(
    name: &'static str,
    tags: &'static [&'static str],
    buckets: &'static [f64],
) -> Spec {
    Spec {
        name,
        kind: Kind::Histogram,
        unit: "s",
        tags,
        buckets,
    }
}

/// A metric without buckets.
const fn plain(
    name: &'static str,
    kind: Kind,
    unit: &'static str,
    tags: &'static [&'static str],
) -> Spec {
    Spec {
        name,
        kind,
        unit,
        tags,
        buckets: &[],
    }
}

const HTTP_REQUEST: Spec = seconds(
    "http.server.request.duration",
    &[
        "http.request.method",
        "http.route",
        "http.response.status_code",
        "url.scheme",
    ],
    HTTP,
);
const TOOL_CALL: Spec = seconds(
    "mcp.server.operation.duration",
    &["mcp.method.name", "gen_ai.tool.name", "error.type"],
    MCP,
);
const LATENESS: Spec = seconds("crystalline.server.lateness", &[], LATE);
const JOB: Spec = seconds("crystalline.job.duration", &["job", DOMAIN], LONG);
const POOL_TAGS: &[&str] = &["db.client.connection.pool.name", "db.system.name"];
const POOL_WAIT: Spec = seconds("db.client.connection.wait_time", POOL_TAGS, DB);
const POOL_USE: Spec = seconds("db.client.connection.use_time", POOL_TAGS, DB);
const POOL_TIMEOUTS: Spec = plain(
    "db.client.connection.timeouts",
    Kind::Counter,
    "{timeout}",
    POOL_TAGS,
);
const POOL_CONNECTIONS: Spec = plain(
    "db.client.connection.count",
    Kind::ObservableUpDownCounter,
    "{connection}",
    &[
        "db.client.connection.pool.name",
        "db.system.name",
        "db.client.connection.state",
    ],
);
const STORE_LOCK_WAIT: Spec = seconds("crystalline.store.lock.wait", &[], DB);
const STORE_LOCK_HOLD: Spec = seconds("crystalline.store.lock.hold", &[], DB);
const EMBEDDING_BACKLOG: Spec = plain(
    "crystalline.embedding.backlog",
    Kind::ObservableGauge,
    "{chunk}",
    &["kind"],
);
const EMBEDDING_CALL: Spec = seconds(
    "crystalline.embedding.duration",
    &["provider", "use", "error.type"],
    MCP,
);
const GITHUB_REQUEST: Spec = seconds(
    "http.client.request.duration",
    &[
        "http.request.method",
        "server.address",
        "http.response.status_code",
        "error.type",
    ],
    HTTP,
);
const GITHUB_RATE_LIMIT: Spec = plain(
    "crystalline.github.rate_limit.remaining",
    Kind::ObservableGauge,
    "{request}",
    &["resource"],
);
const LOOP_RUN: Spec = seconds(
    "crystalline.loop.run.duration",
    &["loop", "outcome", DOMAIN],
    LONG,
);
const LOOP_COST: Spec = plain(
    "crystalline.loop.cost",
    Kind::FloatCounter,
    "USD",
    &["loop", "model", "billing", DOMAIN],
);
const LOOP_TOKENS: Spec = plain(
    "crystalline.loop.tokens",
    Kind::Counter,
    "{token}",
    &["loop", "model", "kind", DOMAIN],
);
const LOOP_LAST_SEEN: Spec = plain(
    "crystalline.loop.runner.last_seen",
    Kind::ObservableGauge,
    "s",
    &["loop"],
);
const LOOP_DUE: Spec = plain(
    "crystalline.loop.due",
    Kind::ObservableGauge,
    "{item}",
    &["loop", DOMAIN],
);
const USERS_ACTIVE: Spec = plain(
    "crystalline.users.active",
    Kind::ObservableGauge,
    "{user}",
    &["period", "access"],
);
const USERS_FREQUENCY: Spec = plain(
    "crystalline.users.frequency",
    Kind::ObservableGauge,
    "{user}",
    &["days"],
);
const USERS_VISITS: Spec = plain(
    "crystalline.users.visits",
    Kind::Counter,
    "{visit}",
    &["access"],
);
const USERS_ACTIONS: Spec = plain(
    "crystalline.users.actions",
    Kind::Counter,
    "{action}",
    &["action", "access"],
);
const USERS_ACCOUNTS: Spec = plain(
    "crystalline.users.accounts",
    Kind::ObservableGauge,
    "{account}",
    &[],
);

/// Every metric there is. A metric that is not in here is never sent.
pub const SPECS: &[Spec] = &[
    HTTP_REQUEST,
    TOOL_CALL,
    LATENESS,
    JOB,
    POOL_WAIT,
    POOL_USE,
    POOL_TIMEOUTS,
    POOL_CONNECTIONS,
    STORE_LOCK_WAIT,
    STORE_LOCK_HOLD,
    EMBEDDING_BACKLOG,
    EMBEDDING_CALL,
    GITHUB_REQUEST,
    GITHUB_RATE_LIMIT,
    LOOP_RUN,
    LOOP_COST,
    LOOP_TOKENS,
    LOOP_LAST_SEEN,
    LOOP_DUE,
    USERS_ACTIVE,
    USERS_FREQUENCY,
    USERS_VISITS,
    USERS_ACTIONS,
    USERS_ACCOUNTS,
];

/// What may be switched on beside the metrics themselves.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Send the names of domains.
    pub domains: bool,
}

static ON: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<State> = OnceLock::new();

/// Make every instrument from `meter` and start to record. Only the first
/// call counts.
///
/// The meter comes from the caller and not from the global provider: an
/// instrument made before that one is set would stay silent for good.
pub fn install(meter: Meter, options: Options) {
    STATE.get_or_init(|| State::sending_to(&meter, options));
    ON.store(true, Ordering::Relaxed);
}

/// Whether metrics are recorded. A caller asks this only to save work of its
/// own, such as reading a clock: every recording function checks it too.
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// The value of a tag. It borrows, so nothing is built while metrics are off.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum TagValue<'a> {
    Text(Cow<'a, str>),
    Number(i64),
    /// The tag is left out, as `error.type` is when nothing failed.
    Absent,
}

impl TagValue<'_> {
    fn into_owned(self) -> TagValue<'static> {
        match self {
            TagValue::Text(text) => TagValue::Text(Cow::Owned(text.into_owned())),
            TagValue::Number(number) => TagValue::Number(number),
            TagValue::Absent => TagValue::Absent,
        }
    }
}

impl<'a> From<&'a str> for TagValue<'a> {
    fn from(text: &'a str) -> Self {
        TagValue::Text(Cow::Borrowed(text))
    }
}

impl From<u16> for TagValue<'_> {
    fn from(number: u16) -> Self {
        TagValue::Number(number.into())
    }
}

impl<'a, T: Into<TagValue<'a>>> From<Option<T>> for TagValue<'a> {
    fn from(value: Option<T>) -> Self {
        value.map_or(TagValue::Absent, Into::into)
    }
}

type Tag<'a> = (&'static str, TagValue<'a>);

/// The tags that are sent for `spec`, in the order of its list. This is the
/// one place that builds tags. A tag outside the list is a mistake in this
/// module: it stops a debug build and is dropped in a release build.
fn tags<'a>(spec: &Spec, domains: bool, given: &[Tag<'a>]) -> Vec<Tag<'a>> {
    let (kept, refused) = split_tags(spec, domains, given);
    debug_assert!(
        refused.is_empty(),
        "{} may not carry the tags {refused:?}",
        spec.name
    );
    kept
}

/// The tags `spec` may carry, and the names of those it may not.
fn split_tags<'a>(
    spec: &Spec,
    domains: bool,
    given: &[Tag<'a>],
) -> (Vec<Tag<'a>>, Vec<&'static str>) {
    let kept = spec
        .tags
        .iter()
        .filter(|name| domains || **name != DOMAIN)
        .filter_map(|name| given.iter().find(|(given, _)| given == name))
        .filter(|(_, value)| *value != TagValue::Absent)
        .cloned()
        .collect();
    let refused = given
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !spec.tags.contains(name))
        .collect();
    (kept, refused)
}

fn key_values(tags: Vec<Tag<'_>>) -> Vec<KeyValue> {
    tags.into_iter()
        .filter_map(|(name, value)| match value {
            TagValue::Text(text) => Some(KeyValue::new(name, text.into_owned())),
            TagValue::Number(number) => Some(KeyValue::new(name, number)),
            TagValue::Absent => None,
        })
        .collect()
}

/// Count `visits` visits that never happened, so a test with a real daemon has
/// a number to look for: nothing is sent while none was recorded. Debug builds
/// only, and only the daemon's test seam calls it.
#[cfg(debug_assertions)]
pub fn sample(visits: u32) {
    record(&USERS_VISITS, visits.into(), &[("access", "web".into())]);
}

/// `method` when it is one of HTTP's own, else `_OTHER`.
fn known_method(method: &str) -> &str {
    match method {
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" | "CONNECT" | "TRACE" => {
            method
        }
        _ => "_OTHER",
    }
}

/// A request over HTTP was answered. `route` is the matched template or a
/// fixed name, never a path. A method outside the known ones is sent as
/// `_OTHER`, so a client cannot make up values.
pub fn http_request(method: &str, route: &str, status: u16, https: bool, elapsed: Duration) {
    let scheme = if https { "https" } else { "http" };
    record(
        &HTTP_REQUEST,
        elapsed.as_secs_f64(),
        &[
            ("http.request.method", known_method(method).into()),
            ("http.route", route.into()),
            ("http.response.status_code", status.into()),
            ("url.scheme", scheme.into()),
        ],
    );
}

/// The server looked at its own clock and woke `late` after it wanted to.
pub fn lateness(late: Duration) {
    record(&LATENESS, late.as_secs_f64(), &[]);
}

/// One run of a periodic job ended. `job` is one of a fixed set of names,
/// and `domain` is the domain of a run that was about exactly one.
pub fn job(job: &'static str, domain: Option<&str>, elapsed: Duration) {
    record(
        &JOB,
        elapsed.as_secs_f64(),
        &[("job", job.into()), ("domain", domain.into())],
    );
}

/// Which connections of a store a value is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pool {
    /// The ones that write.
    Write,
    /// The read-only ones beside them.
    Read,
}

/// The database behind a store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbSystem {
    Turso,
    Postgres,
}

fn pool_tags(pool: Pool, system: DbSystem) -> [Tag<'static>; 2] {
    let pool = match pool {
        Pool::Write => "write",
        Pool::Read => "read",
    };
    let system = match system {
        DbSystem::Turso => "turso",
        DbSystem::Postgres => "postgresql",
    };
    [
        ("db.client.connection.pool.name", pool.into()),
        ("db.system.name", system.into()),
    ]
}

/// A caller got its connection after it waited `waited` for it.
pub fn pool_wait(pool: Pool, system: DbSystem, waited: Duration) {
    let tags = pool_tags(pool, system);
    record(&POOL_WAIT, waited.as_secs_f64(), &tags);
}

/// A caller gave up waiting for a connection.
pub fn pool_timeout(pool: Pool, system: DbSystem) {
    record(&POOL_TIMEOUTS, 1.0, &pool_tags(pool, system));
}

/// A connection somebody uses. How long it was used is recorded when this is
/// dropped, so a use that ends in an error or a panic, or whose future is
/// dropped, is one use too.
#[must_use = "the use ends when this is dropped"]
pub struct PoolUse(Option<(Pool, DbSystem, Instant)>);

/// A use of a connection starts now. While metrics are off this reads no
/// clock, and nothing is recorded at its end.
pub fn pool_use(pool: Pool, system: DbSystem) -> PoolUse {
    PoolUse(on().then(|| (pool, system, Instant::now())))
}

impl Drop for PoolUse {
    fn drop(&mut self) {
        if let Some((pool, system, started)) = self.0 {
            let used = started.elapsed();
            record(&POOL_USE, used.as_secs_f64(), &pool_tags(pool, system));
        }
    }
}

/// Keeps the connections of a pool counted until it is dropped.
#[must_use = "the pool is only counted until this is dropped"]
pub struct PoolWatch {
    _watch: Option<Watch>,
}

/// Count the connections of a pool at each sending: `read` gives how many are
/// idle and how many are used. It runs on the sending thread, so it must not
/// panic or wait, and it must not hold the last handle on the pool. While
/// metrics are off it is never asked.
pub fn watch_pool(
    pool: Pool,
    system: DbSystem,
    read: Box<dyn Fn() -> (u32, u32) + Send + Sync>,
) -> PoolWatch {
    let watch = watch_gauge(&POOL_CONNECTIONS, move || {
        let (idle, used) = read();
        [("idle", idle), ("used", used)]
            .into_iter()
            .map(|(state, count)| {
                let mut tags = pool_tags(pool, system).to_vec();
                tags.push(("db.client.connection.state", state.into()));
                (tags, f64::from(count))
            })
            .collect()
    });
    PoolWatch { _watch: watch }
}

/// A caller got the lock around the write connection after it waited `waited`
/// for it, which is about zero when the lock was free.
pub fn store_lock_wait(waited: Duration) {
    record(&STORE_LOCK_WAIT, waited.as_secs_f64(), &[]);
}

/// The lock around the write connection was held for `held`.
pub fn store_lock_hold(held: Duration) {
    record(&STORE_LOCK_HOLD, held.as_secs_f64(), &[]);
}

/// How a tool call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolError {
    /// It was answered with a JSON-RPC error of this code.
    Code(i32),
    /// It was answered with a result that is marked as an error.
    Result,
}

/// A tool call over MCP ended. `tool` is the name of a tool that exists and
/// `None` for a call of any other name, which is sent as `_OTHER`: a client
/// may write anything there. `error` is `None` when the call went well.
pub fn tool_call(tool: Option<&str>, error: Option<ToolError>, elapsed: Duration) {
    if !on() {
        return;
    }
    let code;
    let error = match error {
        None => None,
        Some(ToolError::Result) => Some("_OTHER"),
        Some(ToolError::Code(number)) => {
            code = number.to_string();
            Some(code.as_str())
        }
    };
    record(
        &TOOL_CALL,
        elapsed.as_secs_f64(),
        &[
            ("mcp.method.name", "tools/call".into()),
            ("gen_ai.tool.name", tool.unwrap_or("_OTHER").into()),
            ("error.type", error.into()),
        ],
    );
}

/// Which chunks wait to be embedded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backlog {
    /// Those of the engrams.
    Engram,
    /// Those of the Reflection pages.
    Reflection,
}

impl Backlog {
    fn tags(self) -> Vec<Tag<'static>> {
        let kind = match self {
            Backlog::Engram => "engram",
            Backlog::Reflection => "reflection",
        };
        vec![("kind", kind.into())]
    }
}

/// How long a backlog is told after it was last read or worked on. A server
/// reads it every 5 minutes, and every 10 while its provider is down, so a
/// number this old is one that nobody can read any more.
const BACKLOG_LASTS: Duration = Duration::from_secs(30 * 60);

/// The server read that `left` chunks wait to be embedded.
pub fn embedding_backlog(kind: Backlog, left: usize) {
    if !on() {
        return;
    }
    let end = Instant::now() + BACKLOG_LASTS;
    change_gauge(&EMBEDDING_BACKLOG, |readings| {
        readings.insert(kind.tags(), Reading::Until(end, left as f64));
    });
}

/// Of the backlog that was read last, `done` chunks were embedded. The number
/// of the other kind lasts longer too: nobody reads either one while a pass
/// works. Nothing happens when none was read.
pub fn embedding_backlog_done(kind: Backlog, done: usize) {
    if !on() {
        return;
    }
    let now = Instant::now();
    let worked_on = kind.tags();
    change_gauge(&EMBEDDING_BACKLOG, |readings| {
        for (tags, reading) in readings.iter_mut() {
            let Reading::Until(end, left) = reading else {
                continue;
            };
            if now >= *end {
                continue;
            }
            *end = now + BACKLOG_LASTS;
            if *tags == worked_on {
                *left = (*left - done as f64).max(0.0);
            }
        }
    });
}

/// A call of the embedding model ended. `provider` is the configured name:
/// the three names of an OpenAI-compatible endpoint are one, and a name that
/// does not exist is sent as `_OTHER`. `query` is a search text, as opposed to
/// the background work. `error` is `None` when the call went well.
pub fn embedding_call(provider: &str, query: bool, error: Option<&'static str>, elapsed: Duration) {
    let provider = match provider {
        "openai-compatible" | "openai" | "remote" => "openai-compatible",
        "local" | "bedrock" => provider,
        _ => "_OTHER",
    };
    let used = if query { "query" } else { "background" };
    record(
        &EMBEDDING_CALL,
        elapsed.as_secs_f64(),
        &[
            ("provider", provider.into()),
            ("use", used.into()),
            ("error.type", error.into()),
        ],
    );
}

/// A request to GitHub was answered with a status, or it failed and `outcome`
/// names how. `host` is the host of the parsed URL, in lower case and without
/// the port. It is never sent, because the one of an own GitHub server is an
/// internal address: GitHub's own hosts are `github.com` and every other one
/// is `enterprise`.
pub fn github_request(
    method: &str,
    host: &str,
    outcome: Result<u16, &'static str>,
    elapsed: Duration,
) {
    let (status, error) = match outcome {
        Ok(status) => (Some(status), None),
        Err(error) => (None, Some(error)),
    };
    let github =
        matches!(host, "github.com" | "api.github.com") || host.ends_with(".githubusercontent.com");
    let address = if github { "github.com" } else { "enterprise" };
    record(
        &GITHUB_REQUEST,
        elapsed.as_secs_f64(),
        &[
            ("http.request.method", known_method(method).into()),
            ("server.address", address.into()),
            ("http.response.status_code", status.into()),
            ("error.type", error.into()),
        ],
    );
}

/// GitHub said that `remaining` requests are left of the limit `resource`.
/// The lowest number since the last sending is told once, so a limit that ran
/// low in between is seen and an old number is not repeated. Every account,
/// App installation and request without a token has a limit of its own, and
/// the gauge tells the lowest of all. A resource other than the three we may
/// come near to is sent as `other`: the name comes from the server that
/// answered.
pub fn github_rate_limit(resource: &str, remaining: u64) {
    if !on() {
        return;
    }
    let resource = match resource {
        "core" => "core",
        "graphql" => "graphql",
        "search" => "search",
        _ => "other",
    };
    let tags = vec![("resource", resource.into())];
    let remaining = remaining as f64;
    change_gauge(&GITHUB_RATE_LIMIT, |readings| {
        let lowest = match readings.get(&tags) {
            Some(Reading::Once(before)) => before.min(remaining),
            _ => remaining,
        };
        readings.insert(tags, Reading::Once(lowest));
    });
}

/// A run of `lp` on `domain` was recorded, `elapsed` after it took its lease.
pub fn loop_run(lp: Loop, outcome: RunOutcome, domain: &str, elapsed: Duration) {
    record(
        &LOOP_RUN,
        elapsed.as_secs_f64(),
        &[
            ("loop", lp.as_str().into()),
            ("outcome", outcome.as_str().into()),
            ("domain", domain.into()),
        ],
    );
}

/// How many model ids are told apart in one process; every later one is
/// [`OTHER_MODEL`]. The id is free text of the runner's.
const MODELS_MAX: usize = 20;

/// What a recorded run used. Entries of one model add up. A number that is
/// not known is left out, and a cost also when nobody said how it is paid:
/// a price nobody pays and a bill must not be added up.
pub fn loop_usage(lp: Loop, domain: &str, usage: &[ModelUsage]) {
    if !on() {
        return;
    }
    for used in usage {
        let tokens = [
            ("input", used.input),
            ("output", used.output),
            ("cache_read", used.cache_read),
            ("cache_write", used.cache_write),
        ];
        let cost = used.cost_microusd.zip(used.billing);
        if cost.is_none() && tokens.iter().all(|(_, count)| count.is_none()) {
            continue;
        }
        let model = sent_model(&used.model);
        for (kind, count) in tokens {
            let Some(count) = count else { continue };
            record(
                &LOOP_TOKENS,
                count as f64,
                &[
                    ("loop", lp.as_str().into()),
                    ("model", model.as_str().into()),
                    ("kind", kind.into()),
                    ("domain", domain.into()),
                ],
            );
        }
        if let Some((millionths, billing)) = cost {
            record(
                &LOOP_COST,
                millionths as f64 / 1e6,
                &[
                    ("loop", lp.as_str().into()),
                    ("model", model.as_str().into()),
                    ("billing", billing.as_str().into()),
                    ("domain", domain.into()),
                ],
            );
        }
    }
}

/// The name `model` is sent under: cleaned, and [`OTHER_MODEL`] once
/// [`MODELS_MAX`] others were sent.
fn sent_model(model: &str) -> String {
    let model = clean_model(model);
    let mut known = model == OTHER_MODEL;
    if !known {
        with_state(|state| {
            let mut models = state.models.lock().unwrap_or_else(PoisonError::into_inner);
            known = models.contains(&model)
                || (models.len() < MODELS_MAX && models.insert(model.clone()));
        });
    }
    if known {
        model
    } else {
        OTHER_MODEL.to_string()
    }
}

fn loop_tags(lp: Loop) -> Vec<Tag<'static>> {
    vec![("loop", lp.as_str().into())]
}

/// An agent that runs `lp` asked for its work. The gauge tells the seconds
/// since then, also for an agent [`loop_has_agent`] was not told about. A
/// question under way while the last agent is removed can start the series
/// again, until the next listing of the agents ends it.
pub fn runner_asked(lp: Loop) {
    if !on() {
        return;
    }
    let asked = Reading::Since(Instant::now());
    change_gauge(&LOOP_LAST_SEEN, |readings| {
        readings.insert(loop_tags(lp), asked);
    });
}

/// Whether there is an agent that runs `lp`. Without one there is no series.
/// Until the first question the gauge tells the seconds since the loop got
/// its agent, or since this process first heard of it. Saying it again, or
/// that there are more agents, does not set the seconds back.
pub fn loop_has_agent(lp: Loop, yes: bool) {
    if !on() {
        return;
    }
    let came = Reading::Since(Instant::now());
    change_gauge(&LOOP_LAST_SEEN, |readings| {
        if yes {
            readings.entry(loop_tags(lp)).or_insert(came);
        } else {
            readings.remove(&loop_tags(lp));
        }
    });
}

/// How long the number of due items is told after it was counted. A runner
/// that watches makes the server count far more often, so an older number
/// means that nobody asks any more, or that the domain is gone.
const DUE_LASTS: Duration = Duration::from_secs(60 * 60);

/// The server counted `items` that are due for `lp` on `domain`.
pub fn loop_due(lp: Loop, domain: &str, items: usize) {
    if !on() {
        return;
    }
    let mut tags = loop_tags(lp);
    tags.push(("domain", TagValue::from(domain).into_owned()));
    let end = Instant::now() + DUE_LASTS;
    change_gauge(&LOOP_DUE, |readings| {
        readings.insert(tags, Reading::Until(end, items as f64));
    });
}

/// What a person did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Search,
    Read,
    Write,
    Discuss,
    Share,
}

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Action::Search => "search",
            Action::Read => "read",
            Action::Write => "write",
            Action::Discuss => "discuss",
            Action::Share => "share",
        }
    }
}

/// A person did something. `access` is what they came through: `web`, or the
/// cleaned name of a program, one of a small number of names. The caller
/// makes sure that it names nobody.
pub fn user_action(action: Action, access: &str) {
    record(
        &USERS_ACTIONS,
        1.0,
        &[
            ("action", action.as_str().into()),
            ("access", access.into()),
        ],
    );
}

/// A person came, for the first time or after a break. `access` as in
/// [`user_action`].
pub fn user_visit(access: &str) {
    record(&USERS_VISITS, 1.0, &[("access", access.into())]);
}

/// The groups of [`UserCounts::frequency`], as they are sent: on how many of
/// the last 30 days somebody was there.
const FREQUENCY_DAYS: [&str; 4] = ["1", "2-4", "5-11", "12-30"];

/// How many people there are, as counted from the accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserCounts {
    /// How many people were active, by period (`1h`) and by `access` as in
    /// [`user_action`], with `any` for everybody once.
    pub active: Vec<(&'static str, String, u64)>,
    /// How many people were active on 1, on 2 to 4, on 5 to 11 and on 12 or
    /// more of the last 30 days, whatever they used.
    pub frequency: [u64; 4],
    /// How many accounts may sign in.
    pub accounts: u64,
}

/// How long the counts of the people are told. They are made every five
/// minutes, so older ones mean that the accounts cannot be read.
const USER_COUNTS_LAST: Duration = Duration::from_secs(15 * 60);

/// The people were counted. What was told before and is not in `counts` is
/// told no more.
pub fn user_counts(counts: UserCounts) {
    if !on() {
        return;
    }
    let end = Instant::now() + USER_COUNTS_LAST;
    let frequency = FREQUENCY_DAYS.into_iter().zip(counts.frequency);
    let frequency = frequency.map(|(days, people)| {
        (
            vec![("days", days.into())],
            Reading::Until(end, people as f64),
        )
    });
    let active = counts.active.into_iter().map(|(period, access, people)| {
        let access = TagValue::Text(Cow::Owned(access));
        let tags = vec![("period", period.into()), ("access", access)];
        (tags, Reading::Until(end, people as f64))
    });
    // The accounts first: metrics that are sent in between never show more
    // new people than accounts.
    change_gauge(&USERS_ACCOUNTS, |readings| {
        readings.insert(vec![], Reading::Until(end, counts.accounts as f64));
    });
    change_gauge(&USERS_ACTIVE, |readings| *readings = active.collect());
    change_gauge(&USERS_FREQUENCY, |readings| {
        *readings = frequency.collect();
    });
}

/// Record one value of a histogram or add `value` to a counter.
fn record(spec: &Spec, value: f64, given: &[Tag<'_>]) {
    with_state(|state| {
        state
            .output
            .record(spec, value, tags(spec, state.domains, given))
    });
}

/// Run `act` with the state, only when metrics are on.
fn with_state(act: impl FnOnce(&State)) {
    if !on() {
        return;
    }
    #[cfg(any(test, feature = "testing"))]
    if let Some(state) = testing::current() {
        return act(&state);
    }
    if let Some(state) = STATE.get() {
        act(state);
    }
}

struct State {
    domains: bool,
    output: Output,
    gauges: Arc<Gauges>,
    /// The model ids that were sent, at most [`MODELS_MAX`].
    models: Mutex<BTreeSet<String>>,
}

impl State {
    fn sending_to(meter: &Meter, options: Options) -> Self {
        let gauges = Arc::new(Gauges::default());
        let instruments = SPECS
            .iter()
            .map(|spec| (spec.name, Instrument::new(meter, spec, options, &gauges)))
            .collect();
        State {
            domains: options.domains,
            output: Output::Meter(instruments),
            gauges,
            models: Mutex::default(),
        }
    }
}

/// Where recorded values go.
enum Output {
    Meter(BTreeMap<&'static str, Instrument>),
    #[cfg(any(test, feature = "testing"))]
    Test(Mutex<Vec<(&'static str, testing::Point)>>),
}

impl Output {
    fn record(&self, spec: &Spec, value: f64, tags: Vec<Tag<'_>>) {
        debug_assert!(
            !spec.kind.is_observable(),
            "{} is read when metrics are sent, it cannot be recorded",
            spec.name
        );
        match self {
            Output::Meter(instruments) => {
                if let Some(instrument) = instruments.get(spec.name) {
                    instrument.record(value, &key_values(tags));
                }
            }
            #[cfg(any(test, feature = "testing"))]
            Output::Test(points) => points
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((spec.name, testing::Point::new(value, tags))),
        }
    }
}

enum Instrument {
    Histogram(Histogram<f64>),
    Counter(Counter<u64>),
    FloatCounter(Counter<f64>),
    /// The meter asks for the points by itself.
    Observable,
}

impl Instrument {
    fn new(meter: &Meter, spec: &'static Spec, options: Options, gauges: &Arc<Gauges>) -> Self {
        let gauges = Arc::clone(gauges);
        let observe = move |observer: &dyn AsyncInstrument<f64>| {
            for (tags, value) in gauges.points(spec, options.domains) {
                observer.observe(value, &key_values(tags));
            }
        };
        match spec.kind {
            Kind::Histogram => Instrument::Histogram(
                meter
                    .f64_histogram(spec.name)
                    .with_unit(spec.unit)
                    .with_boundaries(spec.buckets.to_vec())
                    .build(),
            ),
            Kind::Counter => {
                Instrument::Counter(meter.u64_counter(spec.name).with_unit(spec.unit).build())
            }
            Kind::FloatCounter => {
                Instrument::FloatCounter(meter.f64_counter(spec.name).with_unit(spec.unit).build())
            }
            Kind::ObservableGauge => {
                meter
                    .f64_observable_gauge(spec.name)
                    .with_unit(spec.unit)
                    .with_callback(observe)
                    .build();
                Instrument::Observable
            }
            Kind::ObservableUpDownCounter => {
                meter
                    .f64_observable_up_down_counter(spec.name)
                    .with_unit(spec.unit)
                    .with_callback(observe)
                    .build();
                Instrument::Observable
            }
        }
    }

    fn record(&self, value: f64, tags: &[KeyValue]) {
        match self {
            Instrument::Histogram(histogram) => histogram.record(value, tags),
            Instrument::Counter(counter) => counter.add(value as u64, tags),
            Instrument::FloatCounter(counter) => counter.add(value, tags),
            Instrument::Observable => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use opentelemetry::metrics::{
        AsyncInstrumentBuilder, Callback, HistogramBuilder, InstrumentBuilder, InstrumentProvider,
        ObservableGauge, ObservableUpDownCounter, SyncInstrument,
    };

    use super::testing::{Point, record_all};
    use super::*;
    use crate::automation::Billing;

    pub(super) const NO_DOMAINS: Options = Options { domains: false };
    pub(super) const DOMAINS: Options = Options { domains: true };

    pub(super) fn point(value: f64, tags: &[(&'static str, &str)]) -> Point {
        Point {
            value,
            tags: tags.iter().map(|(k, v)| (*k, v.to_string())).collect(),
        }
    }

    /// Written out in full on purpose: a dashboard or an alarm somewhere
    /// rests on every one of these.
    #[test]
    fn the_table_of_metrics_is_pinned() {
        use Kind::*;
        let http: &[f64] = &[
            0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
        ];
        let mcp: &[f64] = &[
            0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
        ];
        let late: &[f64] = &[
            0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
            60.0,
        ];
        let db: &[f64] = &[
            0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
        ];
        let long: &[f64] = &[
            0.1, 0.5, 1.0, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1200.0, 1800.0,
        ];
        type Row = (
            &'static str,
            Kind,
            &'static str,
            &'static [&'static str],
            &'static [f64],
        );
        #[rustfmt::skip]
        let expected: &[Row] = &[
            ("http.server.request.duration", Histogram, "s",
                &["http.request.method", "http.route", "http.response.status_code", "url.scheme"], http),
            ("mcp.server.operation.duration", Histogram, "s",
                &["mcp.method.name", "gen_ai.tool.name", "error.type"], mcp),
            ("crystalline.server.lateness", Histogram, "s", &[], late),
            ("crystalline.job.duration", Histogram, "s", &["job", "domain"], long),
            ("db.client.connection.wait_time", Histogram, "s",
                &["db.client.connection.pool.name", "db.system.name"], db),
            ("db.client.connection.use_time", Histogram, "s",
                &["db.client.connection.pool.name", "db.system.name"], db),
            ("db.client.connection.timeouts", Counter, "{timeout}",
                &["db.client.connection.pool.name", "db.system.name"], &[]),
            ("db.client.connection.count", ObservableUpDownCounter, "{connection}",
                &["db.client.connection.pool.name", "db.system.name", "db.client.connection.state"], &[]),
            ("crystalline.store.lock.wait", Histogram, "s", &[], db),
            ("crystalline.store.lock.hold", Histogram, "s", &[], db),
            ("crystalline.embedding.backlog", ObservableGauge, "{chunk}", &["kind"], &[]),
            ("crystalline.embedding.duration", Histogram, "s", &["provider", "use", "error.type"], mcp),
            ("http.client.request.duration", Histogram, "s",
                &["http.request.method", "server.address", "http.response.status_code", "error.type"], http),
            ("crystalline.github.rate_limit.remaining", ObservableGauge, "{request}", &["resource"], &[]),
            ("crystalline.loop.run.duration", Histogram, "s", &["loop", "outcome", "domain"], long),
            ("crystalline.loop.cost", FloatCounter, "USD", &["loop", "model", "billing", "domain"], &[]),
            ("crystalline.loop.tokens", Counter, "{token}", &["loop", "model", "kind", "domain"], &[]),
            ("crystalline.loop.runner.last_seen", ObservableGauge, "s", &["loop"], &[]),
            ("crystalline.loop.due", ObservableGauge, "{item}", &["loop", "domain"], &[]),
            ("crystalline.users.active", ObservableGauge, "{user}", &["period", "access"], &[]),
            ("crystalline.users.frequency", ObservableGauge, "{user}", &["days"], &[]),
            ("crystalline.users.visits", Counter, "{visit}", &["access"], &[]),
            ("crystalline.users.actions", Counter, "{action}", &["action", "access"], &[]),
            ("crystalline.users.accounts", ObservableGauge, "{account}", &[], &[]),
        ];
        let found: Vec<Row> = SPECS
            .iter()
            .map(|s| (s.name, s.kind, s.unit, s.tags, s.buckets))
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn a_tag_outside_the_list_is_refused() {
        let given = [("job", "embed tick".into()), ("login", "ada".into())];

        // What a release build does: the tag is dropped, the rest stays.
        let (kept, refused) = split_tags(&JOB, false, &given);
        assert_eq!(kept, [("job", "embed tick".into())]);
        assert_eq!(refused, ["login"]);

        // What a debug build does on top: it stops.
        let built = std::panic::catch_unwind(|| tags(&JOB, false, &given));
        if cfg!(debug_assertions) {
            assert!(built.is_err());
        } else {
            assert_eq!(built.expect("no panic in a release build"), kept);
        }
    }

    #[test]
    fn off_records_nothing() {
        let recording = record_all(NO_DOMAINS);
        let all = || {
            record(&USERS_VISITS, 1.0, &[("access", "web".into())]);
            change_gauge(&USERS_ACCOUNTS, |readings| {
                readings.insert(vec![], Reading::Value(3.0));
            });
            watch_gauge(&EMBEDDING_BACKLOG, || vec![(vec![], 5.0)])
        };
        let points = || {
            [&USERS_VISITS, &USERS_ACCOUNTS, &EMBEDDING_BACKLOG]
                .map(|spec| recording.points(spec.name).len())
        };

        ON.store(false, Ordering::Relaxed);
        assert!(!on());
        assert!(all().is_none());
        assert_eq!(points(), [0, 0, 0]);

        ON.store(true, Ordering::Relaxed);
        assert!(on());
        let _watch = all().expect("a watch while metrics are on");
        assert_eq!(points(), [1, 1, 1]);
    }

    #[test]
    fn a_tool_call_names_its_tool_and_its_error() {
        let recording = record_all(NO_DOMAINS);
        let time = Duration::from_millis(1500);
        tool_call(Some("read_engram"), None, time);
        tool_call(None, Some(ToolError::Code(-32602)), time);
        tool_call(Some("read_engram"), Some(ToolError::Result), time);
        let method = ("mcp.method.name", "tools/call");
        let read = ("gen_ai.tool.name", "read_engram");
        let other = ("gen_ai.tool.name", "_OTHER");
        assert_eq!(
            recording.points(TOOL_CALL.name),
            [
                point(1.5, &[method, read]),
                point(1.5, &[method, other, ("error.type", "-32602")]),
                point(1.5, &[method, read, ("error.type", "_OTHER")]),
            ]
        );
    }

    #[test]
    fn a_connection_names_its_pool_and_its_database() {
        const POOL: &str = "db.client.connection.pool.name";
        const SYSTEM: &str = "db.system.name";
        const STATE: &str = "db.client.connection.state";
        let recording = record_all(NO_DOMAINS);
        pool_wait(Pool::Write, DbSystem::Postgres, Duration::from_millis(250));
        pool_timeout(Pool::Read, DbSystem::Postgres);
        let using = pool_use(Pool::Read, DbSystem::Turso);
        let watch = watch_pool(Pool::Read, DbSystem::Turso, Box::new(|| (3, 1)));

        assert_eq!(
            recording.points(POOL_WAIT.name),
            [point(0.25, &[(POOL, "write"), (SYSTEM, "postgresql")])]
        );
        assert_eq!(
            recording.points(POOL_TIMEOUTS.name),
            [point(1.0, &[(POOL, "read"), (SYSTEM, "postgresql")])]
        );
        assert_eq!(recording.points(POOL_USE.name), []);
        std::thread::sleep(Duration::from_millis(5));
        drop(using);
        let used = recording.points(POOL_USE.name);
        assert_eq!(
            used,
            [point(used[0].value, &[(POOL, "read"), (SYSTEM, "turso")])]
        );
        assert!(used[0].value >= 0.005, "{used:?}");

        let count =
            |state, count| point(count, &[(POOL, "read"), (SYSTEM, "turso"), (STATE, state)]);
        assert_eq!(
            recording.points(POOL_CONNECTIONS.name),
            [count("idle", 3.0), count("used", 1.0)]
        );
        drop(watch);
        assert_eq!(recording.points(POOL_CONNECTIONS.name), []);
    }

    #[test]
    fn the_store_lock_has_a_wait_and_a_hold() {
        let recording = record_all(NO_DOMAINS);
        store_lock_wait(Duration::from_millis(250));
        store_lock_hold(Duration::from_millis(1500));
        assert_eq!(recording.points(STORE_LOCK_WAIT.name), [point(0.25, &[])]);
        assert_eq!(recording.points(STORE_LOCK_HOLD.name), [point(1.5, &[])]);
    }

    #[test]
    fn an_embedding_call_names_its_provider_its_use_and_its_error() {
        let recording = record_all(NO_DOMAINS);
        let took = Duration::from_millis(500);
        embedding_call("local", false, None, took);
        embedding_call("openai-compatible", true, Some("unavailable"), took);
        embedding_call("openai", true, None, took);
        embedding_call("remote", true, None, took);
        embedding_call("bedrock", false, Some("refused"), took);
        embedding_call("http://embed.test/v1", false, None, took);

        let call =
            |provider: &str, used: &str| point(0.5, &[("provider", provider), ("use", used)]);
        let failed = |mut point: Point, error: &str| {
            point.tags.push(("error.type", error.to_string()));
            point
        };
        assert_eq!(
            recording.points(EMBEDDING_CALL.name),
            [
                call("local", "background"),
                failed(call("openai-compatible", "query"), "unavailable"),
                call("openai-compatible", "query"),
                call("openai-compatible", "query"),
                failed(call("bedrock", "background"), "refused"),
                call("_OTHER", "background"),
            ]
        );
    }

    #[test]
    fn a_backlog_is_read_and_then_worked_off() {
        let recording = record_all(NO_DOMAINS);
        let backlog = || recording.points(EMBEDDING_BACKLOG.name);
        embedding_backlog_done(Backlog::Engram, 2);
        assert_eq!(backlog(), [], "nobody read one");

        embedding_backlog(Backlog::Engram, 5);
        embedding_backlog(Backlog::Reflection, 3);
        embedding_backlog_done(Backlog::Engram, 2);
        let left = |engram: f64, reflection: f64| {
            [
                point(engram, &[("kind", "engram")]),
                point(reflection, &[("kind", "reflection")]),
            ]
        };
        assert_eq!(backlog(), left(3.0, 3.0));
        assert_eq!(backlog(), left(3.0, 3.0), "it stays");
        embedding_backlog_done(Backlog::Reflection, 9);
        assert_eq!(backlog(), left(3.0, 0.0), "never below nothing");
        embedding_backlog(Backlog::Engram, 8);
        assert_eq!(backlog(), left(8.0, 0.0));
    }

    /// A backlog that cannot be read any more is not told for ever, and work
    /// on it does not bring the old number back.
    #[test]
    fn a_backlog_nobody_reads_ends() {
        let recording = record_all(NO_DOMAINS);
        let ends = || {
            let mut ends = Vec::new();
            change_gauge(&EMBEDDING_BACKLOG, |readings| {
                for reading in readings.values() {
                    let Reading::Until(end, _) = reading else {
                        panic!("a backlog has an end: {reading:?}");
                    };
                    ends.push(*end);
                }
            });
            ends
        };
        let before = Instant::now();
        embedding_backlog(Backlog::Engram, 5);
        embedding_backlog(Backlog::Reflection, 2);
        let read = ends();
        let after = Instant::now();
        assert_eq!(read.len(), 2);
        for end in &read {
            assert!((before + BACKLOG_LASTS..=after + BACKLOG_LASTS).contains(end));
        }
        // Work on one kind is a sign of life for both: a pass keeps the
        // server from reading either.
        std::thread::sleep(Duration::from_millis(1));
        embedding_backlog_done(Backlog::Engram, 1);
        for (worked, read) in ends().iter().zip(&read) {
            assert!(worked > read);
        }

        change_gauge(&EMBEDDING_BACKLOG, |readings| {
            for reading in readings.values_mut() {
                *reading = Reading::Until(before, 4.0);
            }
        });
        embedding_backlog_done(Backlog::Engram, 1);
        assert_eq!(recording.points(EMBEDDING_BACKLOG.name), []);
    }

    #[test]
    fn a_github_request_tells_no_host() {
        let recording = record_all(NO_DOMAINS);
        let took = Duration::from_millis(250);
        let github = [
            "github.com",
            "api.github.com",
            "raw.githubusercontent.com",
            "objects.githubusercontent.com",
        ];
        let enterprise = [
            "evil-github.com",
            "github.com.example.org",
            "api.github.com.example.org",
            "evilgithubusercontent.com",
            "raw.githubusercontent.com.example.org",
            "git.example.org",
            "127.0.0.1",
            "",
        ];
        for host in github.iter().chain(&enterprise) {
            github_request("GET", host, Ok(200), took);
        }
        let sent = |address: &str| {
            point(
                0.25,
                &[
                    ("http.request.method", "GET"),
                    ("server.address", address),
                    ("http.response.status_code", "200"),
                ],
            )
        };
        let mut expected = vec![sent("github.com"); github.len()];
        expected.extend(vec![sent("enterprise"); enterprise.len()]);
        assert_eq!(recording.points(GITHUB_REQUEST.name), expected);
    }

    #[test]
    fn a_github_request_has_a_status_or_an_error() {
        let recording = record_all(NO_DOMAINS);
        let took = Duration::from_millis(250);
        github_request("POST", "github.com", Ok(404), took);
        github_request("BREW", "github.com", Err("timeout"), took);
        let address = ("server.address", "github.com");
        assert_eq!(
            recording.points(GITHUB_REQUEST.name),
            [
                point(
                    0.25,
                    &[
                        ("http.request.method", "POST"),
                        address,
                        ("http.response.status_code", "404"),
                    ]
                ),
                point(
                    0.25,
                    &[
                        ("http.request.method", "_OTHER"),
                        address,
                        ("error.type", "timeout"),
                    ]
                ),
            ]
        );
    }

    #[test]
    fn the_lowest_rate_limit_is_told_once() {
        let recording = record_all(NO_DOMAINS);
        let limits = || recording.points(GITHUB_RATE_LIMIT.name);
        for remaining in [40, 12, 30] {
            github_rate_limit("core", remaining);
        }
        github_rate_limit("graphql", 7);
        github_rate_limit("search", 0);
        github_rate_limit("integration_manifest", 9);
        github_rate_limit("acme/secret", 8);
        let left = |resource: &str, left: f64| point(left, &[("resource", resource)]);
        assert_eq!(
            limits(),
            [
                left("core", 12.0),
                left("graphql", 7.0),
                left("other", 8.0),
                left("search", 0.0),
            ]
        );
        assert_eq!(limits(), [], "nothing until the next answer");
        github_rate_limit("core", 30);
        assert_eq!(limits(), [left("core", 30.0)]);
    }

    fn used(model: &str) -> ModelUsage {
        ModelUsage {
            model: model.to_string(),
            input: None,
            output: None,
            cache_read: None,
            cache_write: None,
            cost_microusd: None,
            billing: None,
        }
    }

    #[test]
    fn a_loop_run_names_its_loop_its_outcome_and_with_the_option_its_domain() {
        for (options, domain) in [(NO_DOMAINS, None), (DOMAINS, Some(("domain", "docs")))] {
            let recording = record_all(options);
            let took = Duration::from_millis(90_500);
            loop_run(Loop::Evolve, RunOutcome::StoppedAtCap, "docs", took);
            let mut tags = vec![("loop", "evolve"), ("outcome", "stopped_at_cap")];
            tags.extend(domain);
            assert_eq!(recording.points(LOOP_RUN.name), [point(90.5, &tags)]);
        }
    }

    #[test]
    fn what_a_run_used_is_told_by_kind_and_its_cost_in_dollars() {
        let recording = record_all(DOMAINS);
        let usage = [
            ModelUsage {
                input: Some(300),
                output: Some(50),
                cache_read: Some(600),
                cache_write: Some(100),
                cost_microusd: Some(12_346),
                billing: Some(Billing::Api),
                ..used("haiku")
            },
            // Without `billing` nobody can say what the cost means.
            ModelUsage {
                output: Some(7),
                cost_microusd: Some(5),
                ..used("sonnet")
            },
            ModelUsage {
                cost_microusd: Some(2_000_000),
                billing: Some(Billing::Plan),
                ..used("sonnet")
            },
            ModelUsage {
                billing: Some(Billing::Api),
                ..used("silent")
            },
        ];
        loop_usage(Loop::Reflect, "docs", &usage);

        let tokens = |model: &str, kind: &str, count: f64| {
            let tags = [
                ("loop", "reflect"),
                ("model", model),
                ("kind", kind),
                ("domain", "docs"),
            ];
            point(count, &tags)
        };
        assert_eq!(
            recording.points(LOOP_TOKENS.name),
            [
                tokens("haiku", "input", 300.0),
                tokens("haiku", "output", 50.0),
                tokens("haiku", "cache_read", 600.0),
                tokens("haiku", "cache_write", 100.0),
                tokens("sonnet", "output", 7.0),
            ]
        );
        let cost = |model: &str, billing: &str, dollars: f64| {
            let tags = [
                ("loop", "reflect"),
                ("model", model),
                ("billing", billing),
                ("domain", "docs"),
            ];
            point(dollars, &tags)
        };
        assert_eq!(
            recording.points(LOOP_COST.name),
            [cost("haiku", "api", 0.012346), cost("sonnet", "plan", 2.0)]
        );
    }

    /// `other`, an address with an account number and an entry that says
    /// nothing take none of the 20 places.
    #[test]
    fn the_21st_model_is_other_and_the_first_20_stay() {
        let recording = record_all(NO_DOMAINS);
        let tell = |model: &str| {
            let usage = ModelUsage {
                input: Some(1),
                ..used(model)
            };
            loop_usage(Loop::Evolve, "docs", &[usage]);
        };
        let models = || -> Vec<String> {
            recording
                .points(LOOP_TOKENS.name)
                .into_iter()
                .map(|point| point.tags[1].1.clone())
                .collect()
        };
        tell("other");
        tell("arn:aws:bedrock:eu-west-1:123456789012:inference-profile/x");
        loop_usage(Loop::Evolve, "docs", &[used("silent")]);
        let first: Vec<String> = (1..=20).map(|n| format!("m{n}")).collect();
        for model in &first {
            tell(model);
        }
        for model in ["m21", "m22", "m1", "m20", "m21"] {
            tell(model);
        }
        let mut expected = vec!["other".to_string(); 2];
        expected.extend(first);
        expected.extend(["other", "other", "m1", "m20", "other"].map(String::from));
        assert_eq!(models(), expected);
    }

    #[test]
    fn a_runner_is_last_seen_when_it_asked() {
        let recording = record_all(NO_DOMAINS);
        let seen = || recording.points(LOOP_LAST_SEEN.name);
        let age = |lp: &str| -> f64 {
            let found = seen();
            let point = found.iter().find(|p| p.tags == [("loop", lp.to_string())]);
            point.unwrap_or_else(|| panic!("no {lp}: {found:?}")).value
        };
        let pause = Duration::from_millis(30);
        loop_has_agent(Loop::Reflect, false);
        assert_eq!(seen(), [], "no agent, no series");

        // One that never asked counts from when it came, however long the
        // server runs already.
        std::thread::sleep(pause);
        let came = Instant::now();
        loop_has_agent(Loop::Reflect, true);
        assert!(age("reflect") <= came.elapsed().as_secs_f64());
        assert_eq!(seen().len(), 1, "evolve has none");

        // Hearing of agents again does not set that back.
        std::thread::sleep(pause);
        loop_has_agent(Loop::Reflect, true);
        assert!(age("reflect") >= pause.as_secs_f64());

        let before = Instant::now();
        runner_asked(Loop::Reflect);
        assert!(age("reflect") <= before.elapsed().as_secs_f64());

        // Another agent for the loop is no question.
        std::thread::sleep(pause);
        loop_has_agent(Loop::Reflect, true);
        let since_asked = age("reflect");
        assert!(since_asked >= pause.as_secs_f64());
        assert!(since_asked <= before.elapsed().as_secs_f64());

        // An agent this process has not heard of shows with its question.
        runner_asked(Loop::Evolve);
        assert_eq!(seen().len(), 2);
        loop_has_agent(Loop::Reflect, false);
        assert_eq!(seen().len(), 1);
        age("evolve");

        // The first agent after the last one was removed starts at zero.
        std::thread::sleep(pause);
        let came = Instant::now();
        loop_has_agent(Loop::Reflect, true);
        assert!(age("reflect") <= came.elapsed().as_secs_f64());
    }

    #[test]
    fn what_is_due_is_added_up_or_told_by_domain() {
        let due = |domain: Option<&'static str>, items: f64| {
            let mut tags = vec![("loop", "reflect")];
            tags.extend(domain.map(|domain| ("domain", domain)));
            point(items, &tags)
        };
        for (options, both, one) in [
            (NO_DOMAINS, vec![due(None, 7.0)], due(None, 4.0)),
            (
                DOMAINS,
                vec![due(Some("docs"), 3.0), due(Some("team"), 4.0)],
                due(Some("team"), 4.0),
            ),
        ] {
            let recording = record_all(options);
            let told = || recording.points(LOOP_DUE.name);
            loop_due(Loop::Reflect, "docs", 9);
            loop_due(Loop::Reflect, "docs", 3);
            loop_due(Loop::Reflect, "team", 4);
            assert_eq!(told(), both);

            // The number of `docs` is as old as `minutes` now.
            let age = |minutes: u64| {
                let moved = Duration::from_secs(minutes * 60);
                change_gauge(&LOOP_DUE, |readings| {
                    for (tags, reading) in readings.iter_mut() {
                        let Reading::Until(end, _) = reading else {
                            panic!("a due number has an end: {reading:?}");
                        };
                        if tags.contains(&("domain", "docs".into())) {
                            let Some(earlier) = end.checked_sub(moved) else {
                                panic!("this machine started less than an hour ago");
                            };
                            *end = earlier;
                        }
                    }
                });
            };
            age(59);
            assert_eq!(told(), both, "59 minutes old");
            age(2);
            assert_eq!(told(), [one], "61 minutes old");
        }
    }

    #[test]
    fn what_a_person_did_is_counted_without_a_name() {
        let recording = record_all(NO_DOMAINS);
        for action in [
            Action::Search,
            Action::Read,
            Action::Write,
            Action::Discuss,
            Action::Share,
        ] {
            user_action(action, "web");
        }
        user_visit("claude-code");
        let expected = ["search", "read", "write", "discuss", "share"]
            .map(|action| point(1.0, &[("action", action), ("access", "web")]));
        assert_eq!(recording.points(USERS_ACTIONS.name), expected);
        assert_eq!(
            recording.points(USERS_VISITS.name),
            [point(1.0, &[("access", "claude-code")])]
        );
    }

    /// New counts take the place of all old ones, and counts nobody makes
    /// any more end after a quarter of an hour.
    #[test]
    fn the_counts_of_the_people_replace_each_other_and_end() {
        let recording = record_all(NO_DOMAINS);
        let told = |access: &str, people: u64, accounts: u64| {
            user_counts(UserCounts {
                active: vec![("1h", access.to_string(), people)],
                frequency: [people, 0, 1, 0],
                accounts,
            });
        };
        let before = Instant::now();
        told("glean", 3, 9);
        told("web", 2, 8);
        let after = Instant::now();
        for _ in 0..2 {
            assert_eq!(
                recording.points(USERS_ACTIVE.name),
                [point(2.0, &[("period", "1h"), ("access", "web")])]
            );
            assert_eq!(recording.points(USERS_ACCOUNTS.name), [point(8.0, &[])]);
            let mut frequency = recording.points(USERS_FREQUENCY.name);
            frequency.sort_by(|a, b| a.tags.cmp(&b.tags));
            assert_eq!(
                frequency,
                [
                    point(2.0, &[("days", "1")]),
                    point(0.0, &[("days", "12-30")]),
                    point(0.0, &[("days", "2-4")]),
                    point(1.0, &[("days", "5-11")]),
                ],
                "always the same four, with 0 where nobody is"
            );
        }
        let quarter = Duration::from_secs(15 * 60);
        for spec in [&USERS_ACTIVE, &USERS_FREQUENCY, &USERS_ACCOUNTS] {
            change_gauge(spec, |readings| {
                for reading in readings.values() {
                    let Reading::Until(end, _) = reading else {
                        panic!("a count has an end: {reading:?}");
                    };
                    assert!((before + quarter..=after + quarter).contains(end));
                }
            });
        }
        drop(recording);

        let recording = record_all(NO_DOMAINS);
        ON.store(false, Ordering::Relaxed);
        told("web", 2, 8);
        user_action(Action::Read, "web");
        user_visit("web");
        ON.store(true, Ordering::Relaxed);
        for spec in [
            USERS_ACTIVE,
            USERS_FREQUENCY,
            USERS_ACCOUNTS,
            USERS_ACTIONS,
            USERS_VISITS,
        ] {
            assert_eq!(recording.points(spec.name), [], "{}", spec.name);
        }
    }

    #[test]
    fn nothing_about_a_loop_is_kept_while_off() {
        let recording = record_all(NO_DOMAINS);
        ON.store(false, Ordering::Relaxed);
        loop_run(Loop::Evolve, RunOutcome::Done, "docs", Duration::ZERO);
        let usage = ModelUsage {
            input: Some(1),
            ..used("m")
        };
        loop_usage(Loop::Evolve, "docs", &[usage]);
        runner_asked(Loop::Evolve);
        loop_has_agent(Loop::Evolve, true);
        loop_due(Loop::Evolve, "docs", 1);
        ON.store(true, Ordering::Relaxed);
        for spec in [
            &LOOP_RUN,
            &LOOP_COST,
            &LOOP_TOKENS,
            &LOOP_LAST_SEEN,
            &LOOP_DUE,
        ] {
            assert_eq!(recording.points(spec.name), [], "{}", spec.name);
        }
    }

    #[test]
    fn a_use_that_starts_while_off_is_not_recorded() {
        let recording = record_all(NO_DOMAINS);
        ON.store(false, Ordering::Relaxed);
        let using = pool_use(Pool::Write, DbSystem::Turso);
        ON.store(true, Ordering::Relaxed);
        assert!(using.0.is_none(), "it read the clock");
        drop(using);
        assert_eq!(recording.points(POOL_USE.name), []);
    }

    #[test]
    fn the_domain_tag_needs_the_option() {
        let given = [("job", "evolve sweep".into()), ("domain", "docs".into())];
        for (options, expected) in [
            (NO_DOMAINS, point(2.0, &[("job", "evolve sweep")])),
            (
                DOMAINS,
                point(2.0, &[("job", "evolve sweep"), ("domain", "docs")]),
            ),
        ] {
            let recording = record_all(options);
            record(&JOB, 2.0, &given);
            assert_eq!(recording.points(JOB.name), [expected]);
        }
    }

    #[test]
    fn a_number_and_an_absent_tag_are_told_apart() {
        let recording = record_all(NO_DOMAINS);
        let request = |status: Option<u16>, error: Option<&str>| {
            record(
                &GITHUB_REQUEST,
                0.5,
                &[
                    ("error.type", error.into()),
                    ("http.response.status_code", status.into()),
                ],
            );
        };
        request(Some(404), None);
        request(None, Some("timeout"));
        assert_eq!(
            recording.points(GITHUB_REQUEST.name),
            [
                point(0.5, &[("http.response.status_code", "404")]),
                point(0.5, &[("error.type", "timeout")]),
            ]
        );
    }

    /// One instrument as a meter was asked for it.
    type Made = (String, Kind, Option<String>, Option<Vec<f64>>);

    /// A meter that writes down what is made from it and measured with it.
    #[derive(Default)]
    struct FakeMeter {
        made: Mutex<Vec<Made>>,
        callbacks: Mutex<Vec<(String, Vec<Callback<f64>>)>>,
        measured: Arc<Mutex<Vec<Measured>>>,
    }

    type Measured = (String, f64, Vec<KeyValue>);

    /// Notes each measurement under the name of its instrument.
    struct Noted(String, Arc<Mutex<Vec<Measured>>>);

    impl SyncInstrument<f64> for Noted {
        fn measure(&self, value: f64, tags: &[KeyValue]) {
            let note = (self.0.clone(), value, tags.to_vec());
            self.1.lock().unwrap().push(note);
        }
    }

    impl SyncInstrument<u64> for Noted {
        fn measure(&self, value: u64, tags: &[KeyValue]) {
            SyncInstrument::<f64>::measure(self, value as f64, tags);
        }
    }

    impl AsyncInstrument<f64> for Noted {
        fn observe(&self, value: f64, tags: &[KeyValue]) {
            SyncInstrument::<f64>::measure(self, value, tags);
        }
    }

    impl FakeMeter {
        fn make(
            &self,
            name: &str,
            kind: Kind,
            unit: Option<Cow<'static, str>>,
            buckets: Option<Vec<f64>>,
        ) -> Arc<Noted> {
            let unit = unit.map(Cow::into_owned);
            let made = (name.to_string(), kind, unit, buckets);
            self.made.lock().unwrap().push(made);
            Arc::new(Noted(name.to_string(), Arc::clone(&self.measured)))
        }

        /// Ask every gauge, as a sending does.
        fn send(&self) {
            for (name, callbacks) in self.callbacks.lock().unwrap().iter() {
                let observer = Noted(name.clone(), Arc::clone(&self.measured));
                callbacks.iter().for_each(|callback| callback(&observer));
            }
        }

        fn take_measured(&self) -> Vec<Measured> {
            std::mem::take(&mut *self.measured.lock().unwrap())
        }
    }

    impl InstrumentProvider for FakeMeter {
        fn f64_histogram(&self, b: HistogramBuilder<'_, Histogram<f64>>) -> Histogram<f64> {
            Histogram::new(self.make(&b.name, Kind::Histogram, b.unit, b.boundaries))
        }

        fn u64_counter(&self, b: InstrumentBuilder<'_, Counter<u64>>) -> Counter<u64> {
            Counter::new(self.make(&b.name, Kind::Counter, b.unit, None))
        }

        fn f64_counter(&self, b: InstrumentBuilder<'_, Counter<f64>>) -> Counter<f64> {
            Counter::new(self.make(&b.name, Kind::FloatCounter, b.unit, None))
        }

        fn f64_observable_gauge(
            &self,
            b: AsyncInstrumentBuilder<'_, ObservableGauge<f64>, f64>,
        ) -> ObservableGauge<f64> {
            self.make(&b.name, Kind::ObservableGauge, b.unit, None);
            let callbacks = (b.name.to_string(), b.callbacks);
            self.callbacks.lock().unwrap().push(callbacks);
            ObservableGauge::new()
        }

        fn f64_observable_up_down_counter(
            &self,
            b: AsyncInstrumentBuilder<'_, ObservableUpDownCounter<f64>, f64>,
        ) -> ObservableUpDownCounter<f64> {
            self.make(&b.name, Kind::ObservableUpDownCounter, b.unit, None);
            let callbacks = (b.name.to_string(), b.callbacks);
            self.callbacks.lock().unwrap().push(callbacks);
            ObservableUpDownCounter::new()
        }
    }

    #[test]
    fn install_makes_every_instrument_once_and_feeds_it() {
        let _alone = testing::alone();
        let first = Arc::new(FakeMeter::default());
        install(Meter::new(first.clone()), NO_DOMAINS);
        let second = Arc::new(FakeMeter::default());
        install(Meter::new(second.clone()), DOMAINS);
        assert!(on());

        let expected: Vec<Made> = SPECS
            .iter()
            .map(|spec| {
                let buckets = (spec.kind == Kind::Histogram).then(|| spec.buckets.to_vec());
                let unit = Some(spec.unit.to_string());
                (spec.name.to_string(), spec.kind, unit, buckets)
            })
            .collect();
        assert_eq!(*first.made.lock().unwrap(), expected);
        assert_eq!(*second.made.lock().unwrap(), []);

        let domain = || ("domain", "docs".into());
        record(
            &HTTP_REQUEST,
            0.2,
            &[("http.response.status_code", 200.into())],
        );
        record(&LOOP_TOKENS, 12.0, &[("kind", "input".into()), domain()]);
        record(&LOOP_COST, 0.012346, &[("billing", "api".into()), domain()]);
        let measured = |spec: &Spec, value: f64, tags: &[KeyValue]| {
            (spec.name.to_string(), value, tags.to_vec())
        };
        assert_eq!(
            first.take_measured(),
            [
                measured(
                    &HTTP_REQUEST,
                    0.2,
                    &[KeyValue::new("http.response.status_code", 200)]
                ),
                measured(&LOOP_TOKENS, 12.0, &[KeyValue::new("kind", "input")]),
                measured(&LOOP_COST, 0.012346, &[KeyValue::new("billing", "api")]),
            ]
        );

        change_gauge(&LOOP_DUE, |readings| {
            readings.insert(
                vec![("loop", "reflect".into()), domain()],
                Reading::Value(4.0),
            );
        });
        let _watch = watch_gauge(&POOL_CONNECTIONS, || {
            vec![(vec![("db.system.name", "turso".into())], 1.0)]
        });
        first.send();
        assert_eq!(
            first.take_measured(),
            [
                measured(
                    &POOL_CONNECTIONS,
                    1.0,
                    &[KeyValue::new("db.system.name", "turso")]
                ),
                measured(&LOOP_DUE, 4.0, &[KeyValue::new("loop", "reflect")]),
            ]
        );
    }
}
