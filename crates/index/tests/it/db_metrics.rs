//! What the tests of the database connections read from the metrics.

use std::time::Duration;

use crystalline_core::metrics::{Options, testing};

pub const WAIT: &str = "db.client.connection.wait_time";
pub const USE: &str = "db.client.connection.use_time";
#[cfg(feature = "postgres")]
pub const TIMEOUTS: &str = "db.client.connection.timeouts";

/// How many connections the write pool of a Postgres store opens at most. The
/// crate keeps its own constant to itself.
#[cfg(feature = "postgres")]
pub const WRITE_POOL_SIZE: u32 = 4;

/// Metrics on, before the store opens: a pool is only counted then.
pub struct Recording(testing::Recording);

pub fn record_all() -> Recording {
    Recording(testing::record_all(Options { domains: false }))
}

impl Recording {
    /// The pool and the database of every point of `metric`, as in
    /// `read turso`, in the order they were recorded.
    pub fn pools(&self, metric: &str) -> Vec<String> {
        let points = self.0.points(metric);
        points.iter().map(|p| values(&p.tags)).collect()
    }

    /// The seconds of every point of `metric`.
    #[cfg(feature = "postgres")]
    pub fn seconds(&self, metric: &str) -> Vec<f64> {
        self.0.points(metric).iter().map(|p| p.value).collect()
    }

    /// The connections counted now, as in `("read turso idle", 2)`.
    pub fn connections(&self) -> Vec<(String, u32)> {
        self.0
            .points("db.client.connection.count")
            .iter()
            .map(|p| (values(&p.tags), p.value as u32))
            .collect()
    }

    /// Wait until `count` uses have ended. A connection is given back on
    /// another thread, which may be after its caller has the answer.
    pub async fn uses(&self, count: usize) -> Vec<String> {
        for _ in 0..500 {
            if self.pools(USE).len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.pools(USE)
    }
}

fn values(tags: &[(&'static str, String)]) -> String {
    let values: Vec<&str> = tags.iter().map(|(_, value)| value.as_str()).collect();
    values.join(" ")
}

/// Poll `future` once: it does all it can before it waits.
#[cfg(feature = "postgres")]
pub async fn starts_to_wait<F: Future>(mut future: std::pin::Pin<&mut F>) {
    let waits =
        std::future::poll_fn(|cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending()));
    assert!(waits.await, "it did not wait");
}
