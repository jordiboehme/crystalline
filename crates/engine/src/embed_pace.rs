//! How fast the background embedding pass may call its provider.
//!
//! Two parts. The breaker pauses the pass while the provider is down: a batch
//! that fails as [`EmbedErrorKind::Unavailable`] or [`EmbedErrorKind::Refused`]
//! ends the walk at once, and the next pass may start only after a pause that
//! grows with every failed probe. The rate cap spreads the catch-up after an
//! outage (and a first full index) over time, so the backlog does not take
//! the quota the search queries need.
//!
//! The decisions here take the time as an argument and never sleep, so they
//! are tested without a runtime. The engine owns the waiting.
//!
//! Both are kept per instance. On several pods that share one database each
//! instance embeds the domains it hosts, so the provider sees up to
//! `embeddings.background_requests_per_minute` calls a minute from every pod.

use std::time::{Duration, Instant};

use crystalline_core::config::EmbeddingsConfig;
use crystalline_core::time::Stamp;
use crystalline_index::EmbedErrorKind;

/// The pause after the first failed batch.
pub(crate) const FIRST_PAUSE: Duration = Duration::from_secs(30);

/// The longest pause: every failed probe doubles the pause up to this.
pub(crate) const MAX_PAUSE: Duration = Duration::from_secs(10 * 60);

/// The pause after a refused batch, from the first one on: a refusal needs an
/// operator, so probing it every 30 seconds only adds noise.
pub(crate) const REFUSED_PAUSE: Duration = Duration::from_secs(10 * 60);

/// The shortest time between two `embedding still paused` warnings.
pub(crate) const STILL_PAUSED_EVERY: Duration = Duration::from_secs(60 * 60);

/// The background calls a minute a `bedrock` provider makes when the config
/// sets no `embeddings.background_requests_per_minute`.
pub(crate) const BEDROCK_REQUESTS_PER_MINUTE: u32 = 30;

/// A pass that started with more chunks than this waiting logs one INFO line
/// when it has drained them.
pub(crate) const CAUGHT_UP_BACKLOG: usize = 10_000;

/// The background calls a minute `cfg` allows: its
/// `background_requests_per_minute`, else 30 for `bedrock`, else no cap.
pub(crate) fn background_requests_per_minute(cfg: Option<&EmbeddingsConfig>) -> Option<u32> {
    let cfg = cfg?;
    match cfg.background_requests_per_minute {
        Some(n) => Some(n.max(1)),
        None if cfg.provider.trim() == "bedrock" => Some(BEDROCK_REQUESTS_PER_MINUTE),
        None => None,
    }
}

/// A token bucket of `per_minute` tokens a minute that holds at most
/// `per_minute / 6` (at least one), kept as the time the next token is due.
///
/// Whole nanoseconds throughout, and the spacing is rounded up, so no 60
/// second window after the first burst ever holds more than `per_minute`
/// calls.
#[derive(Debug, Clone)]
pub(crate) struct RateCap {
    per_minute: u32,
    /// The time between two tokens.
    spacing: Duration,
    /// How far ahead of now the next due time may run: the burst less one.
    slack: Duration,
    /// When the bucket would be empty if every token were taken now. `None`
    /// until the first call, which finds the bucket full.
    due: Option<Instant>,
}

impl RateCap {
    pub(crate) fn new(per_minute: u32) -> RateCap {
        let per_minute = per_minute.max(1);
        let minute = Duration::from_secs(60).as_nanos();
        let spacing = Duration::from_nanos(minute.div_ceil(u128::from(per_minute)) as u64);
        RateCap {
            per_minute,
            spacing,
            slack: spacing * (Self::burst(per_minute) - 1),
            due: None,
        }
    }

    /// The tokens a full bucket holds.
    pub(crate) fn burst(per_minute: u32) -> u32 {
        (per_minute / 6).max(1)
    }

    pub(crate) fn per_minute(&self) -> u32 {
        self.per_minute
    }

    /// Take a token at `now`, or say how long to wait for one.
    pub(crate) fn take(&mut self, now: Instant) -> Result<(), Duration> {
        let due = self.due.map_or(now, |d| d.max(now));
        let ahead = due - now;
        if ahead > self.slack {
            return Err(ahead - self.slack);
        }
        self.due = Some(due + self.spacing);
        Ok(())
    }
}

/// What a failed batch did to the breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tripped {
    /// The breaker was closed and is open now: log `embedding paused`.
    Opened { retry_in: Duration },
    /// A probe failed: the pause is longer now. `still_paused` is set at most
    /// once an hour, with the time the breaker has been open and the failed
    /// batches so far, for the `embedding still paused` line.
    ProbeFailed {
        retry_in: Duration,
        still_paused: Option<(Duration, u32)>,
    },
}

#[derive(Debug, Clone, Copy)]
struct Open {
    kind: EmbedErrorKind,
    since: Instant,
    failures: u32,
    until: Instant,
    warned: Instant,
}

/// The breaker: closed while batches succeed, open for a pause after a batch
/// failed as unavailable or refused.
#[derive(Debug, Clone, Default)]
pub(crate) struct Breaker {
    open: Option<Open>,
}

impl Breaker {
    /// The pause for the `failures`-th failure in a row of `kind`.
    fn pause_for(kind: EmbedErrorKind, failures: u32) -> Duration {
        if kind == EmbedErrorKind::Refused {
            return REFUSED_PAUSE;
        }
        let doublings = failures.saturating_sub(1).min(16);
        (FIRST_PAUSE * (1u32 << doublings)).min(MAX_PAUSE)
    }

    /// `Some((left, kind))` while a pass may not start, `None` when it may:
    /// the breaker is closed, or its pause is over and the next pass probes.
    pub(crate) fn paused(&self, now: Instant) -> Option<(Duration, EmbedErrorKind)> {
        let open = self.open?;
        (now < open.until).then(|| (open.until - now, open.kind))
    }

    /// The kind of the failure that opened the breaker, while it is open:
    /// from the first failed batch until a batch succeeds.
    pub(crate) fn open_kind(&self) -> Option<EmbedErrorKind> {
        self.open.map(|o| o.kind)
    }

    /// Record a batch that failed as `kind` (unavailable or refused).
    pub(crate) fn fail(&mut self, kind: EmbedErrorKind, now: Instant) -> Tripped {
        match &mut self.open {
            None => {
                let retry_in = Self::pause_for(kind, 1);
                self.open = Some(Open {
                    kind,
                    since: now,
                    failures: 1,
                    until: now + retry_in,
                    warned: now,
                });
                Tripped::Opened { retry_in }
            }
            Some(open) => {
                open.failures += 1;
                open.kind = kind;
                let retry_in = Self::pause_for(kind, open.failures);
                open.until = now + retry_in;
                let still_paused =
                    (now.duration_since(open.warned) >= STILL_PAUSED_EVERY).then(|| {
                        open.warned = now;
                        (now.duration_since(open.since), open.failures)
                    });
                Tripped::ProbeFailed {
                    retry_in,
                    still_paused,
                }
            }
        }
    }

    /// Record a batch that succeeded. Answers how long the breaker was open
    /// when this closed it, `None` when it was closed already.
    pub(crate) fn succeed(&mut self, now: Instant) -> Option<Duration> {
        self.open.take().map(|o| now.duration_since(o.since))
    }
}

/// The engine's pacing state: the breaker, the rate cap and the wall time the
/// breaker opened (for the log and `status`).
#[derive(Debug, Default)]
pub(crate) struct Pace {
    pub(crate) breaker: Breaker,
    cap: Option<RateCap>,
    pub(crate) opened_at: Option<Stamp>,
    /// The wall time the current pause ends, set by every failure.
    pub(crate) until: Option<Stamp>,
}

impl Pace {
    /// Take a token for one background call at `now` under a cap of
    /// `per_minute` (`None`: no cap), or say how long to wait. A changed cap
    /// starts a fresh bucket.
    pub(crate) fn take(&mut self, per_minute: Option<u32>, now: Instant) -> Result<(), Duration> {
        let Some(per_minute) = per_minute else {
            self.cap = None;
            return Ok(());
        };
        if self.cap.as_ref().map(RateCap::per_minute) != Some(per_minute) {
            self.cap = Some(RateCap::new(per_minute));
        }
        self.cap.as_mut().map_or(Ok(()), |cap| cap.take(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(provider: &str, per_minute: Option<u32>) -> EmbeddingsConfig {
        EmbeddingsConfig {
            provider: provider.to_string(),
            model: "m".to_string(),
            endpoint: None,
            api_key_env: None,
            region: None,
            dimensions: None,
            background_requests_per_minute: per_minute,
            acceleration: Default::default(),
        }
    }

    #[test]
    fn bedrock_defaults_to_thirty_and_the_key_wins() {
        assert_eq!(
            background_requests_per_minute(Some(&cfg("bedrock", None))),
            Some(30)
        );
        assert_eq!(
            background_requests_per_minute(Some(&cfg(" bedrock ", None))),
            Some(30)
        );
        assert_eq!(
            background_requests_per_minute(Some(&cfg("bedrock", Some(120)))),
            Some(120),
            "the key wins"
        );
        assert_eq!(
            background_requests_per_minute(Some(&cfg("openai-compatible", None))),
            None,
            "no cap for the other providers"
        );
        assert_eq!(
            background_requests_per_minute(Some(&cfg("local", Some(12)))),
            Some(12)
        );
        assert_eq!(background_requests_per_minute(None), None);
    }

    #[test]
    fn the_burst_is_a_sixth_of_the_rate_and_at_least_one() {
        assert_eq!(RateCap::burst(30), 5);
        assert_eq!(RateCap::burst(600), 100);
        assert_eq!(RateCap::burst(5), 1);
        assert_eq!(RateCap::burst(1), 1);

        let start = Instant::now();
        let mut cap = RateCap::new(30);
        for i in 0..5 {
            assert_eq!(cap.take(start), Ok(()), "token {i} of the burst");
        }
        assert_eq!(cap.take(start), Err(Duration::from_secs(2)));
        assert_eq!(cap.take(start + Duration::from_secs(2)), Ok(()));
    }

    /// Drive `calls` calls through a cap of `per_minute`, each waiting for its
    /// token, and answer the times they went out.
    fn drain(per_minute: u32, calls: usize) -> Vec<Instant> {
        let start = Instant::now();
        let mut now = start;
        let mut cap = RateCap::new(per_minute);
        let mut sent = Vec::with_capacity(calls);
        while sent.len() < calls {
            match cap.take(now) {
                Ok(()) => sent.push(now),
                Err(wait) => now += wait,
            }
        }
        sent
    }

    #[test]
    fn no_minute_after_the_burst_holds_more_calls_than_the_rate() {
        for per_minute in [1, 7, 30, 31, 600] {
            let burst = RateCap::burst(per_minute) as usize;
            let sent = drain(per_minute, burst + 3 * per_minute as usize);
            let rate = per_minute as usize;
            for i in burst..sent.len().saturating_sub(rate) {
                assert!(
                    sent[i + rate] - sent[i] >= Duration::from_secs(60),
                    "{per_minute}/min: calls {i} and {} are less than a minute apart",
                    i + rate
                );
            }
        }
    }

    #[test]
    fn pauses_double_from_thirty_seconds_to_ten_minutes() {
        let start = Instant::now();
        let mut breaker = Breaker::default();
        assert_eq!(breaker.paused(start), None);

        let t = start;
        assert_eq!(
            breaker.fail(EmbedErrorKind::Unavailable, t),
            Tripped::Opened {
                retry_in: Duration::from_secs(30)
            }
        );
        assert_eq!(
            breaker.paused(t + Duration::from_secs(29)),
            Some((Duration::from_secs(1), EmbedErrorKind::Unavailable))
        );
        assert_eq!(breaker.paused(t + Duration::from_secs(30)), None, "probe");

        let mut now = t;
        let mut pauses = Vec::new();
        for _ in 0..6 {
            now += Duration::from_secs(700);
            match breaker.fail(EmbedErrorKind::Unavailable, now) {
                Tripped::ProbeFailed { retry_in, .. } => pauses.push(retry_in.as_secs()),
                other => panic!("a probe failure, not {other:?}"),
            }
        }
        assert_eq!(pauses, [60, 120, 240, 480, 600, 600]);

        now += Duration::from_secs(600);
        assert_eq!(breaker.paused(now), None);
        assert_eq!(breaker.succeed(now), Some(now - start));
        assert_eq!(breaker.succeed(now), None, "closed already");

        // A new outage starts at 30 seconds again.
        assert_eq!(
            breaker.fail(EmbedErrorKind::Unavailable, now),
            Tripped::Opened {
                retry_in: Duration::from_secs(30)
            }
        );
    }

    #[test]
    fn a_refused_batch_pauses_ten_minutes_from_the_start() {
        let start = Instant::now();
        let mut breaker = Breaker::default();
        assert_eq!(
            breaker.fail(EmbedErrorKind::Refused, start),
            Tripped::Opened {
                retry_in: Duration::from_secs(600)
            }
        );
        let later = start + Duration::from_secs(600);
        assert!(matches!(
            breaker.fail(EmbedErrorKind::Refused, later),
            Tripped::ProbeFailed { retry_in, .. } if retry_in == Duration::from_secs(600)
        ));
    }

    #[test]
    fn still_paused_is_said_at_most_once_an_hour() {
        let start = Instant::now();
        let mut breaker = Breaker::default();
        breaker.fail(EmbedErrorKind::Unavailable, start);
        let mut said = Vec::new();
        // A probe every ten minutes for three hours.
        for step in 1..=18u64 {
            let now = start + Duration::from_secs(600 * step);
            if let Tripped::ProbeFailed {
                still_paused: Some((since, failures)),
                ..
            } = breaker.fail(EmbedErrorKind::Unavailable, now)
            {
                said.push((since.as_secs(), failures));
            }
        }
        assert_eq!(said, [(3600, 7), (7200, 13), (10800, 19)]);
    }

    #[test]
    fn a_changed_cap_starts_a_fresh_bucket_and_no_cap_never_waits() {
        let now = Instant::now();
        let mut pace = Pace::default();
        for _ in 0..100 {
            assert_eq!(pace.take(None, now), Ok(()));
        }
        assert_eq!(pace.take(Some(6), now), Ok(()));
        assert!(pace.take(Some(6), now).is_err(), "a burst of one");
        assert_eq!(pace.take(Some(12), now), Ok(()), "a new cap, a new bucket");
    }
}
