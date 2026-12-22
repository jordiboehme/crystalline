//! What the engram writes of one tool call put down, as checksums.
//!
//! A headless run's lease notes the paths its runner wrote
//! ([`crate::engine::Engine::note_written_in`]), and beside each path the
//! checksum of the bytes the write itself put there. The checksum is taken
//! from the text at the write and never read back from the file, so an edit
//! a person makes between the write and the note is not taken for the run's.
//!
//! A task-local, as [`crate::read_limit`] is: a write verb is reached through
//! several layers of signatures. A write that lands on another task (a
//! co-editing room's save) or in a place that does not say so has no checksum,
//! and a file without one counts as a person's.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;

tokio::task_local! {
    static LANDED: Mutex<HashMap<(String, String), String>>;
}

/// Run `work`, one tool call, remembering what its engram writes put down.
///
/// Not an `async fn`, and `work` is boxed, so the caller's future holds a
/// pointer instead of the whole call (see [`crate::manager_write::admitted`]).
pub fn within<F: Future>(work: F) -> impl Future<Output = F::Output> {
    LANDED.scope(Mutex::default(), Box::pin(work))
}

/// The current call wrote `text` to `path` in `domain`. Outside [`within`]
/// nothing is remembered.
pub(crate) fn landed(domain: &str, path: &str, text: &str) {
    let _ = LANDED.try_with(|landed| {
        landed.lock().unwrap_or_else(|e| e.into_inner()).insert(
            (domain.to_string(), path.to_string()),
            crate::engine::sha256_hex(text.as_bytes()),
        );
    });
}

/// The checksum of what the current call last wrote to `path` in `domain`,
/// `None` when it wrote nothing there that it knows the bytes of.
pub fn checksum_of(domain: &str, path: &str) -> Option<String> {
    LANDED
        .try_with(|landed| {
            landed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(domain.to_string(), path.to_string()))
                .cloned()
        })
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_call_remembers_the_last_text_it_wrote_and_nothing_outside_it() {
        within(async {
            landed("eng", "a.md", "one");
            landed("eng", "a.md", "two");
            assert_eq!(
                checksum_of("eng", "a.md"),
                Some(crate::engine::sha256_hex(b"two"))
            );
            assert_eq!(checksum_of("eng", "b.md"), None);
            assert_eq!(checksum_of("ops", "a.md"), None);
        })
        .await;
        landed("eng", "a.md", "three");
        assert_eq!(checksum_of("eng", "a.md"), None);
        within(async { assert_eq!(checksum_of("eng", "a.md"), None) }).await;
    }
}
