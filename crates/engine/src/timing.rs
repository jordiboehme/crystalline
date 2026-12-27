//! How long the periodic jobs, the GitHub access lookups and the automation
//! status calls take, logged under one target, `crystalline_engine::timing`,
//! so an operator turns all of them on with one `RUST_LOG` directive.
//!
//! Every pass is a DEBUG line with its elapsed time; one that takes
//! [`SLOW`] or more is an INFO line instead, so it shows under the default
//! filter.
//!
//! The elapsed time of a job pass is measured too, as `crystalline.job.duration`.
//! `Measured` does that alone, for a job with log lines of its own.

use std::time::Duration;

use crystalline_core::metrics;
use tokio::time::Instant;

/// From how long a pass is logged at INFO rather than DEBUG.
pub const SLOW: Duration = Duration::from_secs(10);

/// Logs how long something took since `$started` (a [`tokio::time::Instant`])
/// under the target `crystalline_engine::timing`, with the given fields and
/// message: DEBUG, or INFO at [`SLOW`] or more. The elapsed time is the field
/// `elapsed`.
#[macro_export]
macro_rules! log_elapsed {
    ($started:expr, $($rest:tt)+) => {{
        let elapsed = $started.elapsed();
        if elapsed >= $crate::timing::SLOW {
            ::tracing::info!(target: "crystalline_engine::timing", ?elapsed, $($rest)+);
        } else {
            ::tracing::debug!(target: "crystalline_engine::timing", ?elapsed, $($rest)+);
        }
    }};
}

/// One run of a job, measured when it is dropped, so a run that ends early
/// is measured too. It writes no log line.
pub(crate) struct Measured {
    job: &'static str,
    domain: Option<String>,
    started: Instant,
}

impl Measured {
    /// A run of `job` that started at `started`, over `domain` when it was
    /// about exactly one.
    pub(crate) fn new(job: &'static str, domain: Option<String>, started: Instant) -> Self {
        Self {
            job,
            domain,
            started,
        }
    }
}

impl Drop for Measured {
    fn drop(&mut self) {
        measure(self.job, self.domain.as_deref(), self.started);
    }
}

/// Hand a run that ends now to the metrics. The clock is read only for them.
fn measure(job: &'static str, domain: Option<&str>, started: Instant) {
    if metrics::on() {
        metrics::job(job, domain, started.elapsed());
    }
}

/// One pass of a periodic job, logged with its elapsed time and measured when
/// it is dropped, so a pass that ends early (a `continue`, a `break`, an error)
/// is logged too.
pub struct Pass {
    job: &'static str,
    domain: Option<String>,
    started: Instant,
}

impl Pass {
    /// A pass of `job` starting now.
    pub fn start(job: &'static str) -> Self {
        Self {
            job,
            domain: None,
            started: Instant::now(),
        }
    }

    /// A pass of `job` over the domain `domain` starting now.
    pub fn of(job: &'static str, domain: &str) -> Self {
        Self {
            job,
            domain: Some(domain.to_string()),
            started: Instant::now(),
        }
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        let job = self.job;
        match &self.domain {
            Some(domain) => crate::log_elapsed!(self.started, job, ?domain, "job pass finished"),
            None => crate::log_elapsed!(self.started, job, "job pass finished"),
        }
        measure(job, self.domain.as_deref(), self.started);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failure_watch::tests::capture;

    /// A pass under ten seconds is a DEBUG line; one of ten seconds or more
    /// shows under the default filter.
    #[tokio::test(start_paused = true)]
    async fn a_pass_shows_at_info_only_from_ten_seconds() {
        let (lines, _guard) = capture();
        {
            let _pass = Pass::start("quick job");
            tokio::time::advance(Duration::from_secs(9)).await;
        }
        let quick = lines.take();
        assert_eq!(quick.len(), 1, "{quick:?}");
        assert!(quick[0].contains("DEBUG"), "{quick:?}");

        {
            let _pass = Pass::start("slow job");
            tokio::time::advance(Duration::from_secs(10)).await;
        }
        let slow = lines.take();
        assert_eq!(slow.len(), 1, "{slow:?}");
        assert!(slow[0].contains("INFO"), "{slow:?}");
        assert!(slow[0].contains("job pass finished"), "{slow:?}");
    }

    /// Each pass gives one point when it ends, also one that leaves its loop
    /// early or fails.
    #[tokio::test(start_paused = true)]
    async fn a_pass_is_measured_once_also_when_it_ends_early() {
        let recording = metrics::testing::record_all(metrics::Options { domains: true });

        async fn fails() -> Result<(), ()> {
            let _pass = Pass::of("origin poll", "team");
            tokio::time::advance(Duration::from_secs(3)).await;
            Err(())
        }
        assert!(fails().await.is_err());
        for round in 0..2 {
            let _pass = Pass::start("embed tick");
            tokio::time::advance(Duration::from_secs(2)).await;
            if round == 0 {
                continue;
            }
            break;
        }

        let seen: Vec<(f64, Vec<(&'static str, String)>)> = recording
            .points("crystalline.job.duration")
            .into_iter()
            .map(|point| (point.value, point.tags))
            .collect();
        let job = |name: &str| ("job", name.to_string());
        let tick = vec![job("embed tick")];
        assert_eq!(
            seen,
            [
                (
                    3.0,
                    vec![job("origin poll"), ("domain", "team".to_string())]
                ),
                (2.0, tick.clone()),
                (2.0, tick),
            ]
        );
    }

    /// The values of the `job` tag, read from the places that measure one. The
    /// name stands there as a literal, right after the bracket.
    #[test]
    fn the_jobs_have_exactly_these_names() {
        fn sources(dir: &std::path::Path, found: &mut std::collections::BTreeSet<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    let code = source
                        .split("#[cfg(test)]\nmod ")
                        .next()
                        .unwrap_or_default();
                    for call in ["Pass::start(", "Pass::of(", "Measured::new("] {
                        for after in code.split(call).skip(1) {
                            // A name from anywhere else is one this list
                            // would miss.
                            let name = after
                                .strip_prefix('"')
                                .and_then(|text| text.split_once('"'))
                                .map(|(name, _)| name);
                            let Some(name) = name else {
                                let line = after.lines().next().unwrap_or_default();
                                panic!(
                                    "{}: the job in `{call}{line}` is no literal on that line",
                                    path.display()
                                );
                            };
                            found.insert(name.to_string());
                        }
                    }
                }
            }
        }
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut found = std::collections::BTreeSet::new();
        sources(&crates.join("engine/src"), &mut found);
        sources(&crates.join("service/src"), &mut found);
        assert_eq!(
            found.iter().map(String::as_str).collect::<Vec<_>>(),
            [
                "embed pass",
                "embed tick",
                "evolve sweep",
                "evolve tick",
                "origin poll",
                "reflect count tick",
            ]
        );
    }
}
