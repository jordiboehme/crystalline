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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
    /// When this process last wrote the record, found it fresh, or was
    /// refused a write (the write fence inside an app package).
    last: Mutex<Option<Instant>>,
    /// A record runs on its thread now; another request waits for it.
    in_flight: AtomicBool,
    /// How many record threads were started, for the tests.
    #[cfg(test)]
    started: std::sync::atomic::AtomicUsize,
}

impl SkillsListRecorder {
    /// A recorder for `kind`'s user row in the receipt at `receipt`.
    pub fn new(kind: HarnessKind, receipt: PathBuf) -> Arc<Self> {
        Arc::new(SkillsListRecorder {
            kind,
            receipt,
            last: Mutex::new(None),
            in_flight: AtomicBool::new(false),
            #[cfg(test)]
            started: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// Note one `skills/list` request. Returns at once. When this process
    /// has not recorded one in the last minute and no record is running, it
    /// records this one on a thread of its own. A skipped record (a busy
    /// lock, no row for the harness) is tried again at the next request.
    pub fn note(self: &Arc<Self>) {
        {
            let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|at| at.elapsed() < RECORD_EVERY) {
                return;
            }
            if self.in_flight.swap(true, Ordering::AcqRel) {
                return;
            }
        }
        #[cfg(test)]
        self.started.fetch_add(1, Ordering::Relaxed);
        let this = Arc::clone(self);
        // A thread of its own rather than tokio's blocking pool: a task in
        // that pool would keep the process alive at the runtime's drop, and
        // the relay calls this from sync code.
        let spawned = std::thread::Builder::new()
            .name("skills-list-record".to_string())
            .spawn(move || this.record());
        if let Err(e) = spawned {
            tracing::debug!("could not start the skills/list record: {e}");
            self.in_flight.store(false, Ordering::Release);
        }
    }

    /// Write the record and remember when it counts as done.
    fn record(&self) {
        let now = crystalline_core::time::now();
        let done = match crystalline_core::record_skills_list_seen(&self.receipt, self.kind, now) {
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
        };
        if done {
            *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
        self.in_flight.store(false, Ordering::Release);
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
        while self.in_flight.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the record thread never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// How many record threads were started, for the tests.
    #[cfg(test)]
    pub(crate) fn started(&self) -> usize {
        self.started.load(Ordering::Relaxed)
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
