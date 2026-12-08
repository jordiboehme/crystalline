//! A warning that is logged once per process, not once per request.
//!
//! The skills a caller is served are read again on every skills request and
//! every announcement, so a broken skill folder or a skills root that leaves
//! its domain would otherwise fill the log with the same line. The first
//! time a message is seen it is logged at `warn`, every later time at
//! `debug`. A message that changes (a different file, a different reason)
//! is a new message and is warned about again.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

static SEEN: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// Log `message` at `warn` the first time this process sees it, at `debug`
/// after that.
pub fn warn_once(message: &str) {
    let first = SEEN
        .lock()
        .map(|mut seen| seen.insert(message.to_string()))
        .unwrap_or(true);
    if first {
        tracing::warn!("{message}");
    } else {
        tracing::debug!("{message}");
    }
}
