//! Whether metrics are sent, where to and how: the switches, the OTLP
//! exporter and the lines in the log about both. What is measured is in
//! [`crystalline_core::metrics`].
//!
//! The library reads the standard `OTEL_*` variables itself. [`decide`]
//! reads some of them too, because the library only ignores a value it
//! cannot use, and because a variable set for another program must not make
//! Crystalline send anything.
//!
//! No line in the log holds the path, the user, the password or the headers
//! of the receiver's address. The library's error text can hold them, so it
//! is never logged.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crystalline_core::log_limit::{LOG_AGAIN_AFTER, OncePer};
use crystalline_core::metrics::{KeyValue, MeterProvider, Options};
use opentelemetry_otlp::{
    MetricExporter, OTEL_EXPORTER_OTLP_TIMEOUT_DEFAULT, Protocol, WithExportConfig,
};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::{OTelSdkError, OTelSdkResult};
use opentelemetry_sdk::metrics::data::ResourceMetrics;
use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
use opentelemetry_sdk::metrics::{
    OTEL_METRIC_EXPORT_INTERVAL_DEFAULT, PeriodicReader, SdkMeterProvider, Temporality,
};

/// Turns metrics on (`otlp`) or off (`off`, or unset).
pub const METRICS_VAR: &str = "CRYSTALLINE_METRICS";
/// Adds the names of domains to the metrics.
pub const DOMAINS_VAR: &str = "CRYSTALLINE_METRICS_DOMAINS";
/// Adds the metrics about how much the server is used.
pub const USAGE_VAR: &str = "CRYSTALLINE_METRICS_USAGE";

// The standard variables. Of each pair the first one wins, as in the library.
const ENDPOINT_VARS: [&str; 2] = [
    "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
];
const PROTOCOL_VARS: [&str; 2] = [
    "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL",
    "OTEL_EXPORTER_OTLP_PROTOCOL",
];
const COMPRESSION_VARS: [&str; 2] = [
    "OTEL_EXPORTER_OTLP_METRICS_COMPRESSION",
    "OTEL_EXPORTER_OTLP_COMPRESSION",
];
const TIMEOUT_VARS: [&str; 2] = [
    "OTEL_EXPORTER_OTLP_METRICS_TIMEOUT",
    "OTEL_EXPORTER_OTLP_TIMEOUT",
];
const TEMPORALITY_VAR: &str = "OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE";

const INTERVAL_VAR: &str = "OTEL_METRIC_EXPORT_INTERVAL";

const DEFAULT_ENDPOINT: &str = "http://localhost:4318";
const SERVICE_NAME: &str = "crystalline";

/// What is sent, and where to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Send the names of domains.
    pub domains: bool,
    /// Send how much the server is used.
    pub usage: bool,
    /// The receiver as `host:port`, the only part of its address that may be
    /// shown.
    pub endpoint_shown: String,
}

/// Whether metrics are sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Nothing is sent.
    Off {
        /// Why, when somebody may wonder and no warning says it already.
        reason: Option<String>,
    },
    /// Metrics are sent.
    On(Settings),
}

/// Decide from the environment, with the warnings about values that cannot
/// be used. An empty variable counts as unset. A warning names the variable
/// and never its value, which could be an address in the wrong place.
pub fn decide(var: impl Fn(&str) -> Option<String>) -> (Decision, Vec<String>) {
    let var = |name: &str| var(name).filter(|value| !value.is_empty());
    let first = |names| first_set(var, names);
    let off = Decision::Off { reason: None };

    let asked = var(METRICS_VAR).map(|value| value.trim().to_ascii_lowercase());
    match asked.as_deref() {
        Some("otlp") => {}
        None | Some("off") => {
            let usage = var(USAGE_VAR).is_some_and(|value| switch(&value) == Some(true));
            if usage {
                let warning = format!(
                    "{USAGE_VAR} does nothing without {METRICS_VAR}=otlp. Metrics stay off."
                );
                return (off, vec![warning]);
            }
            let reason = match first(ENDPOINT_VARS) {
                Some((name, _)) if asked.is_none() => Some(format!(
                    "{name} is set, but only {METRICS_VAR}=otlp turns metrics on"
                )),
                _ => None,
            };
            return (Decision::Off { reason }, Vec::new());
        }
        Some(_) => {
            let warning = format!("{METRICS_VAR} must be otlp or off. Metrics stay off.");
            return (off, vec![warning]);
        }
    }

    if let Some((name, protocol)) = first(PROTOCOL_VARS)
        && !protocol.eq_ignore_ascii_case("http/protobuf")
    {
        let warning = format!(
            "{name} must be http/protobuf, which receivers take on port 4318. Metrics stay off."
        );
        return (off, vec![warning]);
    }
    let (name, address) = address(var);
    let Some(address) = address else {
        let warning = format!(
            "{name} is not an http or https address, or it has an @ after the host. Metrics stay off."
        );
        return (off, vec![warning]);
    };

    let mut warnings = Vec::new();
    let mut option = |name: &str| {
        let Some(value) = var(name) else {
            return false;
        };
        switch(&value).unwrap_or_else(|| {
            warnings.push(format!("{name} must be true or false. It stays off."));
            false
        })
    };
    let settings = Settings {
        domains: option(DOMAINS_VAR),
        usage: option(USAGE_VAR),
        endpoint_shown: address.shown,
    };
    if address.signs_in {
        warnings.push(format!(
            "The user and password in {name} are not sent. Use OTEL_EXPORTER_OTLP_HEADERS to sign in."
        ));
    }
    if let Some((name, compression)) = first(COMPRESSION_VARS)
        && !compression.eq_ignore_ascii_case("none")
    {
        warnings.push(format!(
            "{name} is ignored. Metrics are sent without compression."
        ));
    }
    if var(TEMPORALITY_VAR).is_some_and(|value| value.parse::<Temporality>().is_err()) {
        warnings.push(format!(
            "{TEMPORALITY_VAR} must be cumulative, delta or lowmemory. Metrics are sent as cumulative."
        ));
    }
    if let Some(interval) = replaced_interval(var) {
        warnings.push(format!(
            "{INTERVAL_VAR} must be a number of milliseconds above 0. Metrics are sent every {} seconds.",
            interval.as_secs()
        ));
    }
    if let Some((name, timeout)) = replaced_timeout(var) {
        warnings.push(format!(
            "{name} must be a number of milliseconds above 0. A sending may take {} seconds.",
            timeout.as_secs()
        ));
    }
    (Decision::On(settings), warnings)
}

fn switch(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" | "" => Some(false),
        _ => None,
    }
}

/// The first variable of a pair that is set, as the library picks it.
fn first_set(
    var: impl Fn(&str) -> Option<String>,
    names: [&'static str; 2],
) -> Option<(&'static str, String)> {
    names.into_iter().find_map(|name| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(|value| (name, value))
    })
}

/// Where the metrics go.
#[derive(Debug, PartialEq, Eq)]
struct Address {
    /// The whole address, without a user and a password.
    uri: String,
    /// `host:port`.
    shown: String,
    /// The variable holds a user or a password.
    signs_in: bool,
}

/// The variable the address comes from, and the address when the library can
/// send to it.
///
/// It is the address the library makes of the same variables, but without
/// the user and the password. The library does not send them, and its HTTP
/// client writes them to the log at DEBUG.
fn address(var: impl Fn(&str) -> Option<String>) -> (&'static str, Option<Address>) {
    let [metrics_var, general_var] = ENDPOINT_VARS;
    let (name, mut endpoint) = first_set(var, ENDPOINT_VARS)
        .unwrap_or_else(|| (general_var, DEFAULT_ENDPOINT.to_string()));
    // Checked before the path is added too: "http://" would become an
    // address with the host "v1".
    if without_credentials(&endpoint).is_none() {
        return (name, None);
    }
    if name != metrics_var {
        if endpoint.ends_with('/') {
            endpoint.pop();
        }
        endpoint.push_str("/v1/metrics");
    }
    (name, without_credentials(&endpoint))
}

/// `None` too for an address with an `@` after its host: `http://user:12/34@host`
/// is a password with a `/` in it, and the part before the `/` would be taken
/// for the host and shown.
fn without_credentials(endpoint: &str) -> Option<Address> {
    let (_, rest) = endpoint.split_once("://")?;
    let after_host = rest.find(['/', '?', '#']).map_or("", |at| &rest[at..]);
    if after_host.contains('@') {
        return None;
    }
    let uri: http::Uri = endpoint.parse().ok()?;
    let authority = uri.authority()?.as_str();
    let (signs_in, host) = match authority.rsplit_once('@') {
        Some((_, host)) => (true, host),
        None => (false, authority),
    };
    let uri = format!("{}://{host}{}", uri.scheme_str()?, uri.path_and_query()?);
    // The library reads the address as a `Uri` first and as a `Url` for
    // every request, so both must accept it.
    uri.parse::<http::Uri>().ok()?;
    let url = reqwest::Url::parse(&uri).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let shown = format!("{}:{}", url.host_str()?, url.port_or_known_default()?);
    Some(Address {
        uri,
        shown,
        signs_in,
    })
}

/// One line at the start, or none when nobody asked for metrics. A warning
/// is a line of its own.
fn log_decision(decision: &Decision, warnings: &[String]) {
    for warning in warnings {
        tracing::warn!("{warning}");
    }
    match decision {
        Decision::On(settings) => tracing::info!(
            endpoint = %settings.endpoint_shown,
            domains = settings.domains,
            usage = settings.usage,
            "metrics on"
        ),
        Decision::Off {
            reason: Some(reason),
        } => tracing::info!(reason = %reason, "metrics off"),
        Decision::Off { reason: None } => {}
    }
}

/// Whether the library can work with this number of milliseconds. It takes
/// a 0 as it is: it would send without a pause, or give up at once.
fn usable_millis(value: &str) -> bool {
    value.parse::<u64>().is_ok_and(|millis| millis > 0)
}

/// The interval to use when the variable holds none that can be used.
fn replaced_interval(var: impl Fn(&str) -> Option<String>) -> Option<Duration> {
    let value = var(INTERVAL_VAR).filter(|value| !value.is_empty())?;
    (!usable_millis(&value)).then_some(OTEL_METRIC_EXPORT_INTERVAL_DEFAULT)
}

/// The time limit of a sending to use when the variable, which is named
/// here, holds none that can be used.
fn replaced_timeout(var: impl Fn(&str) -> Option<String>) -> Option<(&'static str, Duration)> {
    let (name, value) = first_set(var, TIMEOUT_VARS)?;
    (!usable_millis(&value)).then_some((name, OTEL_EXPORTER_OTLP_TIMEOUT_DEFAULT))
}

/// The name this server is sent under, unless the environment names it.
fn service_name(var: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    let named = var("OTEL_SERVICE_NAME").is_some_and(|name| !name.is_empty());
    let named_in_attributes = var("OTEL_RESOURCE_ATTRIBUTES").is_some_and(|attributes| {
        attributes
            .split(',')
            .filter_map(|attribute| attribute.split_once('='))
            .any(|(key, value)| key.trim() == "service.name" && !value.trim().is_empty())
    });
    (!named && !named_in_attributes).then_some(SERVICE_NAME)
}

/// What we say about the sender: its version and this one process. No host
/// name: it could name a person's machine.
fn attributes(instance_id: &str, service_name: Option<&'static str>) -> Vec<KeyValue> {
    let mut attributes = vec![
        KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
        KeyValue::new("service.instance.id", instance_id.to_string()),
    ];
    attributes.extend(service_name.map(|name| KeyValue::new("service.name", name)));
    attributes
}

/// An `interval` given here wins over the variable the library reads.
fn provider_for<E: PushMetricExporter>(
    exporter: E,
    resource: Resource,
    interval: Option<Duration>,
) -> SdkMeterProvider {
    let mut reader = PeriodicReader::builder(exporter);
    if let Some(interval) = interval {
        reader = reader.with_interval(interval);
    }
    SdkMeterProvider::builder()
        .with_reader(reader.build())
        .with_resource(resource)
        .build()
}

/// The provider of this process. It stays here for good: dropping the last
/// one shuts it down, which can block for five seconds.
static PROVIDER: OnceLock<SdkMeterProvider> = OnceLock::new();

/// Start to send metrics when the environment asks for it, and say so in
/// the log. `None` when metrics are off, and for every call after the one
/// that started them.
///
/// It neither connects nor waits for the receiver.
pub fn start(instance_id: &str) -> Option<Handle> {
    let var = |name: &str| std::env::var(name).ok();
    let (decision, mut warnings) = decide(var);
    let settings = match decision {
        Decision::On(settings) => settings,
        off => {
            log_decision(&off, &warnings);
            return None;
        }
    };
    let exporter = address(var).1.and_then(|address| {
        let mut exporter = MetricExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(address.uri);
        if let Some((_, timeout)) = replaced_timeout(var) {
            exporter = exporter.with_timeout(timeout);
        }
        exporter.build().ok()
    });
    let Some(exporter) = exporter else {
        warnings.push("The sender of the metrics could not be set up. Metrics stay off.".into());
        log_decision(&Decision::Off { reason: None }, &warnings);
        return None;
    };

    let mut first = false;
    let provider = PROVIDER.get_or_init(|| {
        first = true;
        provider_for(
            ToldExporter::new(exporter, &settings.endpoint_shown),
            Resource::builder()
                .with_attributes(attributes(instance_id, service_name(var)))
                .build(),
            replaced_interval(var),
        )
    });
    if !first {
        return None;
    }
    crystalline_core::metrics::install(
        provider.meter(SERVICE_NAME),
        Options {
            domains: settings.domains,
        },
    );
    log_decision(&Decision::On(settings.clone()), &warnings);
    Some(Handle {
        settings,
        provider: provider.clone(),
    })
}

/// Metrics that are being sent.
#[derive(Debug)]
pub struct Handle {
    settings: Settings,
    provider: SdkMeterProvider,
}

impl Handle {
    /// What is sent, and where to.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Send the last numbers and stop. Blocks for at most `wait` and answers
    /// whether it ended in that time, sent or not.
    ///
    /// The library takes no time limit and can need five seconds, so it runs
    /// on a thread of its own, which is left behind when the time is up.
    pub fn finish(self, wait: Duration) -> bool {
        let (ended, end) = mpsc::channel();
        let shutdown = std::thread::Builder::new()
            .name("metrics-finish".to_string())
            .spawn(move || {
                let _ = ended.send(self.provider.shutdown());
            });
        shutdown.is_ok()
            && matches!(
                end.recv_timeout(wait),
                Ok(result) if !matches!(result, Err(OTelSdkError::Timeout(_)))
            )
    }
}

/// An exporter that says in the log when its receiver fails: at most one
/// warning in ten minutes, and one line when it works again. The library
/// itself logs nothing.
struct ToldExporter<E> {
    inner: E,
    endpoint_shown: String,
    failures: OncePer,
    /// A warning was written and no recovery since.
    warned: AtomicBool,
    clock: fn() -> Instant,
}

impl<E> ToldExporter<E> {
    fn new(inner: E, endpoint_shown: &str) -> ToldExporter<E> {
        ToldExporter {
            inner,
            endpoint_shown: endpoint_shown.to_string(),
            failures: OncePer::new(LOG_AGAIN_AFTER),
            warned: AtomicBool::new(false),
            clock: Instant::now,
        }
    }

    fn tell(&self, sent: bool) {
        let endpoint = &self.endpoint_shown;
        if sent {
            if self.warned.swap(false, Ordering::Relaxed) {
                tracing::info!(%endpoint, "metrics are sent again");
            }
        } else if let Some(suppressed) = self.failures.decide(endpoint, (self.clock)()) {
            self.warned.store(true, Ordering::Relaxed);
            tracing::warn!(%endpoint, suppressed, "metrics could not be sent");
        }
    }
}

impl<E: PushMetricExporter> PushMetricExporter for ToldExporter<E> {
    async fn export(&self, metrics: &ResourceMetrics) -> OTelSdkResult {
        let result = self.inner.export(metrics).await;
        self.tell(result.is_ok());
        result
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn temporality(&self) -> Temporality {
        self.inner.temporality()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use super::*;

    type Env<'a> = &'a [(&'a str, &'a str)];

    fn env(vars: Env<'_>) -> impl Fn(&str) -> Option<String> {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        move |asked| {
            vars.iter()
                .find(|(name, _)| name == asked)
                .map(|(_, value)| value.clone())
        }
    }

    fn off() -> Decision {
        Decision::Off { reason: None }
    }

    fn on(domains: bool, usage: bool, endpoint_shown: &str) -> Decision {
        Decision::On(Settings {
            domains,
            usage,
            endpoint_shown: endpoint_shown.to_string(),
        })
    }

    #[test]
    fn the_switches_decide_as_documented() {
        const OTLP: (&str, &str) = ("CRYSTALLINE_METRICS", "otlp");
        const ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
        const PROTOCOL: &str = "OTEL_EXPORTER_OTLP_PROTOCOL";
        const METRICS_PROTOCOL: &str = "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL";
        const DOMAINS: &str = "CRYSTALLINE_METRICS_DOMAINS";
        const USAGE: &str = "CRYSTALLINE_METRICS_USAGE";
        const TEMPORALITY: &str = "OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE";
        const INTERVAL: &str = "OTEL_METRIC_EXPORT_INTERVAL";
        const TIMEOUT: &str = "OTEL_EXPORTER_OTLP_TIMEOUT";
        const METRICS_TIMEOUT: &str = "OTEL_EXPORTER_OTLP_METRICS_TIMEOUT";
        let local = || on(false, false, "localhost:4318");

        // The environment, the decision, and a word of each warning.
        let cases: Vec<(Env<'_>, Decision, &[&str])> = vec![
            (&[], off(), &[]),
            (&[("CRYSTALLINE_METRICS", "")], off(), &[]),
            (&[("CRYSTALLINE_METRICS", "off")], off(), &[]),
            (
                &[("CRYSTALLINE_METRICS", "off"), (ENDPOINT, "http://a:4318")],
                off(),
                &[],
            ),
            (
                &[("CRYSTALLINE_METRICS", "datadog")],
                off(),
                &["CRYSTALLINE_METRICS"],
            ),
            (&[OTLP], local(), &[]),
            (&[("CRYSTALLINE_METRICS", " OTLP ")], local(), &[]),
            (&[OTLP, (ENDPOINT, "")], local(), &[]),
            // The protocol.
            (&[OTLP, (PROTOCOL, "http/protobuf")], local(), &[]),
            (&[OTLP, (PROTOCOL, "grpc")], off(), &["4318"]),
            (&[OTLP, (METRICS_PROTOCOL, "http/json")], off(), &["4318"]),
            (
                &[
                    OTLP,
                    (PROTOCOL, "http/protobuf"),
                    (METRICS_PROTOCOL, "grpc"),
                ],
                off(),
                &["4318"],
            ),
            (
                &[
                    OTLP,
                    (PROTOCOL, "grpc"),
                    (METRICS_PROTOCOL, "http/protobuf"),
                ],
                local(),
                &[],
            ),
            // The address.
            (
                &[OTLP, (ENDPOINT, "agent.example:4318")],
                off(),
                &[ENDPOINT],
            ),
            (&[OTLP, (ENDPOINT, "agent.example")], off(), &[ENDPOINT]),
            (
                &[OTLP, (ENDPOINT, "ftp://agent.example")],
                off(),
                &[ENDPOINT],
            ),
            (&[OTLP, (ENDPOINT, "http://")], off(), &[ENDPOINT]),
            (&[OTLP, (ENDPOINT, "http://a b:4318")], off(), &[ENDPOINT]),
            (
                &[OTLP, (ENDPOINT, "http://user:pw@agent.example:4318/x")],
                on(false, false, "agent.example:4318"),
                &["OTEL_EXPORTER_OTLP_HEADERS"],
            ),
            (
                &[OTLP, (ENDPOINT, "http://user@agent.example:4318")],
                on(false, false, "agent.example:4318"),
                &["OTEL_EXPORTER_OTLP_HEADERS"],
            ),
            (
                &[OTLP, (ENDPOINT, "https://agent.example")],
                on(false, false, "agent.example:443"),
                &[],
            ),
            (
                &[OTLP, (ENDPOINT, "http://[::1]:4318")],
                on(false, false, "[::1]:4318"),
                &[],
            ),
            (
                &[
                    OTLP,
                    (ENDPOINT, "http://all.example:4318"),
                    (
                        "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
                        "http://metrics.example:4318/v1/metrics",
                    ),
                ],
                on(false, false, "metrics.example:4318"),
                &[],
            ),
            // The two options.
            (
                &[OTLP, (DOMAINS, "true"), (USAGE, "true")],
                on(true, true, "localhost:4318"),
                &[],
            ),
            (&[OTLP, (DOMAINS, "false"), (USAGE, "")], local(), &[]),
            (
                &[OTLP, (DOMAINS, "yes"), (USAGE, "true")],
                on(false, true, "localhost:4318"),
                &[DOMAINS],
            ),
            (
                &[OTLP, (DOMAINS, "true"), (USAGE, "1")],
                on(true, false, "localhost:4318"),
                &[USAGE],
            ),
            (&[(USAGE, "true")], off(), &[USAGE]),
            (
                &[("CRYSTALLINE_METRICS", "off"), (USAGE, "true")],
                off(),
                &[USAGE],
            ),
            // What the library ignores without a word.
            (
                &[OTLP, ("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip")],
                local(),
                &["OTEL_EXPORTER_OTLP_COMPRESSION"],
            ),
            (
                &[OTLP, ("OTEL_EXPORTER_OTLP_METRICS_COMPRESSION", "zstd")],
                local(),
                &["OTEL_EXPORTER_OTLP_METRICS_COMPRESSION"],
            ),
            (
                &[OTLP, ("OTEL_EXPORTER_OTLP_COMPRESSION", "none")],
                local(),
                &[],
            ),
            (&[OTLP, (TEMPORALITY, "cumulative")], local(), &[]),
            (&[OTLP, (TEMPORALITY, "Delta")], local(), &[]),
            (&[OTLP, (TEMPORALITY, "lowmemory")], local(), &[]),
            (&[OTLP, (TEMPORALITY, "deltas")], local(), &[TEMPORALITY]),
            // The interval.
            (&[OTLP, (INTERVAL, "500")], local(), &[]),
            (&[OTLP, (INTERVAL, "")], local(), &[]),
            (&[OTLP, (INTERVAL, "0")], local(), &[INTERVAL]),
            (&[OTLP, (INTERVAL, "60s")], local(), &[INTERVAL]),
            (&[OTLP, (INTERVAL, "-1")], local(), &[INTERVAL]),
            // The time limit.
            (&[OTLP, (TIMEOUT, "2000")], local(), &[]),
            (&[OTLP, (TIMEOUT, "")], local(), &[]),
            (&[OTLP, (TIMEOUT, "0")], local(), &[TIMEOUT]),
            (&[OTLP, (TIMEOUT, "10s")], local(), &[TIMEOUT]),
            (&[OTLP, (METRICS_TIMEOUT, "0")], local(), &[METRICS_TIMEOUT]),
            (
                &[OTLP, (TIMEOUT, "0"), (METRICS_TIMEOUT, "2000")],
                local(),
                &[],
            ),
            (
                &[OTLP, (TIMEOUT, "2000"), (METRICS_TIMEOUT, "ten")],
                local(),
                &[METRICS_TIMEOUT],
            ),
        ];
        let wrong: Vec<String> = cases
            .into_iter()
            .filter_map(|(vars, decision, words)| {
                let (decided, warnings) = decide(env(vars));
                let right = decided == decision
                    && warnings.len() == words.len()
                    && warnings.iter().zip(words).all(|(w, word)| w.contains(word));
                (!right).then(|| format!("{vars:?}: {decided:?} {warnings:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");

        for name in [ENDPOINT, "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"] {
            let (decided, warnings) = decide(env(&[(name, "http://agent.example:4318")]));
            let Decision::Off { reason: Some(why) } = decided else {
                panic!("{name}: {decided:?}");
            };
            assert!(why.contains("CRYSTALLINE_METRICS=otlp"), "{why}");
            assert!(warnings.is_empty(), "{warnings:?}");
        }
    }

    /// The addresses are what the library makes of the same variables, only
    /// without the user and the password.
    #[test]
    fn the_address_is_the_librarys_without_user_and_password() {
        const ALL: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
        const METRICS: &str = "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT";
        // The environment, the address, what is shown, user or password.
        let cases: Vec<(Env<'_>, &str, &str, bool)> = vec![
            (
                &[],
                "http://localhost:4318/v1/metrics",
                "localhost:4318",
                false,
            ),
            (
                &[(ALL, ""), (METRICS, "")],
                "http://localhost:4318/v1/metrics",
                "localhost:4318",
                false,
            ),
            (
                &[(ALL, "http://a.example:4318")],
                "http://a.example:4318/v1/metrics",
                "a.example:4318",
                false,
            ),
            (
                &[(ALL, "http://a.example:4318/")],
                "http://a.example:4318/v1/metrics",
                "a.example:4318",
                false,
            ),
            (
                &[(ALL, "https://a.example/x")],
                "https://a.example/x/v1/metrics",
                "a.example:443",
                false,
            ),
            (
                &[(ALL, "https://a.example/x/")],
                "https://a.example/x/v1/metrics",
                "a.example:443",
                false,
            ),
            // The library adds the path after a query too.
            (
                &[(ALL, "http://a.example:4318/x?k=v")],
                "http://a.example:4318/x?k=v/v1/metrics",
                "a.example:4318",
                false,
            ),
            // The metrics address is used as it is.
            (
                &[(METRICS, "http://a.example:4318/x/?k=v")],
                "http://a.example:4318/x/?k=v",
                "a.example:4318",
                false,
            ),
            (
                &[(METRICS, "http://a.example:4318")],
                "http://a.example:4318/",
                "a.example:4318",
                false,
            ),
            (
                &[
                    (ALL, "http://a.example:4318"),
                    (METRICS, "http://b.example/m"),
                ],
                "http://b.example/m",
                "b.example:80",
                false,
            ),
            (
                &[(ALL, "http://user@a.example:4318")],
                "http://a.example:4318/v1/metrics",
                "a.example:4318",
                true,
            ),
            (
                &[(ALL, "http://user:p%40w@a.example:4318/x%40y")],
                "http://a.example:4318/x%40y/v1/metrics",
                "a.example:4318",
                true,
            ),
            (
                &[(METRICS, "https://user:pw@a.example/m")],
                "https://a.example/m",
                "a.example:443",
                true,
            ),
            (
                &[(ALL, "http://[::1]:4318")],
                "http://[::1]:4318/v1/metrics",
                "[::1]:4318",
                false,
            ),
            (
                &[(ALL, "http://user:pw@[::1]:4318/")],
                "http://[::1]:4318/v1/metrics",
                "[::1]:4318",
                true,
            ),
        ];
        // A password with a `/`, a `?` or a `#` in it looks like this.
        for refused in [
            "http://kb-agent:12/34@a.example:4318",
            "http://kb-agent:12?34@a.example:4318",
            "http://kb-agent:12#34@a.example:4318",
            "http://a.example:4318/x@y",
            "http://user:pw@a.example:4318/x?k=a@b",
        ] {
            for name in [ALL, METRICS] {
                let vars = [(name, refused)];
                assert_eq!(address(env(&vars)), (name, None), "{refused}");
                let vars = [("CRYSTALLINE_METRICS", "otlp"), (name, refused)];
                let (decision, warnings) = decide(env(&vars));
                assert_eq!(decision, off());
                assert_eq!(
                    warnings,
                    [format!(
                        "{name} is not an http or https address, or it has an @ after the host. Metrics stay off."
                    )]
                );
            }
        }
        for (vars, uri, shown, signs_in) in cases {
            let expected = Address {
                uri: uri.to_string(),
                shown: shown.to_string(),
                signs_in,
            };
            assert_eq!(address(env(vars)).1, Some(expected), "{vars:?}");
        }
    }

    const STAND_IN: &str = "CRYSTALLINE_TEST_METRICS_STAND_IN";

    #[test]
    #[ignore = "a stand-in process for a test, started by that test"]
    fn sending_stand_in() {
        if std::env::var_os(STAND_IN).is_none() {
            return;
        }
        let everything = tracing_subscriber::EnvFilter::new("trace");
        crate::logging::init_subscriber(std::io::stderr, Some(false), everything);
        let handle = start("instance-1").expect("metrics are on");
        let provider = PROVIDER.get().unwrap();
        provider
            .meter("test")
            .u64_counter("test")
            .build()
            .add(1, &[]);
        // Twice, so a connection goes back to the pool and is taken again.
        provider.force_flush().unwrap();
        provider.force_flush().unwrap();
        assert!(handle.finish(Duration::from_secs(5)));
    }

    /// Takes every request on every connection and answers 200.
    fn take_requests(listener: std::net::TcpListener) -> mpsc::Receiver<String> {
        use std::io::{BufRead, BufReader, Read};
        let (taken, requests) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let taken = taken.clone();
                std::thread::spawn(move || -> std::io::Result<()> {
                    let mut stream = BufReader::new(stream?);
                    loop {
                        let mut head = String::new();
                        while !head.ends_with("\r\n\r\n") {
                            if stream.read_line(&mut head)? == 0 {
                                return Ok(());
                            }
                        }
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length: "))
                            .map_or(0, |length| length.parse().unwrap());
                        stream.read_exact(&mut vec![0; length])?;
                        let _ = taken.send(head);
                        let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";
                        stream.get_mut().write_all(answer)?;
                    }
                });
            }
        });
        requests
    }

    /// The HTTP client logs the address it connects to at DEBUG and TRACE,
    /// so the address it gets must not hold a secret. A process of its own,
    /// because the lines come from other threads and the library reads the
    /// real environment.
    #[test]
    fn no_log_level_shows_the_user_and_the_password() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let receiver = listener.local_addr().unwrap();
        let requests = take_requests(listener);
        let mut stand_in = std::process::Command::new(std::env::current_exe().unwrap());
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy().into_owned();
            if name.starts_with("OTEL_") || name.starts_with(METRICS_VAR) {
                stand_in.env_remove(name);
            }
        }
        let out = stand_in
            .args([
                "metrics::tests::sending_stand_in",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(STAND_IN, "1")
            .env(METRICS_VAR, "otlp")
            .env(
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                format!("http://kb-agent:hunter2@{receiver}/tenant-7"),
            )
            .env("OTEL_EXPORTER_OTLP_HEADERS", "x-key=open-sesame")
            .env("NO_PROXY", "*")
            .env_remove(crate::logging::LOG_FORMAT_VAR)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{log}");

        let request = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            request.starts_with("POST /tenant-7/v1/metrics "),
            "{request}"
        );
        assert!(request.contains("x-key: open-sesame"), "{request}");

        assert!(log.contains("metrics on"), "{log}");
        assert!(log.contains("hyper_util"), "the client's own lines: {log}");
        let leaks: Vec<&str> = log
            .lines()
            .filter(|line| {
                ["kb-agent", "hunter2", "tenant-7", "open-sesame"]
                    .iter()
                    .any(|secret| line.contains(secret))
            })
            .collect();
        assert!(leaks.is_empty(), "{leaks:#?}");
    }

    #[test]
    fn a_time_limit_that_cannot_be_used_is_replaced_by_the_default() {
        const ALL: &str = "OTEL_EXPORTER_OTLP_TIMEOUT";
        const METRICS: &str = "OTEL_EXPORTER_OTLP_METRICS_TIMEOUT";
        let ten = Duration::from_secs(10);
        let cases: [(Env<'_>, Option<(&str, Duration)>); 7] = [
            (&[], None),
            (&[(ALL, "2000")], None),
            (&[(ALL, "0")], Some((ALL, ten))),
            (&[(ALL, "10s")], Some((ALL, ten))),
            (&[(METRICS, "0"), (ALL, "2000")], Some((METRICS, ten))),
            (&[(METRICS, "2000"), (ALL, "0")], None),
            (&[(METRICS, ""), (ALL, "0")], Some((ALL, ten))),
        ];
        for (vars, replaced) in cases {
            assert_eq!(replaced_timeout(env(vars)), replaced, "{vars:?}");
        }
    }

    #[test]
    fn an_interval_that_cannot_be_used_is_replaced_by_the_default() {
        const NAME: &str = "OTEL_METRIC_EXPORT_INTERVAL";
        for good in ["", "1", "500"] {
            assert_eq!(replaced_interval(env(&[(NAME, good)])), None, "{good}");
        }
        assert_eq!(replaced_interval(env(&[])), None);
        for bad in ["0", "00", "60s", "-1", "1.5", " 500"] {
            assert_eq!(
                replaced_interval(env(&[(NAME, bad)])),
                Some(Duration::from_secs(60)),
                "{bad}"
            );
        }
    }

    #[test]
    fn service_name_is_ours_only_when_nobody_names_one() {
        const NAME: &str = "OTEL_SERVICE_NAME";
        const ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";
        let ours: [Env<'_>; 4] = [
            &[],
            &[(NAME, ""), (ATTRIBUTES, "")],
            &[(ATTRIBUTES, "team=kb,service.namespace=tools")],
            &[(ATTRIBUTES, "note=service.name")],
        ];
        for vars in ours {
            assert_eq!(service_name(env(vars)), Some("crystalline"), "{vars:?}");
        }
        let theirs: [Env<'_>; 3] = [
            &[(NAME, "kb")],
            &[(ATTRIBUTES, "service.name=kb")],
            &[(ATTRIBUTES, "team=x, service.name = kb")],
        ];
        for vars in theirs {
            assert_eq!(service_name(env(vars)), None, "{vars:?}");
        }
    }

    #[test]
    fn the_resource_names_the_service_its_version_and_its_instance_and_no_host() {
        let named = |service_name| -> Vec<(String, String)> {
            attributes("instance-1", service_name)
                .into_iter()
                .map(|tag| (tag.key.to_string(), tag.value.to_string()))
                .collect()
        };
        let pair = |name: &str, value: &str| (name.to_string(), value.to_string());
        let version = pair("service.version", env!("CARGO_PKG_VERSION"));
        let instance = pair("service.instance.id", "instance-1");
        assert_eq!(named(None), [version.clone(), instance.clone()]);
        assert_eq!(
            named(Some("crystalline")),
            [version, instance, pair("service.name", "crystalline")]
        );
    }

    /// Everything the scoped subscriber wrote on this thread.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl Write for Written {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn lines(work: impl FnOnce()) -> Vec<String> {
        let written = Written::default();
        let sink = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || sink.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, work);
        let text = String::from_utf8(written.0.lock().unwrap().clone()).unwrap();
        text.lines().map(str::to_string).collect()
    }

    /// An exporter that fails with a text of its own, or takes its time.
    #[derive(Default)]
    struct Fake {
        fails: Arc<Mutex<Option<String>>>,
        takes: Duration,
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Fake {
        fn called(&self, what: &'static str) {
            self.calls.lock().unwrap().push(what);
        }
    }

    impl PushMetricExporter for Fake {
        async fn export(&self, _metrics: &ResourceMetrics) -> OTelSdkResult {
            self.called("export");
            std::thread::sleep(self.takes);
            match &*self.fails.lock().unwrap() {
                Some(text) => Err(OTelSdkError::InternalFailure(text.clone())),
                None => Ok(()),
            }
        }
        fn force_flush(&self) -> OTelSdkResult {
            self.called("force_flush");
            Ok(())
        }
        fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
            self.called("shutdown");
            Ok(())
        }
        fn temporality(&self) -> Temporality {
            Temporality::Delta
        }
    }

    fn send(exporter: &impl PushMetricExporter) -> OTelSdkResult {
        futures::executor::block_on(exporter.export(&ResourceMetrics::default()))
    }

    thread_local! {
        static NOW: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    }

    fn fake_now() -> Instant {
        NOW.get().expect("the test sets the time")
    }

    #[test]
    fn a_broken_receiver_is_told_once_in_ten_minutes_and_its_recovery_once() {
        let start = Instant::now();
        let at = |minutes: u64| NOW.set(Some(start + Duration::from_secs(minutes * 60)));
        let fake = Fake::default();
        let fails = fake.fails.clone();
        let mut told = ToldExporter::new(fake, "agent.example:4318");
        told.clock = fake_now;

        *fails.lock().unwrap() = Some("down".to_string());
        at(0);
        let first = lines(|| assert!(send(&told).is_err()));
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(first[0].contains("WARN"), "{first:?}");
        assert!(first[0].contains("agent.example:4318"), "{first:?}");

        let quiet = lines(|| {
            for minute in 1..=8 {
                at(minute);
                assert!(send(&told).is_err());
            }
        });
        assert!(quiet.is_empty(), "{quiet:?}");

        at(10);
        let again = lines(|| assert!(send(&told).is_err()));
        assert_eq!(again.len(), 1, "{again:?}");
        assert!(again[0].contains("suppressed=8"), "{again:?}");

        *fails.lock().unwrap() = None;
        let recovered = lines(|| {
            for _ in 0..3 {
                send(&told).unwrap();
            }
        });
        assert_eq!(recovered.len(), 1, "{recovered:?}");
        assert!(recovered[0].contains("INFO"), "{recovered:?}");

        // A receiver that comes and goes does not get around the limit.
        let flapping = lines(|| {
            for _ in 0..3 {
                *fails.lock().unwrap() = Some("down".to_string());
                let _ = send(&told);
                *fails.lock().unwrap() = None;
                let _ = send(&told);
            }
        });
        assert!(flapping.is_empty(), "{flapping:?}");
    }

    #[test]
    fn a_receiver_that_works_is_not_mentioned() {
        let told = ToldExporter::new(Fake::default(), "agent.example:4318");
        assert!(lines(|| send(&told).unwrap()).is_empty());
    }

    #[test]
    fn the_wrapper_passes_the_temporality_on() {
        let told = ToldExporter::new(Fake::default(), "agent.example:4318");
        assert_eq!(told.temporality(), Temporality::Delta);
        send(&told).unwrap();
        told.force_flush().unwrap();
        told.shutdown().unwrap();
        assert_eq!(
            *told.inner.calls.lock().unwrap(),
            ["export", "force_flush", "shutdown"]
        );
    }

    #[test]
    fn no_line_holds_the_address_path_user_or_headers() {
        const SECRETS: [&str; 5] = ["ada", "hunter2", "/tenant-7", "tenant-7", "api-key"];
        let address = "http://ada:hunter2@agent.example:4318/tenant-7";
        let headers = ("OTEL_EXPORTER_OTLP_HEADERS", "api-key=hunter2");
        let otlp = ("CRYSTALLINE_METRICS", "otlp");
        let environments: [Env<'_>; 7] = [
            &[
                otlp,
                headers,
                ("OTEL_EXPORTER_OTLP_ENDPOINT", address),
                ("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip"),
            ],
            &[headers, ("OTEL_EXPORTER_OTLP_ENDPOINT", address)],
            // The address in a wrong place, or one that does not parse.
            &[("CRYSTALLINE_METRICS", address), headers],
            &[
                otlp,
                headers,
                (
                    "OTEL_EXPORTER_OTLP_ENDPOINT",
                    "ada:hunter2@agent.example/tenant-7",
                ),
            ],
            &[
                otlp,
                headers,
                (
                    "OTEL_EXPORTER_OTLP_ENDPOINT",
                    "ftp://ada:hunter2@agent.example/tenant-7",
                ),
            ],
            &[otlp, headers, ("OTEL_EXPORTER_OTLP_PROTOCOL", address)],
            &[
                otlp,
                headers,
                ("CRYSTALLINE_METRICS_DOMAINS", address),
                ("CRYSTALLINE_METRICS_USAGE", address),
                ("OTEL_EXPORTER_OTLP_COMPRESSION", address),
                ("OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE", address),
            ],
        ];
        for vars in environments {
            let written = lines(|| {
                let (decision, warnings) = decide(env(vars));
                log_decision(&decision, &warnings);
                if let Decision::On(settings) = &decision {
                    let fake = Fake::default();
                    let fails = fake.fails.clone();
                    *fails.lock().unwrap() = Some(format!("cannot reach {address}, api-key"));
                    let told = ToldExporter::new(fake, &settings.endpoint_shown);
                    let _ = send(&told);
                    *fails.lock().unwrap() = None;
                    let _ = send(&told);
                }
            });
            assert!(!written.is_empty(), "{vars:?} says something");
            for line in &written {
                for secret in SECRETS {
                    assert!(!line.contains(secret), "{secret} in {line}");
                }
            }
        }
    }

    #[test]
    fn the_start_is_one_line_and_silent_when_nobody_asked() {
        let said = |vars: Env<'_>| {
            lines(|| {
                let (decision, warnings) = decide(env(vars));
                log_decision(&decision, &warnings);
            })
        };
        assert!(said(&[]).is_empty());
        assert!(said(&[("CRYSTALLINE_METRICS", "off")]).is_empty());

        let on = said(&[
            ("CRYSTALLINE_METRICS", "otlp"),
            ("CRYSTALLINE_METRICS_DOMAINS", "true"),
        ]);
        assert_eq!(on.len(), 1, "{on:?}");
        for part in [
            "INFO",
            "metrics on",
            "endpoint=localhost:4318",
            "domains=true",
            "usage=false",
        ] {
            assert!(on[0].contains(part), "{part}: {on:?}");
        }

        let inherited = said(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "http://agent.example:4318")]);
        assert_eq!(inherited.len(), 1, "{inherited:?}");
        assert!(inherited[0].contains("INFO"), "{inherited:?}");
        assert!(inherited[0].contains("metrics off"), "{inherited:?}");
        assert!(inherited[0].contains("reason="), "{inherited:?}");

        let wrong = said(&[("CRYSTALLINE_METRICS", "datadog")]);
        assert_eq!(wrong.len(), 1, "{wrong:?}");
        assert!(wrong[0].contains("WARN"), "{wrong:?}");
    }

    /// A handle that sends to `fake` and has one number to send.
    fn sending_to(fake: Fake) -> Handle {
        let provider = provider_for(fake, Resource::builder_empty().build(), None);
        provider
            .meter("test")
            .u64_counter("test")
            .build()
            .add(1, &[]);
        let Decision::On(settings) = on(false, true, "agent.example:4318") else {
            unreachable!()
        };
        Handle { settings, provider }
    }

    #[test]
    fn a_replaced_interval_reaches_the_sending_thread() {
        let fake = Fake::default();
        let calls = fake.calls.clone();
        let interval = Some(Duration::from_millis(10));
        let provider = provider_for(fake, Resource::builder_empty().build(), interval);
        provider
            .meter("test")
            .u64_counter("test")
            .build()
            .add(1, &[]);
        let start = Instant::now();
        while calls.lock().unwrap().is_empty() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "nothing sent after 5 s with an interval of 10 ms"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn finish_sends_the_last_numbers() {
        let fake = Fake::default();
        let calls = fake.calls.clone();
        let handle = sending_to(fake);
        assert!(handle.settings().usage);
        assert!(handle.finish(Duration::from_secs(5)));
        assert_eq!(*calls.lock().unwrap(), ["export", "shutdown"]);
    }

    #[test]
    fn finish_with_a_receiver_that_refuses_still_ends_in_time() {
        let fake = Fake::default();
        *fake.fails.lock().unwrap() = Some("down".to_string());
        assert!(sending_to(fake).finish(Duration::from_secs(5)));
    }

    #[test]
    fn finish_waits_no_longer_than_it_may() {
        let handle = sending_to(Fake {
            takes: Duration::from_secs(4),
            ..Fake::default()
        });
        let start = Instant::now();
        assert!(!handle.finish(Duration::from_millis(100)));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    /// The daemon starts and stops metrics from async code, where a blocking
    /// HTTP client must not be made or dropped.
    #[tokio::test]
    async fn the_real_exporter_can_be_made_and_dropped_inside_a_runtime() {
        let exporter = MetricExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint("http://127.0.0.1:9/v1/metrics")
            .build()
            .expect("the exporter");
        drop(exporter);
    }
}
