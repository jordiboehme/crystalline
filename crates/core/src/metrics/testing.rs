//! The metrics a test recorded, without a receiver.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

#[cfg(doc)]
use super::Spec;
use super::{ON, Options, Output, SPECS, STATE, State, Tag, TagValue};

/// One value with its tags, in the order of [`Spec::tags`].
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pub value: f64,
    pub tags: Vec<(&'static str, String)>,
}

impl Point {
    pub(super) fn new(value: f64, tags: Vec<Tag<'_>>) -> Self {
        let tags = tags
            .into_iter()
            .filter_map(|(name, value)| match value {
                TagValue::Text(text) => Some((name, text.into_owned())),
                TagValue::Number(number) => Some((name, number.to_string())),
                TagValue::Absent => None,
            })
            .collect();
        Point { value, tags }
    }
}

/// Held by the one test that records or turns metrics on.
static ALONE: Mutex<()> = Mutex::new(());
static CURRENT: Mutex<Option<Arc<State>>> = Mutex::new(None);

pub(super) fn alone() -> MutexGuard<'static, ()> {
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The state of the running recording.
pub(super) fn current() -> Option<Arc<State>> {
    CURRENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn set_current(state: Option<Arc<State>>) {
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = state;
}

/// Turn metrics on and keep every point of this process until the
/// [`Recording`] is dropped. A second call waits for that, so one test
/// holds at most one. It starts empty, gauges included. With
/// `cargo test`, tests that run beside it in the same process record into
/// it too; `cargo nextest` gives each test its own process.
pub fn record_all(options: Options) -> Recording {
    let alone = alone();
    let state = Arc::new(State {
        domains: options.domains,
        output: Output::Test(Mutex::default()),
        gauges: Arc::default(),
        started: Instant::now(),
        models: Mutex::default(),
    });
    set_current(Some(Arc::clone(&state)));
    ON.store(true, Ordering::Relaxed);
    Recording {
        state,
        _alone: alone,
    }
}

/// What was recorded since [`record_all`].
#[must_use = "metrics are off again when this is dropped"]
pub struct Recording {
    state: Arc<State>,
    _alone: MutexGuard<'static, ()>,
}

impl Recording {
    /// The points of the metric `name`. For a histogram or a counter,
    /// one per call in the order of the calls. For a gauge, what a
    /// sending would read now; as with a sending, a value that is told
    /// once is gone afterwards.
    ///
    /// # Panics
    ///
    /// When there is no metric `name`.
    pub fn points(&self, name: &str) -> Vec<Point> {
        let spec = SPECS
            .iter()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("there is no metric {name}"));
        if spec.kind.is_observable() {
            return self
                .state
                .gauges
                .points(spec, self.state.domains)
                .into_iter()
                .map(|(tags, value)| Point::new(value, tags))
                .collect();
        }
        let Output::Test(points) = &self.state.output else {
            return Vec::new();
        };
        points
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(recorded, _)| *recorded == name)
            .map(|(_, point)| point.clone())
            .collect()
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        ON.store(STATE.get().is_some(), Ordering::Relaxed);
        set_current(None);
    }
}

#[cfg(test)]
mod tests {
    use super::super::gauges::{Reading, change_gauge};
    use super::super::tests::NO_DOMAINS;
    use super::super::{LATENESS, USERS_ACCOUNTS, on, record};
    use super::*;

    #[test]
    fn a_recording_starts_empty_and_turns_metrics_off_again() {
        let recording = record_all(NO_DOMAINS);
        record(&LATENESS, 1.0, &[]);
        change_gauge(&USERS_ACCOUNTS, |readings| {
            readings.insert(vec![], Reading::Value(3.0));
        });
        assert_eq!(recording.points(LATENESS.name).len(), 1);
        drop(recording);

        let alone = alone();
        assert_eq!(on(), STATE.get().is_some());
        drop(alone);

        let recording = record_all(NO_DOMAINS);
        assert_eq!(recording.points(LATENESS.name), []);
        assert_eq!(recording.points(USERS_ACCOUNTS.name), []);
    }
}
