//! The lock around the write connection, measured.
//!
//! [`StoreLock`] is a [`tokio::sync::Mutex`] and behaves like one: callers get
//! it in the order they asked, a wait can be given up, and a panic of the
//! holder does not poison it. While metrics are on it also records how long a
//! caller waited for it and how long it was held, both once the lock is free
//! again. While they are off it reads no clock.

use std::ops::{Deref, DerefMut};
use std::time::Duration;

use crystalline_core::metrics;
use tokio::sync::{Mutex, MutexGuard, TryLockError};
use tokio::time::Instant;

/// A store that one caller uses at a time. An `Arc` of a concrete store
/// becomes an `Arc<StoreLock<dyn Store>>` by itself, as with a `Mutex`.
pub struct StoreLock<T: ?Sized> {
    inner: Mutex<T>,
}

impl<T> StoreLock<T> {
    /// A free lock around `store`.
    pub fn new(store: T) -> StoreLock<T> {
        StoreLock {
            inner: Mutex::new(store),
        }
    }

    /// The store without its lock.
    pub fn into_inner(self) -> T {
        self.inner.into_inner()
    }
}

impl<T: ?Sized> StoreLock<T> {
    /// Wait for the store. The wait is recorded together with the hold that
    /// follows it, also when the store was free; a wait that is given up is
    /// not recorded.
    pub async fn lock(&self) -> StoreGuard<'_, T> {
        let asked = metrics::on().then(Instant::now);
        let inner = self.inner.lock().await;
        let timed = asked.map(|asked| {
            let since = Instant::now();
            Timed {
                waited: Some(since.saturating_duration_since(asked)),
                since,
            }
        });
        StoreGuard {
            inner,
            _timed: timed,
        }
    }

    /// The store when nobody has it now. This is no wait, so only the time it
    /// is held is recorded.
    pub fn try_lock(&self) -> Result<StoreGuard<'_, T>, TryLockError> {
        let inner = self.inner.try_lock()?;
        let timed = metrics::on().then(|| Timed {
            waited: None,
            since: Instant::now(),
        });
        Ok(StoreGuard {
            inner,
            _timed: timed,
        })
    }
}

/// The store, held until this is dropped. However the use ends, it is one
/// hold: with an error, a panic, or a future that is dropped.
#[must_use = "the store is free again when this is dropped"]
pub struct StoreGuard<'a, T: ?Sized> {
    // The order matters: fields are dropped from top to bottom, so the lock is
    // free before the times are recorded and nobody waits for that. For the
    // same reason the guard has no `Drop` of its own, which would run first.
    inner: MutexGuard<'a, T>,
    /// `None` when metrics were off as the caller asked for the store.
    _timed: Option<Timed>,
}

/// Records one use of the store when it is dropped.
struct Timed {
    /// `None` when the caller did not wait ([`StoreLock::try_lock`]).
    waited: Option<Duration>,
    /// When the caller got the store.
    since: Instant,
}

impl Drop for Timed {
    fn drop(&mut self) {
        let held = self.since.elapsed();
        if let Some(waited) = self.waited {
            metrics::store_lock_wait(waited);
        }
        metrics::store_lock_hold(held);
    }
}

impl<T: ?Sized> Deref for StoreGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T: ?Sized> DerefMut for StoreGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    use tokio::time::{sleep, timeout};

    use super::*;
    use crate::{Store, TursoStore};

    const WAIT: &str = "crystalline.store.lock.wait";
    const HOLD: &str = "crystalline.store.lock.hold";
    const LONG: Duration = Duration::from_millis(50);

    fn record_all() -> metrics::testing::Recording {
        metrics::testing::record_all(metrics::Options { domains: false })
    }

    /// The seconds recorded for `metric`, in whole milliseconds. Neither
    /// metric has a tag.
    fn millis(recording: &metrics::testing::Recording, metric: &str) -> Vec<u64> {
        let points = recording.points(metric);
        points
            .iter()
            .map(|point| {
                assert!(point.tags.is_empty(), "{point:?}");
                (point.value * 1000.0).round() as u64
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_and_the_hold_are_recorded() {
        let recording = record_all();
        let lock = StoreLock::new(0);
        let first = async {
            let mut held = lock.lock().await;
            sleep(LONG).await;
            *held += 1;
        };
        let second = async {
            let held = lock.lock().await;
            assert_eq!(*held, 1);
            assert_eq!(millis(&recording, HOLD), [50]);
        };
        tokio::join!(first, second);
        assert_eq!(millis(&recording, WAIT), [0, 50]);
        assert_eq!(millis(&recording, HOLD), [50, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_that_is_given_up_records_nothing() {
        let recording = record_all();
        let lock = StoreLock::new(());
        let held = lock.lock().await;
        assert!(timeout(LONG, lock.lock()).await.is_err());
        assert_eq!(millis(&recording, WAIT), [0; 0]);
        assert_eq!(millis(&recording, HOLD), [0; 0]);
        drop(held);
        assert_eq!(millis(&recording, WAIT), [0]);
        assert_eq!(millis(&recording, HOLD), [50]);
        assert!(lock.try_lock().is_ok(), "nobody waits for it any more");
    }

    #[tokio::test(start_paused = true)]
    async fn a_try_records_a_hold_and_no_wait() {
        let recording = record_all();
        let lock = StoreLock::new(());
        let held = lock.try_lock().unwrap();
        assert!(lock.try_lock().is_err());
        sleep(LONG).await;
        drop(held);
        assert_eq!(millis(&recording, WAIT), [0; 0]);
        assert_eq!(millis(&recording, HOLD), [50]);
    }

    thread_local! {
        static RECORDING: RefCell<Option<metrics::testing::Recording>> = const { RefCell::new(None) };
        /// How many waits and holds were recorded when the waiter was woken.
        static AT_WAKE: Cell<Option<[usize; 2]>> = const { Cell::new(None) };
    }

    fn recorded() -> [usize; 2] {
        RECORDING.with_borrow(|recording| {
            let recording = recording.as_ref().expect("the test records");
            [WAIT, HOLD].map(|metric| recording.points(metric).len())
        })
    }

    struct LookAtWake;

    impl Wake for LookAtWake {
        fn wake(self: Arc<Self>) {
            AT_WAKE.set(Some(recorded()));
        }
    }

    /// The lock wakes the next waiter while it is given back, on the thread
    /// that gives it back. What is recorded at that moment was recorded under
    /// the lock.
    #[test]
    fn the_lock_is_free_before_its_times_are_recorded() {
        RECORDING.set(Some(record_all()));
        let lock = StoreLock::new(());
        let held = lock.try_lock().unwrap();
        let waker = Waker::from(Arc::new(LookAtWake));
        let mut cx = Context::from_waker(&waker);
        let mut waiting = std::pin::pin!(lock.lock());
        assert!(waiting.as_mut().poll(&mut cx).is_pending());

        drop(held);
        assert_eq!(AT_WAKE.get(), Some([0, 0]), "recorded under the lock");
        assert_eq!(recorded(), [0, 1]);

        let Poll::Ready(held) = waiting.as_mut().poll(&mut cx) else {
            panic!("the lock was handed to the waiter");
        };
        assert_eq!(recorded(), [0, 1], "its wait is recorded with its hold");
        drop(held);
        assert_eq!(recorded(), [1, 2]);
        RECORDING.set(None);
    }

    /// A holder whose future is dropped and one that panics are one hold
    /// each, and the lock is free afterwards.
    #[tokio::test(start_paused = true)]
    async fn a_hold_that_ends_badly_is_still_one_hold() {
        let recording = record_all();
        let lock = Arc::new(StoreLock::new(()));

        let dropped = async {
            let _held = lock.lock().await;
            std::future::pending::<()>().await;
        };
        assert!(timeout(LONG, dropped).await.is_err());
        assert_eq!(millis(&recording, WAIT), [0]);
        assert_eq!(millis(&recording, HOLD), [50]);

        let panics = Arc::clone(&lock);
        let ended = tokio::spawn(async move {
            let _held = panics.lock().await;
            sleep(LONG).await;
            panic!("the holder panics");
        });
        assert!(ended.await.unwrap_err().is_panic());
        assert_eq!(millis(&recording, WAIT), [0, 0]);
        assert_eq!(millis(&recording, HOLD), [50, 50]);
        assert!(lock.try_lock().is_ok());
    }

    /// What began while metrics were off has no start time, so it records
    /// nothing when it ends after they were turned on.
    #[tokio::test(start_paused = true)]
    async fn nothing_is_timed_while_metrics_are_off() {
        let lock = StoreLock::new(());
        let held = lock.lock().await;
        let mut waiting = std::pin::pin!(lock.lock());
        assert!(timeout(LONG, &mut waiting).await.is_err());
        let recording = record_all();
        drop(held);
        drop(waiting.await);
        assert_eq!(millis(&recording, WAIT), [0; 0]);
        assert_eq!(millis(&recording, HOLD), [0; 0]);

        drop(lock.lock().await);
        assert_eq!(millis(&recording, WAIT), [0]);
        assert_eq!(millis(&recording, HOLD), [0]);
    }

    /// The type every engine holds: a concrete store behind the lock becomes
    /// a `dyn Store` behind it, shared or borrowed, and its guard may move to
    /// another task.
    #[tokio::test]
    async fn a_concrete_store_becomes_any_store() {
        let concrete = Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
        let borrowed: &StoreLock<dyn Store> = &*concrete;
        borrowed.lock().await.domain_names().await.unwrap();
        let shared: Arc<StoreLock<dyn Store>> = concrete;
        let names = tokio::spawn(async move {
            let store = shared.lock().await;
            store.domain_names().await
        });
        assert_eq!(names.await.unwrap().unwrap(), [""; 0]);
    }
}
