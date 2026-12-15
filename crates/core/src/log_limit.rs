//! How often a log line about the same thing may be written.
//!
//! A background job that fails every 30 seconds must not write a warning
//! every 30 seconds, and it must not go quiet either. [`FailureTrack`]
//! decides, per key (a domain, an account, a secret's name), which failure
//! is the first one, which one is the hourly reminder and which ones stay
//! quiet, and it reports the first success after a failure as a recovery.
//!
//! [`OncePer`] is the plainer rule for a line that follows a request rather
//! than a job: a refused request is named once per key (a host, a peer, an
//! account) per window, and the next line that is written says how many
//! were left out since.
//!
//! Plain std code: no logging and no runtime. The caller passes the time
//! and writes the line, so the engine and the GitHub client word their own
//! lines over the same decisions.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::time::Stamp;

/// How long a key keeps failing before it is named again.
pub const REMINDER_EVERY: Duration = Duration::from_secs(60 * 60);

/// How long a key that stopped reporting is kept: a domain or an account
/// removed while it failed is forgotten after this, so the state never
/// grows with keys that are gone.
pub const FORGET_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The most keys one track holds. A new key past it drops the one that
/// reported longest ago.
pub const MAX_KEYS: usize = 1024;

/// What a failure is, for the line it gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The first failure of a run: worth a warning.
    First,
    /// The key has kept failing for another [`REMINDER_EVERY`]: worth a
    /// reminder that says since when and how often.
    StillFailing {
        /// When the run of failures started.
        since: Stamp,
        /// The failures of this run, this one included.
        failures: u64,
    },
    /// A failure inside a run that was named less than an hour ago.
    Quiet {
        /// The failures of this run, this one included.
        failures: u64,
    },
}

/// The end of a run of failures: the first success after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    /// When the run of failures started.
    pub since: Stamp,
    /// The failures of the run.
    pub failures: u64,
}

struct Run {
    since: Stamp,
    failures: u64,
    named_at: Instant,
    last_at: Instant,
}

/// The runs of failures of one job, by key. Only a key that is failing now
/// has an entry: a success removes it.
#[derive(Default)]
pub struct FailureTrack {
    runs: Mutex<HashMap<String, Run>>,
}

impl FailureTrack {
    /// A track with no key failing.
    pub fn new() -> FailureTrack {
        FailureTrack::default()
    }

    /// Records a failure of `key` at `now` (`wall` is the same moment on
    /// the clock, for the `since` of a later line) and says what it is.
    pub fn failed(&self, key: &str, now: Instant, wall: Stamp) -> Failure {
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(run) = runs.get_mut(key) {
            run.failures += 1;
            run.last_at = now;
            if now.saturating_duration_since(run.named_at) >= REMINDER_EVERY {
                run.named_at = now;
                return Failure::StillFailing {
                    since: run.since,
                    failures: run.failures,
                };
            }
            return Failure::Quiet {
                failures: run.failures,
            };
        }
        runs.retain(|_, run| now.saturating_duration_since(run.last_at) < FORGET_AFTER);
        if runs.len() >= MAX_KEYS
            && let Some(oldest) = runs
                .iter()
                .min_by_key(|(_, run)| run.last_at)
                .map(|(key, _)| key.clone())
        {
            runs.remove(&oldest);
        }
        runs.insert(
            key.to_string(),
            Run {
                since: wall,
                failures: 1,
                named_at: now,
                last_at: now,
            },
        );
        Failure::First
    }

    /// Records a success of `key`: the end of its run of failures, if it
    /// had one.
    pub fn succeeded(&self, key: &str) -> Option<Recovered> {
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        runs.remove(key).map(|run| Recovered {
            since: run.since,
            failures: run.failures,
        })
    }

    /// Forgets `key` without a recovery: it is gone, or its job no longer
    /// runs for it here.
    pub fn forget(&self, key: &str) {
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        runs.remove(key);
    }

    /// Keeps only the keys `keep` says are still there.
    pub fn retain(&self, mut keep: impl FnMut(&str) -> bool) {
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        runs.retain(|key, _| keep(key));
    }

    /// Ends the run of every key `ended` picks, as [`FailureTrack::succeeded`]
    /// would one by one, and answers each with its run: for a caller that
    /// learns of many successes at once (a walk that no longer reports a
    /// file).
    pub fn end_where(&self, mut ended: impl FnMut(&str) -> bool) -> Vec<(String, Recovered)> {
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = runs.keys().filter(|key| ended(key)).cloned().collect();
        let mut out: Vec<(String, Recovered)> = keys
            .into_iter()
            .filter_map(|key| {
                runs.remove(&key).map(|run| {
                    (
                        key,
                        Recovered {
                            since: run.since,
                            failures: run.failures,
                        },
                    )
                })
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// How many keys are failing now.
    pub fn failing(&self) -> usize {
        self.runs.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// How long [`OncePer`] keeps a key quiet after it was named, for the
/// refusals that are logged per host, peer or account.
pub const LOG_AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);

struct Named {
    at: Instant,
    suppressed: u64,
}

/// A line per key at most once per window, with a count of the lines left
/// out in between.
///
/// [`OncePer::decide`] answers `Some(suppressed)` when the line for a key
/// may be written now (the first time, or once the window since the last
/// line has passed), where `suppressed` is how many were left out since
/// that last line, and `None` when it stays quiet. At most [`MAX_KEYS`]
/// keys are held: a new key past it drops the keys whose window has passed,
/// then the one named longest ago.
pub struct OncePer {
    every: Duration,
    keys: Mutex<HashMap<String, Named>>,
}

impl OncePer {
    /// A limiter that names a key at most once per `every`.
    pub fn new(every: Duration) -> OncePer {
        OncePer {
            every,
            keys: Mutex::new(HashMap::new()),
        }
    }

    /// Whether the line for `key` may be written at `now`: `Some` with the
    /// lines left out since the last one, or `None`.
    pub fn decide(&self, key: &str, now: Instant) -> Option<u64> {
        let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(named) = keys.get_mut(key) {
            if now.saturating_duration_since(named.at) < self.every {
                named.suppressed += 1;
                return None;
            }
            let suppressed = named.suppressed;
            named.at = now;
            named.suppressed = 0;
            return Some(suppressed);
        }
        if keys.len() >= MAX_KEYS {
            let every = self.every;
            keys.retain(|_, named| now.saturating_duration_since(named.at) < every);
            if keys.len() >= MAX_KEYS
                && let Some(oldest) = keys
                    .iter()
                    .min_by_key(|(_, named)| named.at)
                    .map(|(key, _)| key.clone())
            {
                keys.remove(&oldest);
            }
        }
        keys.insert(
            key.to_string(),
            Named {
                at: now,
                suppressed: 0,
            },
        );
        Some(0)
    }

    /// [`OncePer::decide`] at the current time.
    pub fn decide_now(&self, key: &str) -> Option<u64> {
        self.decide(key, Instant::now())
    }

    /// How many keys are held now.
    pub fn keys(&self) -> usize {
        self.keys.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

impl std::fmt::Debug for OncePer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OncePer")
            .field("every", &self.every)
            .field("keys", &self.keys())
            .finish()
    }
}

impl Default for OncePer {
    fn default() -> OncePer {
        OncePer::new(LOG_AGAIN_AFTER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wall() -> Stamp {
        crate::time::now()
    }

    #[test]
    fn a_run_is_named_first_then_hourly_and_ends_with_its_count() {
        let track = FailureTrack::new();
        let start = Instant::now();
        let since = wall();
        assert_eq!(track.failed("eng", start, since), Failure::First);
        assert_eq!(
            track.failed("eng", start + Duration::from_secs(30), wall()),
            Failure::Quiet { failures: 2 }
        );
        assert_eq!(
            track.failed("eng", start + REMINDER_EVERY, wall()),
            Failure::StillFailing { since, failures: 3 }
        );
        assert_eq!(
            track.failed(
                "eng",
                start + REMINDER_EVERY + Duration::from_secs(30),
                wall()
            ),
            Failure::Quiet { failures: 4 }
        );
        assert_eq!(
            track.succeeded("eng"),
            Some(Recovered { since, failures: 4 })
        );
        assert_eq!(
            track.succeeded("eng"),
            None,
            "a success with no run is quiet"
        );
        assert_eq!(track.failing(), 0);
    }

    #[test]
    fn keys_are_apart() {
        let track = FailureTrack::new();
        let now = Instant::now();
        assert_eq!(track.failed("a", now, wall()), Failure::First);
        assert_eq!(track.failed("b", now, wall()), Failure::First);
        assert!(track.succeeded("a").is_some());
        assert_eq!(
            track.failed("b", now, wall()),
            Failure::Quiet { failures: 2 }
        );
    }

    #[test]
    fn the_state_stays_bounded() {
        let track = FailureTrack::new();
        let start = Instant::now();
        track.failed("gone", start, wall());
        // A key that stopped reporting is forgotten a day later.
        track.failed("new", start + FORGET_AFTER, wall());
        assert_eq!(track.failing(), 1);
        assert_eq!(
            track.failed("gone", start + FORGET_AFTER, wall()),
            Failure::First
        );

        let track = FailureTrack::new();
        for n in 0..MAX_KEYS + 10 {
            track.failed(
                &format!("k{n}"),
                start + Duration::from_secs(n as u64),
                wall(),
            );
        }
        assert_eq!(track.failing(), MAX_KEYS);

        let ended = track.end_where(|key| key == "k1029");
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].0, "k1029");
        assert_eq!(ended[0].1.failures, 1);
        track.retain(|key| key == "k1030");
        assert_eq!(track.failing(), 1);
        track.forget("k1030");
        assert_eq!(track.failing(), 0);
    }
    #[test]
    fn once_per_names_a_key_then_counts_until_the_window_passed() {
        let limit = OncePer::new(LOG_AGAIN_AFTER);
        let start = Instant::now();
        assert_eq!(limit.decide("evil.test", start), Some(0));
        for n in 1..=5 {
            assert_eq!(
                limit.decide("evil.test", start + Duration::from_secs(n)),
                None
            );
        }
        // Another key is named on its own.
        assert_eq!(limit.decide("other.test", start), Some(0));
        assert_eq!(
            limit.decide("evil.test", start + LOG_AGAIN_AFTER),
            Some(5),
            "the line after the window says how many were left out"
        );
        assert_eq!(
            limit.decide(
                "evil.test",
                start + LOG_AGAIN_AFTER + Duration::from_secs(1)
            ),
            None
        );
        assert_eq!(
            limit.decide("evil.test", start + LOG_AGAIN_AFTER * 3),
            Some(1)
        );
    }

    #[test]
    fn once_per_stays_bounded() {
        let limit = OncePer::new(LOG_AGAIN_AFTER);
        let start = Instant::now();
        for n in 0..MAX_KEYS + 10 {
            assert_eq!(
                limit.decide(&format!("k{n}"), start + Duration::from_millis(n as u64)),
                Some(0)
            );
        }
        assert_eq!(limit.keys(), MAX_KEYS);
        // The oldest went first, so it is named again at once.
        assert_eq!(limit.decide("k0", start + Duration::from_secs(5)), Some(0));
        // Once their window passed, a new key clears the old ones.
        limit.decide("late", start + LOG_AGAIN_AFTER * 2);
        assert_eq!(limit.keys(), 1);
    }
}
