//! Says in the log when the server itself was late.
//!
//! A statement is timed from the outside: while no worker thread is free, or
//! the machine gives the process no CPU, its answer waits too, and the database
//! layer logs it as slow although the database was not. A small task sleeps
//! [`STEP`] again and again and looks at how late it woke. Late by [`LATE`] or
//! more is one warning, so an operator can set the two lines side by side.

use std::time::{Duration, Instant};

use crystalline_core::metrics;
use tokio::sync::watch;

use crate::daemon::wait_true;

/// How long the task sleeps between two looks.
const STEP: Duration = Duration::from_millis(100);

/// A wake-up this late is worth a line.
const LATE: Duration = Duration::from_millis(500);

/// At most one line in this time.
const QUIET: Duration = Duration::from_secs(10);

/// A gap longer than this is a machine that slept, not a late server, and is
/// neither written nor counted. The task's clock is the monotonic one of
/// `std::time::Instant`: `CLOCK_UPTIME_RAW` on macOS and `CLOCK_MONOTONIC` on
/// Linux, and neither counts the time a machine is suspended, so a laptop
/// lid does not show here. The limit is for a clock that does count it
/// (Windows) and for a virtual machine that was paused.
const ASLEEP: Duration = Duration::from_secs(60);

/// Whether a wake-up this late says the machine slept (see [`ASLEEP`]).
fn asleep(late: Duration) -> bool {
    late > ASLEEP
}

/// What one line says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Line {
    /// How late this wake-up was.
    late: Duration,
    /// How many late wake-ups got no line since the last one.
    left_out: u64,
    /// The longest of those, zero when there were none.
    longest: Duration,
}

/// Decides which late wake-ups are written.
#[derive(Debug, Default)]
struct Lateness {
    last_line: Option<Instant>,
    left_out: u64,
    longest: Duration,
}

impl Lateness {
    /// The line for a wake-up at `now` that was `late`, if it gets one.
    fn woke(&mut self, now: Instant, late: Duration) -> Option<Line> {
        if late < LATE || asleep(late) {
            return None;
        }
        if self
            .last_line
            .is_some_and(|last| now.saturating_duration_since(last) < QUIET)
        {
            self.left_out += 1;
            self.longest = self.longest.max(late);
            return None;
        }
        self.last_line = Some(now);
        Some(Line {
            late,
            left_out: std::mem::take(&mut self.left_out),
            longest: std::mem::take(&mut self.longest),
        })
    }
}

/// Watch for late wake-ups until `shutdown`, writing a warning for them.
pub(crate) async fn run_server_lag(shutdown: watch::Receiver<bool>) {
    let workers = tokio::runtime::Handle::current().metrics().num_workers();
    watch_lateness(shutdown, |line| log_line(&line, workers)).await;
}

/// The loop of [`run_server_lag`], with the lines handed to `report`.
async fn watch_lateness(mut shutdown: watch::Receiver<bool>, mut report: impl FnMut(Line)) {
    let mut seen = Lateness::default();
    loop {
        // Each sleep starts from now, so a late wake-up is not followed by a
        // burst of looks that make up for the ones it missed.
        let due = tokio::time::Instant::now() + STEP;
        tokio::select! {
            _ = wait_true(&mut shutdown) => break,
            _ = tokio::time::sleep_until(due) => {}
        }
        let now = tokio::time::Instant::now();
        let late = now.saturating_duration_since(due);
        if !asleep(late) {
            metrics::lateness(late);
        }
        if let Some(line) = seen.woke(now.into_std(), late) {
            report(line);
        }
    }
}

/// The warning for one late wake-up. `left_out` and `longest_ms` are there
/// only when lines were left out.
fn log_line(line: &Line, workers: usize) {
    let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let left_out = (line.left_out > 0).then_some(line.left_out);
    let longest_ms = (line.left_out > 0).then(|| millis(line.longest));
    tracing::warn!(
        late_ms = millis(line.late),
        workers,
        left_out,
        longest_ms,
        "the server was late: for a while it had no free worker or got no CPU, so statements logged as slow at this moment may have waited for the server and not for the database"
    );
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn line(late: u32, left_out: u64, longest: u32) -> Option<Line> {
        Some(Line {
            late: MS * late,
            left_out,
            longest: MS * longest,
        })
    }

    #[test]
    fn late_by_less_than_the_threshold_is_not_written() {
        let mut seen = Lateness::default();
        let now = Instant::now();
        assert_eq!(seen.woke(now, MS * 499), None);
        assert_eq!(seen.woke(now, MS * 500), line(500, 0, 0));
    }

    #[test]
    fn lines_inside_the_quiet_time_are_counted_and_the_next_one_says_so() {
        let mut seen = Lateness::default();
        let start = Instant::now();
        assert_eq!(seen.woke(start, MS * 600), line(600, 0, 0));
        assert_eq!(seen.woke(start + MS * 1_000, MS * 900), None);
        assert_eq!(seen.woke(start + MS * 2_000, MS * 700), None);
        assert_eq!(seen.woke(start + MS * 3_000, MS * 100), None);
        assert_eq!(seen.woke(start + QUIET - MS, MS * 800), None);
        assert_eq!(seen.woke(start + QUIET, MS * 550), line(550, 3, 900));
        // The count starts again, and so does the quiet time.
        assert_eq!(seen.woke(start + QUIET * 2 - MS, MS * 650), None);
        assert_eq!(seen.woke(start + QUIET * 2, MS * 500), line(500, 1, 650));
        assert_eq!(seen.woke(start + QUIET * 3, MS * 500), line(500, 0, 0));
    }

    #[test]
    fn a_gap_over_a_minute_is_a_sleeping_machine_and_is_not_counted() {
        let mut seen = Lateness::default();
        let start = Instant::now();
        assert_eq!(seen.woke(start, ASLEEP + MS), None);
        assert_eq!(seen.woke(start, ASLEEP), line(60_000, 0, 0));
        assert_eq!(seen.woke(start + MS, Duration::from_secs(3_600)), None);
        assert_eq!(seen.woke(start + QUIET, MS * 500), line(500, 0, 0));
    }

    /// The task measures against the moment its sleep should have ended, does
    /// not make up for the looks it missed and ends with the shutdown.
    #[tokio::test(start_paused = true)]
    async fn the_task_measures_from_when_it_should_have_woken() {
        let (shutdown, rx) = watch::channel(false);
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = lines.clone();
        let task = tokio::spawn(watch_lateness(rx, move |line| {
            seen.lock().unwrap().push(line);
        }));
        // Let the task start its first sleep.
        tokio::task::yield_now().await;

        // The clock jumps 700 ms inside a 100 ms sleep.
        tokio::time::advance(MS * 700).await;
        tokio::task::yield_now().await;
        {
            let lines = lines.lock().unwrap();
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert_eq!(lines[0].late.as_millis(), 600);
        }

        // On time from here on: nothing more, and no burst of missed looks.
        for _ in 0..200 {
            tokio::time::advance(STEP).await;
            tokio::task::yield_now().await;
        }
        assert_eq!(lines.lock().unwrap().len(), 1);

        // A second jump, past the quiet time: a loop that made up for missed
        // looks would have counted some of them as left out by now.
        tokio::time::advance(MS * 700).await;
        tokio::task::yield_now().await;
        {
            let lines = lines.lock().unwrap();
            assert_eq!(lines.len(), 2, "{lines:?}");
            assert_eq!(lines[1].late.as_millis(), 600);
            assert_eq!(lines[1].left_out, 0, "{lines:?}");
            assert_eq!(lines[1].longest, Duration::ZERO, "{lines:?}");
        }

        shutdown.send(true).unwrap();
        task.await.unwrap();
    }

    /// Every look is measured, the small ones too. A gap the warning takes
    /// for a sleeping machine is not.
    #[tokio::test(start_paused = true)]
    async fn every_look_is_measured_except_one_over_a_sleep() {
        let recording = metrics::testing::record_all(metrics::Options { domains: false });
        let (shutdown, rx) = watch::channel(false);
        let task = tokio::spawn(watch_lateness(rx, |_| {}));
        tokio::task::yield_now().await;

        for jump in [STEP + MS * 3, STEP + ASLEEP + MS * 1_000, STEP] {
            tokio::time::advance(jump).await;
            tokio::task::yield_now().await;
        }

        let seen: Vec<f64> = recording
            .points("crystalline.server.lateness")
            .iter()
            .map(|point| point.value)
            .collect();
        assert_eq!(seen, [0.003, 0.0]);

        shutdown.send(true).unwrap();
        task.await.unwrap();
    }

    #[test]
    fn the_line_names_the_lateness_and_the_workers() {
        #[derive(Clone, Default)]
        struct Captured(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Captured {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let written = |line: Line| {
            let captured = Captured::default();
            let writer = captured.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish();
            tracing::subscriber::with_default(subscriber, || log_line(&line, 2));
            String::from_utf8(captured.0.lock().unwrap().clone()).unwrap()
        };

        let first = written(line(620, 0, 0).unwrap());
        assert!(first.contains(" WARN "), "{first}");
        assert!(first.contains("the server was late"), "{first}");
        assert!(first.contains("or got no CPU"), "{first}");
        assert!(first.contains("late_ms=620"), "{first}");
        assert!(first.contains("workers=2"), "{first}");
        assert!(!first.contains("left_out"), "{first}");
        assert!(!first.contains("longest_ms"), "{first}");

        let next = written(line(550, 3, 900).unwrap());
        assert!(next.contains("left_out=3"), "{next}");
        assert!(next.contains("longest_ms=900"), "{next}");
    }
}
