//! Whose turn it is with ONNX Runtime.
//!
//! A card does one job after the other, whichever model it is for. A search
//! waits for its embedding, and nobody waits for the contradiction check, so
//! the check looks here between two passes and lets the embedding calls go
//! first.
//!
//! On the CPU a session runs one pass at a time too, and what waits for it is
//! in no order. There a search goes first, before the documents of an index
//! and before the check, which takes the same cores.
//!
//! Only for a while each time: a server that is searched without a break must
//! still finish its index and its check.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long one pass lets the calls go that go first. A search takes far less.
pub(crate) const PATIENCE: Duration = Duration::from_millis(250);

/// The turns on the card of this process.
pub(crate) static CARD_TURNS: Turns = Turns::new();

/// The turns on the CPU of this process.
pub(crate) static CPU_TURNS: Turns = Turns::new();

/// How many calls that go first wait or run.
pub(crate) struct Turns {
    /// Held by the one pass that may stand before a call that goes first.
    behind: Mutex<()>,
    first: Mutex<usize>,
    none: Condvar,
}

impl Turns {
    pub(crate) const fn new() -> Turns {
        Turns {
            behind: Mutex::new(()),
            first: Mutex::new(0),
            none: Condvar::new(),
        }
    }

    /// A call that goes first, until the answer is dropped.
    pub(crate) fn first(&self) -> First<'_> {
        *self.first.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        First(self)
    }

    /// How many calls go first now.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        *self.first.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until no call goes first any more, for `limit` at most.
    pub(crate) fn wait(&self, limit: Duration) {
        let first = self.first.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.none.wait_timeout_while(first, limit, |n| *n > 0);
    }

    /// [`wait`](Self::wait) for [`PATIENCE`], for one pass that holds the
    /// answer until it ended. Of several such passes one runs and the others
    /// wait here and not at the session, where they could pass a call that
    /// goes first.
    pub(crate) fn behind(&self) -> MutexGuard<'_, ()> {
        let turn = self.behind.lock().unwrap_or_else(PoisonError::into_inner);
        self.wait(PATIENCE);
        turn
    }
}

/// One in [`Turns::first`].
pub(crate) struct First<'a>(&'a Turns);

impl Drop for First<'_> {
    fn drop(&mut self) {
        let mut first = self.0.first.lock().unwrap_or_else(PoisonError::into_inner);
        *first -= 1;
        if *first == 0 {
            self.0.none.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn the_wait_ends_with_the_last_call_or_at_its_limit() {
        let turns = Turns::new();
        let long = Duration::from_secs(20);
        let started = Instant::now();
        turns.wait(long);
        let calls = [turns.first(), turns.first()];
        turns.wait(Duration::from_millis(20));
        assert!(started.elapsed() >= Duration::from_millis(20));
        std::thread::scope(|scope| {
            scope.spawn(|| turns.wait(long));
            // So that the other one waits by now.
            std::thread::sleep(Duration::from_millis(50));
            drop(calls);
        });
        assert!(started.elapsed() < long);
    }
}
