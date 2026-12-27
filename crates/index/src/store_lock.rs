//! The lock around the write connection, measured.
//!
//! [`StoreLock`] is a [`tokio::sync::Mutex`] and behaves like one: callers get
//! it in the order they asked, a wait can be given up, and a panic of the
//! holder does not poison it. While metrics are on it also records how long a
//! caller waited for it and how long it was held. While they are off it reads
//! no clock.

use std::ops::{Deref, DerefMut};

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
    /// Wait for the store. The wait is recorded once the caller has it, also
    /// when it was free; a wait that is given up is not recorded.
    pub async fn lock(&self) -> StoreGuard<'_, T> {
        let asked = metrics::on().then(Instant::now);
        let inner = self.inner.lock().await;
        let since = asked.map(|asked| {
            let now = Instant::now();
            metrics::store_lock_wait(now.saturating_duration_since(asked));
            now
        });
        StoreGuard { since, inner }
    }

    /// The store when nobody has it now. This is no wait, so only the time it
    /// is held is recorded.
    pub fn try_lock(&self) -> Result<StoreGuard<'_, T>, TryLockError> {
        let inner = self.inner.try_lock()?;
        let since = metrics::on().then(Instant::now);
        Ok(StoreGuard { since, inner })
    }
}

/// The store, held until this is dropped. However the use ends, it is one
/// hold: with an error, a panic, or a future that is dropped.
#[must_use = "the store is free again when this is dropped"]
pub struct StoreGuard<'a, T: ?Sized> {
    /// `None` when metrics were off as the caller got the store.
    since: Option<Instant>,
    inner: MutexGuard<'a, T>,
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

impl<T: ?Sized> Drop for StoreGuard<'_, T> {
    /// Runs before the lock is free, so whoever waits for it finds the hold
    /// recorded.
    fn drop(&mut self) {
        if let Some(since) = self.since {
            metrics::store_lock_hold(since.elapsed());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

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
        assert_eq!(millis(&recording, WAIT), [0]);
        assert_eq!(millis(&recording, HOLD), [0; 0]);
        drop(held);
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
