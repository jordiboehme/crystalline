//! Asking a program for its version without waiting for it forever.

use std::ffi::OsStr;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a program gets to answer `--version`.
pub(crate) const VERSION_PROBE_LIMIT: Duration = Duration::from_secs(5);

/// The most of the answer that is kept.
const KEPT: usize = 4096;

/// The first line `program --version` prints. `None` when the program cannot
/// be started, fails or has not answered after `limit`; it is then stopped.
/// The output is read while the program runs, so one that prints a lot
/// cannot block on a full pipe, and one whose own children keep the pipe
/// open after it ended is not waited for.
pub(crate) fn version_line(program: impl AsRef<OsStr>, limit: Duration) -> Option<String> {
    let deadline = Instant::now() + limit;
    let mut child = crystalline_core::thread_env::strip_from(&mut Command::new(program))
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (answer, first_line) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let mut answer = Some(answer);
        let mut chunk = [0u8; KEPT];
        loop {
            let read = stdout.read(&mut chunk).unwrap_or(0);
            // Only the start is kept, the rest is drained.
            if text.len() < KEPT {
                text.extend_from_slice(&chunk[..read]);
            }
            if (read == 0 || text.contains(&b'\n') || text.len() >= KEPT)
                && let Some(answer) = answer.take()
            {
                let text = String::from_utf8_lossy(&text);
                let _ = answer.send(text.lines().next().map(str::to_string));
            }
            if read == 0 {
                break;
            }
        }
    });
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break false,
        }
    };
    if !ok {
        return None;
    }
    first_line
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
        .flatten()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    fn script(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("tool");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn the_first_line_is_the_answer_of_a_program_that_succeeds() {
        let tmp = tempfile::tempdir().unwrap();
        for (body, line) in [
            ("echo 'tool 1.2.3'; echo more", Some("tool 1.2.3")),
            ("printf 1.2.3", Some("1.2.3")),
            ("exit 0", None),
            ("echo 1.2.3; exit 1", None),
        ] {
            let tool = script(tmp.path(), body);
            assert_eq!(
                version_line(&tool, Duration::from_secs(30)).as_deref(),
                line,
                "{body}"
            );
        }
        assert_eq!(
            version_line(tmp.path().join("none"), Duration::from_secs(30)),
            None
        );
    }

    #[test]
    fn a_child_that_keeps_the_pipe_open_is_not_waited_for() {
        let tmp = tempfile::tempdir().unwrap();
        let tool = script(tmp.path(), "sleep 20 &\necho 1.2.3");
        let started = Instant::now();
        assert_eq!(
            version_line(&tool, Duration::from_secs(15)).as_deref(),
            Some("1.2.3")
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
