//! Background failures that stay visible while they last.
//!
//! A background job (the origin poll, the Reflection backup, the host lock
//! heartbeat, a co-editing save, a sealed secret read, a read of the config
//! file, the folder of a new domain, the record of a team's copy, the saved state of
//! a domain connected to GitHub) that fails for
//! one key writes WARN
//! `<job> failing` the first time, with `job`, `key` and `error`. While it
//! keeps failing it writes WARN `<job> still failing` at most once an hour,
//! with `since` and `failures`, and DEBUG `<job> failing again` in between.
//! The first success after a failure writes INFO `<job> recovered` with
//! `failures` and `since`. A job whose key covers many things that can fail
//! for reasons of their own ([`FailureWatch::failed_for`]) also writes WARN
//! `<job> failing for another reason`, each reason at most once an hour.
//! The decisions are
//! [`crystalline_core::log_limit::FailureTrack`]'s; this type words the
//! lines.

use std::time::Instant;

use crystalline_core::log_limit::{Failure, FailureTrack};
use crystalline_core::time;

use crate::engine::EngineError;

/// The failures of one background job, by key.
pub struct FailureWatch {
    job: &'static str,
    track: FailureTrack,
    /// The reasons named for a key, for [`FailureWatch::failed_for`]. The
    /// keys are [`reason_key`]'s.
    reasons: FailureTrack,
}

/// The key of one reason of `key` in [`FailureWatch::reasons`].
fn reason_key(key: &str, reason: &str) -> String {
    format!("{key}\0{reason}")
}

/// What tells one reason of a failure from another, the same at each try and
/// for each file: an io error's kind and code, else the error's text without
/// the path of an io error in it ([`without_io_path`]) and without its digits,
/// so a counter or a duration in it is no new reason.
fn reason_of(error: &EngineError) -> String {
    match error {
        EngineError::Io { source, .. } => {
            format!("{:?} {:?}", source.kind(), source.raw_os_error())
        }
        other => without_io_path(&job_error(other))
            .chars()
            .filter(|c| !c.is_ascii_digit())
            .collect(),
    }
}

/// `text` without the path in its "io error at <path>: <cause>", the shape an
/// io error of the index arrives in once it is an [`EngineError::Internal`].
/// The cause follows the last ": ", since a file's name can hold one too.
fn without_io_path(text: &str) -> String {
    const MARK: &str = "io error at ";
    match (text.find(MARK), text.rfind(": ")) {
        (Some(at), Some(end)) if end > at => {
            format!("{}{}", &text[..at + MARK.len()], &text[end..])
        }
        _ => text.to_string(),
    }
}

impl FailureWatch {
    /// A watch for `job`, the name its lines start with.
    pub fn new(job: &'static str) -> FailureWatch {
        FailureWatch {
            job,
            track: FailureTrack::new(),
            reasons: FailureTrack::new(),
        }
    }

    /// Records a failure of `key` at `now`, with `error` (the whole cause
    /// chain, see [`crate::request_id::error_chain`]).
    pub fn failed(&self, key: &str, error: &str, now: Instant) {
        let job = self.job;
        match self.track.failed(key, now, time::now()) {
            Failure::First => tracing::warn!(job, key, error, "{job} failing"),
            Failure::StillFailing { since, failures } => tracing::warn!(
                job,
                key,
                error,
                since = %since.rfc3339_secs_z(),
                failures,
                "{job} still failing"
            ),
            Failure::Quiet { failures } => {
                tracing::debug!(job, key, error, failures, "{job} failing again")
            }
        }
    }

    /// [`FailureWatch::failed`] for a key that covers many things (a domain
    /// and its open pages): each reason gets its own WARN, at most once an
    /// hour, where `failed` names only the first one within the hour. In the
    /// "still failing" line `since` and `failures` are those of the reason;
    /// the whole run of the key is in the "recovered" line.
    pub fn failed_for(&self, key: &str, error: &EngineError, now: Instant) {
        let job = self.job;
        let reason = self
            .reasons
            .failed(&reason_key(key, &reason_of(error)), now, time::now());
        let error = job_error(error);
        let run = self.track.failed(key, now, time::now());
        match (reason, run) {
            (_, Failure::First) => tracing::warn!(job, key, error, "{job} failing"),
            (Failure::First, _) => {
                tracing::warn!(job, key, error, "{job} failing for another reason")
            }
            (Failure::StillFailing { since, failures }, _) => tracing::warn!(
                job,
                key,
                error,
                since = %since.rfc3339_secs_z(),
                failures,
                "{job} still failing"
            ),
            (Failure::Quiet { failures }, _) => {
                tracing::debug!(job, key, error, failures, "{job} failing again")
            }
        }
    }

    /// Forgets the reasons named for the keys `gone` picks.
    fn forget_reasons(&self, mut gone: impl FnMut(&str) -> bool) {
        self.reasons
            .retain(|entry| !gone(entry.split('\0').next().unwrap_or(entry)));
    }

    /// Records a success of `key`: INFO when it ends a run of failures.
    pub fn succeeded(&self, key: &str) {
        let job = self.job;
        self.forget_reasons(|k| k == key);
        if let Some(run) = self.track.succeeded(key) {
            tracing::info!(
                job,
                key,
                failures = run.failures,
                since = %run.since.rfc3339_secs_z(),
                "{job} recovered"
            );
        }
    }

    /// Forgets `key` with no line: it is gone, or the job no longer runs
    /// for it here.
    pub fn forget(&self, key: &str) {
        self.track.forget(key);
        self.forget_reasons(|k| k == key);
    }

    /// Keeps only the keys `keep` says are still there, so a domain removed
    /// while it failed leaves no state behind.
    pub fn retain(&self, mut keep: impl FnMut(&str) -> bool) {
        self.track.retain(&mut keep);
        self.forget_reasons(|key| !keep(key));
    }
}

/// The `error` of a job's line: the error with every cause below it and,
/// for a GitHub error answer whose text does not say it, GitHub's status,
/// message and request id. Inside [`answers_logged_quietly`] the answer's
/// own line is at DEBUG, so this line is where an operator finds them.
///
/// [`answers_logged_quietly`]: crystalline_remote::github::answers_logged_quietly
pub fn job_error(error: &EngineError) -> String {
    let mut text = crate::request_id::error_chain(error);
    if let EngineError::Remote(remote) = error
        && let Some(answer) = remote.github_answer()
    {
        text.push_str(&format!(
            " (GitHub answered {}: {}; GitHub request id {})",
            answer.status,
            answer.message,
            answer.request_id.as_deref().unwrap_or("-")
        ));
    }
    text
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// The lines a scoped subscriber wrote, one string per line.
    #[derive(Clone, Default)]
    pub(crate) struct Lines(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Lines {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Lines {
        pub(crate) fn take(&self) -> Vec<String> {
            let mut bytes = self.0.lock().unwrap();
            let text = String::from_utf8(std::mem::take(&mut *bytes)).unwrap();
            text.lines().map(str::to_string).collect()
        }
    }

    /// Installs a subscriber that writes every level as plain text.
    pub(crate) fn capture() -> (Lines, tracing::subscriber::DefaultGuard) {
        let lines = Lines::default();
        let sink = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || sink.clone())
            .finish();
        (lines, tracing::subscriber::set_default(subscriber))
    }

    #[test]
    fn each_reason_of_a_key_warns_once_an_hour() {
        let (lines, _guard) = capture();
        let watch = FailureWatch::new("co-editing save");
        let t0 = Instant::now();
        let at = |minutes: u64| t0 + Duration::from_secs(60 * minutes);
        let denied = |page: &str| EngineError::Io {
            path: page.into(),
            source: std::io::ErrorKind::PermissionDenied.into(),
        };
        let store = |n: u8| EngineError::Internal(format!("the store gave up after {n} s"));
        // As the index answers it, with the page's path in the text.
        let index = |page: &str| {
            EngineError::Internal(format!(
                "io error at /kb/{page}: Is a directory (os error 21)"
            ))
        };
        let level = |line: &str| {
            if line.contains("WARN") {
                "WARN"
            } else {
                "DEBUG"
            }
        };
        for (minute, error, expected, words) in [
            (0, denied("a.md"), "WARN", "failing"),
            (1, denied("b.md"), "DEBUG", "failing again"),
            (30, store(1), "WARN", "failing for another reason"),
            (31, store(2), "DEBUG", "failing again"),
            (59, denied("a.md"), "DEBUG", "failing again"),
            (60, store(3), "DEBUG", "failing again"),
            (61, denied("a.md"), "WARN", "still failing"),
            // `since` and `failures` are those of the reason, not of the key.
            (62, denied("a.md"), "DEBUG", "failures=5"),
            (90, store(4), "WARN", "failures=4"),
            (91, index("a.md"), "WARN", "failing for another reason"),
            (92, index("my notes/b: c.md"), "DEBUG", "failing again"),
        ] {
            watch.failed_for("eng", &error, at(minute));
            let wrote = lines.take();
            assert_eq!(wrote.len(), 1, "{minute}: {wrote:?}");
            assert_eq!(level(&wrote[0]), expected, "{minute}: {wrote:?}");
            assert!(wrote[0].contains(words), "{minute}: {wrote:?}");
        }
        // The end of the run ends its reasons too.
        watch.succeeded("eng");
        assert!(lines.take()[0].contains("co-editing save recovered"));
        watch.failed_for("eng", &denied("a.md"), at(93));
        assert!(lines.take()[0].contains("co-editing save failing"));
        watch.failed_for("eng", &store(1), at(94));
        assert!(lines.take()[0].contains("for another reason"));
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_failure_warns_then_hourly_then_recovery_is_info() {
        let (lines, _guard) = capture();
        let watch = FailureWatch::new("origin poll");
        let now = || tokio::time::Instant::now().into_std();

        watch.failed(
            "eng",
            "GitHub could not be reached: connection refused",
            now(),
        );
        let first = lines.take();
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(first[0].contains("WARN"), "{first:?}");
        assert!(first[0].contains("origin poll failing"), "{first:?}");
        assert!(first[0].contains("job=\"origin poll\""), "{first:?}");
        assert!(first[0].contains("key=\"eng\""), "{first:?}");
        assert!(first[0].contains("connection refused"), "{first:?}");

        // Every 30 s for an hour: DEBUG only.
        for _ in 0..119 {
            tokio::time::advance(Duration::from_secs(30)).await;
            watch.failed(
                "eng",
                "GitHub could not be reached: connection refused",
                now(),
            );
        }
        let quiet = lines.take();
        assert!(quiet.iter().all(|l| l.contains("DEBUG")), "{quiet:?}");
        assert_eq!(quiet.len(), 119);

        tokio::time::advance(Duration::from_secs(30)).await;
        watch.failed(
            "eng",
            "GitHub could not be reached: connection refused",
            now(),
        );
        let reminder = lines.take();
        assert_eq!(reminder.len(), 1, "{reminder:?}");
        assert!(reminder[0].contains("WARN"), "{reminder:?}");
        assert!(
            reminder[0].contains("origin poll still failing"),
            "{reminder:?}"
        );
        assert!(reminder[0].contains("failures=121"), "{reminder:?}");
        assert!(reminder[0].contains("since="), "{reminder:?}");

        watch.succeeded("eng");
        let recovered = lines.take();
        assert_eq!(recovered.len(), 1, "{recovered:?}");
        assert!(recovered[0].contains("INFO"), "{recovered:?}");
        assert!(
            recovered[0].contains("origin poll recovered"),
            "{recovered:?}"
        );
        assert!(recovered[0].contains("failures=121"), "{recovered:?}");
        assert!(recovered[0].contains("since="), "{recovered:?}");

        // A success with no failure before it says nothing.
        watch.succeeded("eng");
        assert!(lines.take().is_empty());
        // And the next failure is a first one again.
        watch.failed("eng", "boom", now());
        assert!(lines.take()[0].contains("origin poll failing"));
    }
}
