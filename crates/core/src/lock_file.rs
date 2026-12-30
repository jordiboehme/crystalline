//! The lock on a file that several processes share.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

/// How often [`lock_file`] tries the lock while it waits.
const LOCK_POLL: Duration = Duration::from_millis(10);

/// Takes the lock on the file at `path`, which is created when missing and
/// never truncated; its folder must exist. Tries once, then every 10 ms until
/// `wait` has passed; `Ok(None)` when another handle still holds it then.
///
/// The lock belongs to the returned open file, so it goes when that drops or
/// its process dies. A second call in the same process waits like any other.
pub(crate) fn lock_file(path: &Path, wait: Duration) -> io::Result<Option<File>> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    let deadline = Instant::now() + wait;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        std::thread::sleep(LOCK_POLL.min(deadline - now));
    }
}
