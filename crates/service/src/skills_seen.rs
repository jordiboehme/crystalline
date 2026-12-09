//! Record that the harness asked for `skills/list`.
//!
//! That request is the evidence the session hook decides skill delivery from
//! (see [`crystalline_core::harness::skill_delivery`]): a harness that asks
//! for the list can read skills over MCP, so its skill files can go. The
//! `crystalline mcp` process its harness spawned records it, in the
//! harness's user row of the install receipt
//! (`skills_list_seen_at`, [`crystalline_core::record_skills_list_seen`]).
//!
//! **Why the bridge and not the daemon.** The daemon serves every harness on
//! the machine and does not know which one sent a request; the bridge knows
//! its own harness from the `--harness` argument of its registration. It also
//! inherits the harness's environment, so it reads the same state directory
//! the harness's session hook reads. On the relay path the bridge sees the
//! request on its way to the daemon; on the embedded path the server calls
//! the recorder itself. HTTP sessions have no bridge and record nothing.
//!
//! Best-effort and never in the way: [`SkillsListRecorder::note`] returns at
//! once and writes on a thread of its own, at most once a minute per
//! process.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crystalline_core::HarnessKind;

/// How long a successful record keeps this process from trying again.
const RECORD_EVERY: Duration = Duration::from_secs(60);

/// A stored value younger than this counts as fresh, like the core's own
/// throttle, so this process stops trying for a minute.
const FRESH_SECONDS: i64 = 60;

/// Records one harness's `skills/list` requests in the install receipt.
pub struct SkillsListRecorder {
    kind: HarnessKind,
    receipt: PathBuf,
    state: Mutex<State>,
    /// How many record threads were started, for the tests.
    #[cfg(test)]
    started: std::sync::atomic::AtomicUsize,
    /// How many records were tried, for the tests.
    #[cfg(test)]
    attempts: std::sync::atomic::AtomicUsize,
}

/// What the recorder knows about its own records, behind one lock so a
/// request never slips between a record's end and its flag.
#[derive(Default)]
struct State {
    /// When this process last wrote the record, found it fresh, or was
    /// refused a write (the write fence inside an app package).
    last: Option<Instant>,
    /// A record runs on its thread now.
    in_flight: bool,
    /// A request came while a record ran: if that record skips, it is tried
    /// once more.
    retry_due: bool,
}

/// Clears `in_flight` when a record thread ends without doing so itself,
/// which only a panic does, so the recorder is never stuck.
struct Running<'a> {
    recorder: &'a SkillsListRecorder,
    armed: bool,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.recorder.state().in_flight = false;
        }
    }
}

impl SkillsListRecorder {
    /// A recorder for `kind`'s user row in the receipt at `receipt`.
    pub fn new(kind: HarnessKind, receipt: PathBuf) -> Arc<Self> {
        Arc::new(SkillsListRecorder {
            kind,
            receipt,
            state: Mutex::new(State::default()),
            #[cfg(test)]
            started: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            attempts: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Note one `skills/list` request. Returns at once. When this process
    /// has not recorded one in the last minute and no record is running, it
    /// records this one on a thread of its own. A request that comes while a
    /// record runs is kept: if that record skips (a busy lock, no row for
    /// the harness), the thread tries once more for it. A skipped record is
    /// also tried again at the next request.
    pub fn note(self: &Arc<Self>) {
        {
            let mut state = self.state();
            if state.last.is_some_and(|at| at.elapsed() < RECORD_EVERY) {
                return;
            }
            if state.in_flight {
                state.retry_due = true;
                return;
            }
            state.in_flight = true;
            state.retry_due = false;
        }
        #[cfg(test)]
        self.started
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let this = Arc::clone(self);
        // A thread of its own rather than tokio's blocking pool: a task in
        // that pool would keep the process alive at the runtime's drop, and
        // the relay calls this from sync code.
        let spawned = std::thread::Builder::new()
            .name("skills-list-record".to_string())
            .spawn(move || this.run());
        if let Err(e) = spawned {
            tracing::debug!("could not start the skills/list record: {e}");
            self.state().in_flight = false;
        }
    }

    /// The record thread: record, and once more while a request came during
    /// a record that skipped.
    fn run(&self) {
        let mut running = Running {
            recorder: self,
            armed: true,
        };
        loop {
            let done = self.record();
            let mut state = self.state();
            if done {
                state.last = Some(Instant::now());
            }
            if done || !state.retry_due {
                state.in_flight = false;
                running.armed = false;
                return;
            }
            // The next try is for the request that came during this one.
            state.retry_due = false;
        }
    }

    /// Try one record. `true` when it counts as done for this minute.
    fn record(&self) -> bool {
        #[cfg(test)]
        self.attempts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let now = crystalline_core::time::now();
        match crystalline_core::record_skills_list_seen(&self.receipt, self.kind, now) {
            Ok(true) => true,
            Ok(false) => self.stored_is_fresh(now),
            Err(e) => {
                // The write fence inside an app package, or a receipt this
                // process cannot write: no retry this minute.
                tracing::debug!(
                    harness = self.kind.id(),
                    "skills/list not recorded in the install receipt: {e}"
                );
                true
            }
        }
    }

    /// Whether the receipt already holds a value under a minute old.
    fn stored_is_fresh(&self, now: crystalline_core::time::Stamp) -> bool {
        crystalline_core::provision::delivery_row(&self.receipt, self.kind)
            .and_then(|(_, evidence)| evidence.skills_list_seen_at)
            .is_some_and(|seen| now.since(seen).num_seconds() < FRESH_SECONDS)
    }

    /// Wait until no record thread runs, for the tests.
    #[cfg(test)]
    pub(crate) fn wait_idle(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.state().in_flight {
            assert!(Instant::now() < deadline, "the record thread never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// How many records were tried, for the tests.
    #[cfg(test)]
    pub(crate) fn attempts(&self) -> usize {
        self.attempts.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many record threads were started, for the tests.
    #[cfg(test)]
    pub(crate) fn started(&self) -> usize {
        self.started.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::Path;

    /// A receipt with a user row for each harness id, `extra` spliced into
    /// every row as raw JSON (`""` for none).
    pub(crate) fn write_receipt(path: &Path, harnesses: &[&str], extra: &str) {
        let rows: Vec<String> = harnesses
            .iter()
            .map(|h| {
                format!(
                    r#"{{"harness": "{h}", "scope": "user", "version": "0.38.0", "parts": {{"mcp": true, "hooks": true, "skills": true}}, "skills": []{extra}}}"#
                )
            })
            .collect();
        std::fs::write(
            path,
            format!(r#"{{"format": 1, "installs": [{}]}}"#, rows.join(",")),
        )
        .unwrap();
    }

    /// The stored `skills_list_seen_at` of `harness`'s row.
    pub(crate) fn seen_at(path: &Path, harness: &str) -> Option<String> {
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        value["installs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["harness"] == harness)?
            .get("skills_list_seen_at")?
            .as_str()
            .map(str::to_string)
    }

    #[test]
    fn one_write_a_minute_per_process() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        write_receipt(&path, &["claude-code"], "");
        let recorder = SkillsListRecorder::new(HarnessKind::ClaudeCode, path.clone());

        recorder.note();
        recorder.note();
        recorder.note();
        recorder.wait_idle();
        assert_eq!(recorder.started(), 1, "three requests in a row, one write");
        assert!(seen_at(&path, "claude-code").is_some());

        // The receipt loses the value (a reinstall): only this process's own
        // minute keeps it from writing again.
        write_receipt(&path, &["claude-code"], "");
        recorder.note();
        recorder.wait_idle();
        assert_eq!(recorder.started(), 1);
        assert_eq!(seen_at(&path, "claude-code"), None);
    }

    #[test]
    fn a_skipped_record_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        write_receipt(&path, &["codex"], "");
        let recorder = SkillsListRecorder::new(HarnessKind::ClaudeCode, path.clone());

        recorder.note();
        recorder.wait_idle();
        assert_eq!(seen_at(&path, "codex"), None, "another harness's row");

        write_receipt(&path, &["codex", "claude-code"], "");
        recorder.note();
        recorder.wait_idle();
        assert_eq!(
            recorder.started(),
            2,
            "no row was no record, so it tries again"
        );
        assert!(seen_at(&path, "claude-code").is_some());
        assert_eq!(seen_at(&path, "codex"), None);
    }

    #[test]
    fn a_request_during_a_skipped_record_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        write_receipt(&path, &["claude-code"], "");
        let recorder = SkillsListRecorder::new(HarnessKind::ClaudeCode, path.clone());

        // A session hook holds the lock: the first record waits its 200 ms
        // and skips.
        let held = crystalline_core::lock_install_receipt(&path, Duration::ZERO)
            .unwrap()
            .expect("the lock is free");
        recorder.note();
        recorder.note();
        let deadline = Instant::now() + Duration::from_secs(5);
        while recorder.attempts() < 2 {
            assert!(
                Instant::now() < deadline,
                "the request that came during the skipped record was never tried"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(held);
        recorder.wait_idle();
        assert_eq!(recorder.started(), 1, "the retry runs on the same thread");
        // The retry usually takes the freed lock. On a loaded machine it can
        // time out first; then nothing marked the minute done, so the next
        // request records. Either way the stamp lands.
        if seen_at(&path, "claude-code").is_none() {
            recorder.note();
            recorder.wait_idle();
        }
        assert!(seen_at(&path, "claude-code").is_some());
    }

    #[test]
    fn a_fresh_stored_value_counts_as_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        let now = crystalline_core::time::now();
        let stored = crystalline_core::time::serde::stamp_json(now);
        write_receipt(
            &path,
            &["claude-code"],
            &format!(r#", "skills_list_seen_at": {stored}"#),
        );
        let recorder = SkillsListRecorder::new(HarnessKind::ClaudeCode, path.clone());

        recorder.note();
        recorder.wait_idle();
        write_receipt(&path, &["claude-code"], "");
        recorder.note();
        recorder.wait_idle();
        assert_eq!(
            recorder.started(),
            1,
            "another bridge wrote it a moment ago: this one waits its minute"
        );
    }
}
