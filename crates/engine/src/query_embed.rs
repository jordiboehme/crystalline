//! What a search does when its query cannot be embedded.
//!
//! The provider may be down or throttled past its retries. A search then
//! answers in text mode instead of failing, and the failure is logged here.
//! A busy provider fails every search, so the warning is rate limited: one
//! `warn` a minute that counts the lines it skipped, `debug` in between.

use std::error::Error as _;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crystalline_index::IndexError;

/// The shortest time between two warnings.
const WARN_EVERY: Duration = Duration::from_secs(60);

/// Marks "no warning has been logged yet".
const NEVER: u64 = u64::MAX;

/// An atomic timestamp and a counter: whether this failure may warn now.
pub(crate) struct WarnLimiter {
    last_ms: AtomicU64,
    suppressed: AtomicU64,
}

impl WarnLimiter {
    pub(crate) const fn new() -> Self {
        Self {
            last_ms: AtomicU64::new(NEVER),
            suppressed: AtomicU64::new(0),
        }
    }

    /// `Some(skipped)` when this failure should warn (and `skipped` lines were
    /// held back since the last warning), `None` when it should stay at debug.
    /// `now_ms` is a monotonic clock in milliseconds.
    pub(crate) fn admit(&self, now_ms: u64) -> Option<u64> {
        let last = self.last_ms.load(Ordering::Relaxed);
        let due = last == NEVER || now_ms.saturating_sub(last) >= WARN_EVERY.as_millis() as u64;
        if due
            && self
                .last_ms
                .compare_exchange(last, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            return Some(self.suppressed.swap(0, Ordering::Relaxed));
        }
        self.suppressed.fetch_add(1, Ordering::Relaxed);
        None
    }
}

static LIMITER: WarnLimiter = WarnLimiter::new();
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// The error and its source chain on one line.
fn cause_chain(err: &IndexError) -> String {
    let mut chain = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        chain.push_str(": ");
        chain.push_str(&cause.to_string());
        source = cause.source();
    }
    chain
}

/// Log a failed query embedding: `warn` at most once a minute, `debug` between.
pub(crate) fn log_failure(err: &IndexError, what: &str) {
    let now_ms = START.elapsed().as_millis() as u64;
    let cause = cause_chain(err);
    match LIMITER.admit(now_ms) {
        Some(suppressed) => {
            tracing::warn!(suppressed, cause = %cause, "{what}: the query could not be embedded");
        }
        None => tracing::debug!(cause = %cause, "{what}: the query could not be embedded"),
    }
}

/// A short reason for a person: the message without the error's type prefix and
/// without its closing full stop.
pub(crate) fn reason(err: &IndexError) -> String {
    let message = match err {
        IndexError::Remote(m) | IndexError::Embedding(m) => m.clone(),
        other => other.to_string(),
    };
    message.trim().trim_end_matches('.').to_string()
}

/// The notice a text-mode fallback carries.
pub(crate) fn notice(err: &IndexError) -> String {
    format!(
        "Semantic search is not available right now ({}), so this is a text search.",
        reason(err)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_failure_warns_and_the_next_ones_wait_a_minute() {
        let limiter = WarnLimiter::new();
        assert_eq!(limiter.admit(5), Some(0));
        assert_eq!(limiter.admit(1_000), None);
        assert_eq!(limiter.admit(59_000), None);
        assert_eq!(limiter.admit(65_000), Some(2), "it counts what it skipped");
        assert_eq!(limiter.admit(66_000), None);
    }

    #[test]
    fn the_notice_names_the_reason_without_a_full_stop() {
        let err = IndexError::Remote("Bedrock is busy (throttled).".into());
        assert_eq!(
            notice(&err),
            "Semantic search is not available right now (Bedrock is busy (throttled)), so this is a text search."
        );
    }
}
