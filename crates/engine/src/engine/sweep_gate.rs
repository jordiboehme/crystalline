//! Where the evolve sweep's heavy work runs, and how much of it at once.
//!
//! Reading and parsing a domain, detecting over it and walking its unshared
//! files is seconds of CPU and file work on a large domain. On a runtime
//! worker nothing else that worker serves is polled meanwhile, so tiny
//! statements of other requests look slow. [`SweepGate::run`] hands such a
//! piece to the blocking pool, and [`SweepGate::enter`] lets one sweep of the
//! whole engine compute at a time, so several sweeps never add up. The
//! comparisons inside one sweep do use several threads. These belong to a pool
//! of the index crate with half the threads of the embedding model's pool,
//! which the candidate walk of the contradiction check shares without holding
//! the permit.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{EngineError, Result};

/// The right to compute, for one sweep of one domain.
///
/// Every blocking piece of the sweep holds a clone. A dropped request drops
/// the clone of its future only, so the permit comes back when the last piece
/// that still runs has ended, a piece that panicked included.
pub(super) type SweepPermit = Arc<OwnedSemaphorePermit>;

/// The engine's one gate for sweep work.
pub(super) struct SweepGate {
    computing: Arc<Semaphore>,
    #[cfg(any(test, feature = "testing"))]
    watch: Arc<SweepWatch>,
}

impl Default for SweepGate {
    fn default() -> Self {
        SweepGate {
            computing: Arc::new(Semaphore::new(1)),
            #[cfg(any(test, feature = "testing"))]
            watch: Arc::default(),
        }
    }
}

impl SweepGate {
    /// Wait for the permit. The queue is first come, first served, so a sweep
    /// of one domain waits for the domain in work and not for the rest of a
    /// status over many.
    ///
    /// Two rules keep this free of deadlocks. A caller holds no origin lock
    /// here, and whoever holds the permit waits for nothing but the store and
    /// its own blocking pieces: no origin lock (it may be held across the
    /// network), no file lock, no rename.
    pub(super) async fn enter(&self) -> Result<SweepPermit> {
        #[cfg(any(test, feature = "testing"))]
        let _waiting = self.watch.wait();
        let permit = Arc::clone(&self.computing)
            .acquire_owned()
            .await
            .map_err(|e| EngineError::Internal(format!("the sweep permit is gone: {e}")))?;
        Ok(Arc::new(permit))
    }

    /// Run one piece of the sweep of `domain` on the blocking pool. `held` is
    /// what has to stay taken until the piece ended, also when nobody waits
    /// for the answer any more: the permit, or an origin lock's guard.
    ///
    /// A piece that panicked is an error, never an empty answer: findings
    /// that are missing without a word would read as a clean domain.
    pub(super) async fn run<T, H, W>(
        &self,
        piece: &'static str,
        domain: &str,
        held: H,
        work: W,
    ) -> Result<T>
    where
        T: Send + 'static,
        H: Send + 'static,
        W: FnOnce() -> T + Send + 'static,
    {
        #[cfg(any(test, feature = "testing"))]
        let (watch, watched) = (Arc::clone(&self.watch), domain.to_string());
        tokio::task::spawn_blocking(move || {
            // Bound first, so it is dropped after everything the work owned.
            let _held = held;
            #[cfg(any(test, feature = "testing"))]
            let _running = watch.start(piece, &watched);
            work()
        })
        .await
        .map_err(|e| {
            EngineError::Internal(format!(
                "the {piece} step of the evolve sweep of domain `{domain}` failed: {e}"
            ))
        })
    }

    /// See `Engine::sweep_watch`.
    #[cfg(any(test, feature = "testing"))]
    pub(super) fn watch(&self) -> Arc<SweepWatch> {
        Arc::clone(&self.watch)
    }
}

/// One started piece of a sweep, as a test reads it.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepPiece {
    /// `walk`, `files` (the caller's own uploaded files), `parse` or
    /// `detect`.
    pub piece: &'static str,
    /// The domain being swept.
    pub domain: String,
    /// The thread the piece runs on.
    pub thread: std::thread::ThreadId,
}

/// What a test runs at the start of a piece, on the piece's own thread. It
/// may park there or panic.
#[cfg(any(test, feature = "testing"))]
pub type SweepHook = Arc<dyn Fn(&SweepPiece) + Send + Sync>;

/// A test seam: what the sweeps of one engine did, and a hook into each
/// piece. See `Engine::sweep_watch`.
#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
pub struct SweepWatch {
    seen: std::sync::Mutex<SweepSeen>,
    hook: std::sync::Mutex<Option<SweepHook>>,
}

#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
struct SweepSeen {
    started: Vec<SweepPiece>,
    computing: usize,
    most_computing: usize,
    waiting: usize,
}

#[cfg(any(test, feature = "testing"))]
impl SweepWatch {
    /// Run `hook` at the start of every piece from now on.
    pub fn set_hook(&self, hook: SweepHook) {
        *self.hook.lock().unwrap() = Some(hook);
    }

    /// Run nothing at the start of a piece any more.
    pub fn clear_hook(&self) {
        *self.hook.lock().unwrap() = None;
    }

    /// Every piece started so far, in order.
    pub fn started(&self) -> Vec<SweepPiece> {
        self.seen.lock().unwrap().started.clone()
    }

    /// The most pieces that ever ran at once, the `walk` left out.
    pub fn most_computing(&self) -> usize {
        self.seen.lock().unwrap().most_computing
    }

    /// How many sweeps wait for the permit right now.
    pub fn waiting(&self) -> usize {
        self.seen.lock().unwrap().waiting
    }

    fn wait(&self) -> impl Drop + '_ {
        struct Waiting<'a>(&'a SweepWatch);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.seen.lock().unwrap().waiting -= 1;
            }
        }
        self.seen.lock().unwrap().waiting += 1;
        Waiting(self)
    }

    fn start(&self, piece: &'static str, domain: &str) -> impl Drop + '_ {
        struct Running<'a>(&'a SweepWatch, usize);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.seen.lock().unwrap().computing -= self.1;
            }
        }
        let started = SweepPiece {
            piece,
            domain: domain.to_string(),
            thread: std::thread::current().id(),
        };
        // The walk is no computation of the sweep: it runs before the permit.
        let counted = usize::from(piece != "walk");
        {
            let mut seen = self.seen.lock().unwrap();
            seen.started.push(started.clone());
            seen.computing += counted;
            seen.most_computing = seen.most_computing.max(seen.computing);
        }
        let running = Running(self, counted);
        // Neither lock is held while the hook runs, since it may park.
        let hook = self.hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(&started);
        }
        running
    }
}
