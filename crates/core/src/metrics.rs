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
//! read is kept here, either as a reading somebody set or as a closure that
//! is asked.
//!
//! This module only names the `opentelemetry` API. What sends the numbers is
//! in `crystalline-service`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use opentelemetry::metrics::{AsyncInstrument, Counter, Histogram, Meter};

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
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the first reading with a borrowed tag uses it")
    )]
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

/// Record one value of a histogram or add `value` to a counter.
#[cfg_attr(
    not(any(test, debug_assertions)),
    expect(dead_code, reason = "the first recording function uses it")
)]
fn record(spec: &Spec, value: f64, given: &[Tag<'_>]) {
    with_state(|state| {
        state
            .output
            .record(spec, value, tags(spec, state.domains, given))
    });
}

/// Change the readings of a gauge in one step, so a sending never sees half
/// of it. `change` runs under the lock of all gauges: it must not call
/// another function of this module.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the first gauge with a reading uses it")
)]
fn change_gauge(spec: &Spec, change: impl FnOnce(&mut Readings)) {
    with_state(|state| change(state.gauges.lock().readings.entry(spec.name).or_default()));
}

/// Ask `read` for points of a gauge at each sending, until the returned
/// [`Watch`] is dropped. `None` while metrics are off. `read` runs on the
/// sending thread: it must not panic or wait.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the first gauge with a closure uses it")
)]
fn watch_gauge(
    spec: &Spec,
    read: impl Fn() -> Vec<(Vec<Tag<'static>>, f64)> + Send + Sync + 'static,
) -> Option<Watch> {
    let mut watch = None;
    with_state(|state| watch = Some(state.gauges.watch(spec, Arc::new(read))));
    watch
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
            !matches!(
                spec.kind,
                Kind::ObservableGauge | Kind::ObservableUpDownCounter
            ),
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

/// What a gauge says for one set of tags until it is changed.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "each gauge with a reading uses one of them")
)]
enum Reading {
    /// The value at every sending.
    Value(f64),
    /// The value at the next sending, then nothing.
    Once(f64),
    /// The value until that moment, then nothing.
    Until(Instant, f64),
    /// The seconds since that moment.
    Since(Instant),
}

impl Reading {
    fn value(self, now: Instant) -> Option<f64> {
        match self {
            Reading::Value(value) | Reading::Once(value) => Some(value),
            Reading::Until(end, value) => (now < end).then_some(value),
            Reading::Since(start) => Some(now.saturating_duration_since(start).as_secs_f64()),
        }
    }
}

/// The readings of one gauge, by the tags as they were given. The `domain`
/// is still in there when it is not sent, so two domains do not overwrite
/// each other.
type Readings = BTreeMap<Vec<Tag<'static>>, Reading>;

type Read = dyn Fn() -> Vec<(Vec<Tag<'static>>, f64)> + Send + Sync;

/// What the gauges say when metrics are sent.
#[derive(Default)]
struct Gauges(Mutex<GaugeSources>);

#[derive(Default)]
struct GaugeSources {
    readings: BTreeMap<&'static str, Readings>,
    /// By id. The name is the one of the gauge.
    watches: BTreeMap<u64, (&'static str, Arc<Read>)>,
    next_watch: u64,
}

impl Gauges {
    fn lock(&self) -> MutexGuard<'_, GaugeSources> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn watch(self: &Arc<Self>, spec: &Spec, read: Arc<Read>) -> Watch {
        let mut sources = self.lock();
        let id = sources.next_watch;
        sources.next_watch += 1;
        sources.watches.insert(id, (spec.name, read));
        Watch {
            gauges: Arc::clone(self),
            id,
        }
    }

    /// The points of one gauge now. Sources that end up with the same tags
    /// are added up: two pools of one name, or two domains when the domain is
    /// not sent.
    fn points(&self, spec: &Spec, domains: bool) -> Vec<(Vec<Tag<'static>>, f64)> {
        let now = Instant::now();
        let mut found = Vec::new();
        let mut watches = Vec::new();
        {
            let mut sources = self.lock();
            if let Some(readings) = sources.readings.get_mut(spec.name) {
                for (tags, reading) in readings.iter() {
                    found.extend(reading.value(now).map(|value| (tags.clone(), value)));
                }
                readings.retain(|_, reading| !matches!(reading, Reading::Once(_)));
            }
            for (name, read) in sources.watches.values() {
                if *name == spec.name {
                    watches.push(Arc::clone(read));
                }
            }
        }
        // Outside the lock: a closure may let go of the last handle on what
        // it reads, and that drops a `Watch`, which takes the lock.
        for read in watches {
            found.extend(read());
        }

        let mut points: BTreeMap<Vec<Tag<'static>>, f64> = BTreeMap::new();
        for (given, value) in found {
            *points.entry(tags(spec, domains, &given)).or_default() += value;
        }
        points.into_iter().collect()
    }
}

/// Keeps a closure registered for a gauge until it is dropped.
#[must_use = "the closure is only asked until this is dropped"]
struct Watch {
    gauges: Arc<Gauges>,
    id: u64,
}

impl Drop for Watch {
    fn drop(&mut self) {
        // The closure is dropped after the lock is free, because what it
        // holds may drop another `Watch`.
        let _read = self.gauges.lock().watches.remove(&self.id);
    }
}

/// The metrics a test recorded, without a receiver.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::*;

    /// One value with its tags, in the order of [`Spec::tags`].
    #[derive(Debug, Clone, PartialEq)]
    pub struct Point {
        pub value: f64,
        pub tags: Vec<(&'static str, String)>,
    }

    impl Point {
        pub(super) fn new(value: f64, tags: Vec<Tag<'_>>) -> Self {
            let tags = tags
                .into_iter()
                .filter_map(|(name, value)| match value {
                    TagValue::Text(text) => Some((name, text.into_owned())),
                    TagValue::Number(number) => Some((name, number.to_string())),
                    TagValue::Absent => None,
                })
                .collect();
            Point { value, tags }
        }
    }

    /// Held by the one test that records or turns metrics on.
    static ALONE: Mutex<()> = Mutex::new(());
    static CURRENT: Mutex<Option<Arc<State>>> = Mutex::new(None);

    pub(super) fn alone() -> MutexGuard<'static, ()> {
        ALONE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state of the running recording.
    pub(super) fn current() -> Option<Arc<State>> {
        CURRENT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_current(state: Option<Arc<State>>) {
        *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = state;
    }

    /// Turn metrics on and keep every point of this process until the
    /// [`Recording`] is dropped. A second call waits for that, so one test
    /// holds at most one. It starts empty, gauges included. With
    /// `cargo test`, tests that run beside it in the same process record into
    /// it too; `cargo nextest` gives each test its own process.
    pub fn record_all(options: Options) -> Recording {
        let alone = alone();
        let state = Arc::new(State {
            domains: options.domains,
            output: Output::Test(Mutex::default()),
            gauges: Arc::default(),
        });
        set_current(Some(Arc::clone(&state)));
        ON.store(true, Ordering::Relaxed);
        Recording {
            state,
            _alone: alone,
        }
    }

    /// What was recorded since [`record_all`].
    #[must_use = "metrics are off again when this is dropped"]
    pub struct Recording {
        state: Arc<State>,
        _alone: MutexGuard<'static, ()>,
    }

    impl Recording {
        /// The points of the metric `name`. For a histogram or a counter,
        /// one per call in the order of the calls. For a gauge, what a
        /// sending would read now; as with a sending, a value that is told
        /// once is gone afterwards.
        ///
        /// # Panics
        ///
        /// When there is no metric `name`.
        pub fn points(&self, name: &str) -> Vec<Point> {
            let spec = SPECS
                .iter()
                .find(|spec| spec.name == name)
                .unwrap_or_else(|| panic!("there is no metric {name}"));
            if matches!(
                spec.kind,
                Kind::ObservableGauge | Kind::ObservableUpDownCounter
            ) {
                return self
                    .state
                    .gauges
                    .points(spec, self.state.domains)
                    .into_iter()
                    .map(|(tags, value)| Point::new(value, tags))
                    .collect();
            }
            let Output::Test(points) = &self.state.output else {
                return Vec::new();
            };
            points
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|(recorded, _)| *recorded == name)
                .map(|(_, point)| point.clone())
                .collect()
        }
    }

    impl Drop for Recording {
        fn drop(&mut self) {
            ON.store(STATE.get().is_some(), Ordering::Relaxed);
            set_current(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use opentelemetry::metrics::{
        AsyncInstrumentBuilder, Callback, HistogramBuilder, InstrumentBuilder, InstrumentProvider,
        ObservableGauge, ObservableUpDownCounter, SyncInstrument,
    };

    use super::testing::{Point, record_all};
    use super::*;

    const NO_DOMAINS: Options = Options { domains: false };
    const DOMAINS: Options = Options { domains: true };

    fn point(value: f64, tags: &[(&'static str, &str)]) -> Point {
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

    /// Without the option two domains are one series, and their numbers are
    /// added up instead of the last one winning.
    #[test]
    fn readings_that_differ_only_in_the_domain_are_added_up() {
        for (options, expected) in [
            (NO_DOMAINS, vec![point(7.0, &[("loop", "evolve")])]),
            (
                DOMAINS,
                vec![
                    point(3.0, &[("loop", "evolve"), ("domain", "docs")]),
                    point(4.0, &[("loop", "evolve"), ("domain", "team")]),
                ],
            ),
        ] {
            let recording = record_all(options);
            for (domain, due) in [("docs", 9.0), ("docs", 3.0), ("team", 4.0)] {
                change_gauge(&LOOP_DUE, |readings| {
                    let tags = vec![
                        ("loop", "evolve".into()),
                        ("domain", TagValue::from(domain).into_owned()),
                    ];
                    readings.insert(tags, Reading::Value(due));
                });
            }
            assert_eq!(recording.points(LOOP_DUE.name), expected);
        }
    }

    #[test]
    fn a_reading_lasts_as_long_as_it_says() {
        let recording = record_all(NO_DOMAINS);
        let read = |reading: Reading| {
            change_gauge(&USERS_ACCOUNTS, |readings| {
                readings.insert(vec![], reading);
            });
            let values = || recording.points(USERS_ACCOUNTS.name).pop().map(|p| p.value);
            (values(), values())
        };
        let now = Instant::now();
        let hour = Duration::from_secs(3600);

        assert_eq!(read(Reading::Value(8.0)), (Some(8.0), Some(8.0)));
        assert_eq!(read(Reading::Once(8.0)), (Some(8.0), None));
        assert_eq!(
            read(Reading::Until(now + hour, 8.0)),
            (Some(8.0), Some(8.0))
        );
        assert_eq!(read(Reading::Until(now, 8.0)), (None, None));
        let (Some(first), Some(second)) = read(Reading::Since(now)) else {
            panic!("a moment has an age");
        };
        assert!(0.0 < first && first < second && second < 3600.0);
    }

    #[test]
    fn a_watch_is_asked_until_it_is_dropped() {
        let recording = record_all(NO_DOMAINS);
        let used = |count: f64| {
            watch_gauge(&POOL_CONNECTIONS, move || {
                vec![(vec![("db.client.connection.state", "used".into())], count)]
            })
        };
        let connections = || recording.points(POOL_CONNECTIONS.name);
        let tags = [("db.client.connection.state", "used")];

        let first = used(2.0);
        let second = used(5.0);
        assert_eq!(connections(), [point(7.0, &tags)]);
        drop(first);
        assert_eq!(connections(), [point(5.0, &tags)]);
        drop(second);
        assert_eq!(connections(), []);
    }

    /// A store that goes away while its pool is read drops its watch on the
    /// sending thread.
    #[test]
    fn a_watch_may_be_dropped_while_it_is_read() {
        let recording = record_all(NO_DOMAINS);
        let own: Arc<Mutex<Option<Watch>>> = Arc::default();
        let inside = Arc::clone(&own);
        let watch = watch_gauge(&USERS_ACCOUNTS, move || {
            drop(inside.lock().unwrap().take());
            vec![(vec![], 1.0)]
        });
        *own.lock().unwrap() = watch;

        assert_eq!(recording.points(USERS_ACCOUNTS.name).len(), 1);
        assert_eq!(recording.points(USERS_ACCOUNTS.name).len(), 0);
    }

    #[test]
    fn a_recording_starts_empty_and_turns_metrics_off_again() {
        let recording = record_all(NO_DOMAINS);
        record(&LATENESS, 1.0, &[]);
        change_gauge(&USERS_ACCOUNTS, |readings| {
            readings.insert(vec![], Reading::Value(3.0));
        });
        assert_eq!(recording.points(LATENESS.name).len(), 1);
        drop(recording);

        let alone = testing::alone();
        assert_eq!(on(), STATE.get().is_some());
        drop(alone);

        let recording = record_all(NO_DOMAINS);
        assert_eq!(recording.points(LATENESS.name), []);
        assert_eq!(recording.points(USERS_ACCOUNTS.name), []);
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
