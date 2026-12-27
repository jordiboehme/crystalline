//! What the gauges say when metrics are sent: a reading somebody set
//! ([`change_gauge`]) or a closure that is asked ([`watch_gauge`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use super::{Spec, Tag, tags, with_state};

/// Change the readings of a gauge in one step, so a sending never sees half
/// of it. `change` runs under the lock of all gauges: it must not call
/// another function of this module. A debug build checks the tags right
/// after it, so a wrong one is found here and not on the sending thread.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the first gauge with a reading uses it")
)]
pub(super) fn change_gauge(spec: &Spec, change: impl FnOnce(&mut Readings)) {
    assert_observable(spec);
    with_state(|state| {
        let mut sources = state.gauges.lock();
        let readings = sources.readings.entry(spec.name).or_default();
        change(readings);
        if cfg!(debug_assertions) {
            for given in readings.keys() {
                tags(spec, state.domains, given);
            }
        }
    });
}

/// Ask `read` for points of a gauge at each sending, until the returned
/// [`Watch`] is dropped. `None` while metrics are off. `read` runs on the
/// sending thread: it must not panic or wait.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the first gauge with a closure uses it")
)]
pub(super) fn watch_gauge(
    spec: &Spec,
    read: impl Fn() -> Vec<(Vec<Tag<'static>>, f64)> + Send + Sync + 'static,
) -> Option<Watch> {
    assert_observable(spec);
    let mut watch = None;
    with_state(|state| watch = Some(state.gauges.watch(spec, Arc::new(read))));
    watch
}

fn assert_observable(spec: &Spec) {
    debug_assert!(
        spec.kind.is_observable(),
        "{} is recorded when something happens, it is no gauge",
        spec.name
    );
}

/// What a gauge says for one set of tags until it is changed.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "each gauge with a reading uses one of them")
)]
pub(super) enum Reading {
    /// The value at every sending.
    Value(f64),
    /// The value at the next sending, then nothing.
    Once(f64),
    /// The value until that moment, then nothing.
    Until(Instant, f64),
    /// The seconds since that moment.
    Since(Instant),
}

impl Reading {
    fn value(self, now: Instant) -> Option<f64> {
        match self {
            Reading::Value(value) | Reading::Once(value) => Some(value),
            Reading::Until(end, value) => (now < end).then_some(value),
            Reading::Since(start) => Some(now.saturating_duration_since(start).as_secs_f64()),
        }
    }
}

/// The readings of one gauge, by the tags as they were given. The `domain`
/// is still in there when it is not sent, so two domains do not overwrite
/// each other.
pub(super) type Readings = BTreeMap<Vec<Tag<'static>>, Reading>;

type Read = dyn Fn() -> Vec<(Vec<Tag<'static>>, f64)> + Send + Sync;

/// What the gauges say when metrics are sent.
#[derive(Default)]
pub(super) struct Gauges(Mutex<GaugeSources>);

#[derive(Default)]
struct GaugeSources {
    readings: BTreeMap<&'static str, Readings>,
    /// By id. The name is the one of the gauge.
    watches: BTreeMap<u64, (&'static str, Arc<Read>)>,
    next_watch: u64,
}

impl Gauges {
    fn lock(&self) -> MutexGuard<'_, GaugeSources> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn watch(self: &Arc<Self>, spec: &Spec, read: Arc<Read>) -> Watch {
        let mut sources = self.lock();
        let id = sources.next_watch;
        sources.next_watch += 1;
        sources.watches.insert(id, (spec.name, read));
        Watch {
            gauges: Arc::clone(self),
            id,
        }
    }

    /// The points of one gauge now. Sources that end up with the same tags
    /// are added up: two pools of one name, or two domains when the domain is
    /// not sent.
    pub(super) fn points(&self, spec: &Spec, domains: bool) -> Vec<(Vec<Tag<'static>>, f64)> {
        let now = Instant::now();
        let mut found = Vec::new();
        let mut watches = Vec::new();
        {
            let mut sources = self.lock();
            if let Some(readings) = sources.readings.get_mut(spec.name) {
                for (tags, reading) in readings.iter() {
                    found.extend(reading.value(now).map(|value| (tags.clone(), value)));
                }
                readings.retain(|_, reading| !matches!(reading, Reading::Once(_)));
            }
            for (name, read) in sources.watches.values() {
                if *name == spec.name {
                    watches.push(Arc::clone(read));
                }
            }
        }
        // Outside the lock: a closure may let go of the last handle on what
        // it reads, and that drops a `Watch`, which takes the lock.
        for read in watches {
            found.extend(read());
        }

        let mut points: BTreeMap<Vec<Tag<'static>>, f64> = BTreeMap::new();
        for (given, value) in found {
            *points.entry(tags(spec, domains, &given)).or_default() += value;
        }
        points.into_iter().collect()
    }
}

/// Keeps a closure registered for a gauge until it is dropped.
#[must_use = "the closure is only asked until this is dropped"]
pub(super) struct Watch {
    gauges: Arc<Gauges>,
    id: u64,
}

impl Drop for Watch {
    fn drop(&mut self) {
        // The closure is dropped after the lock is free, because what it
        // holds may drop another `Watch`.
        let _read = self.gauges.lock().watches.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::testing::record_all;
    use super::super::tests::{DOMAINS, NO_DOMAINS, point};
    use super::super::{LATENESS, LOOP_DUE, POOL_CONNECTIONS, TagValue, USERS_ACCOUNTS};
    use super::*;

    /// Without the option two domains are one series, and their numbers are
    /// added up instead of the last one winning.
    #[test]
    fn readings_that_differ_only_in_the_domain_are_added_up() {
        for (options, expected) in [
            (NO_DOMAINS, vec![point(7.0, &[("loop", "evolve")])]),
            (
                DOMAINS,
                vec![
                    point(3.0, &[("loop", "evolve"), ("domain", "docs")]),
                    point(4.0, &[("loop", "evolve"), ("domain", "team")]),
                ],
            ),
        ] {
            let recording = record_all(options);
            for (domain, due) in [("docs", 9.0), ("docs", 3.0), ("team", 4.0)] {
                change_gauge(&LOOP_DUE, |readings| {
                    let tags = vec![
                        ("loop", "evolve".into()),
                        ("domain", TagValue::from(domain).into_owned()),
                    ];
                    readings.insert(tags, Reading::Value(due));
                });
            }
            assert_eq!(recording.points(LOOP_DUE.name), expected);
        }
    }

    #[test]
    fn a_reading_lasts_as_long_as_it_says() {
        let recording = record_all(NO_DOMAINS);
        let read = |reading: Reading| {
            change_gauge(&USERS_ACCOUNTS, |readings| {
                readings.insert(vec![], reading);
            });
            let values = || recording.points(USERS_ACCOUNTS.name).pop().map(|p| p.value);
            (values(), values())
        };
        let now = Instant::now();
        let hour = Duration::from_secs(3600);

        assert_eq!(read(Reading::Value(8.0)), (Some(8.0), Some(8.0)));
        assert_eq!(read(Reading::Once(8.0)), (Some(8.0), None));
        assert_eq!(
            read(Reading::Until(now + hour, 8.0)),
            (Some(8.0), Some(8.0))
        );
        assert_eq!(read(Reading::Until(now, 8.0)), (None, None));
        let (Some(first), Some(second)) = read(Reading::Since(now)) else {
            panic!("a moment has an age");
        };
        assert!(0.0 < first && first <= second && second < 3600.0);
    }

    #[test]
    fn a_watch_is_asked_until_it_is_dropped() {
        let recording = record_all(NO_DOMAINS);
        let used = |count: f64| {
            watch_gauge(&POOL_CONNECTIONS, move || {
                vec![(vec![("db.client.connection.state", "used".into())], count)]
            })
        };
        let connections = || recording.points(POOL_CONNECTIONS.name);
        let tags = [("db.client.connection.state", "used")];

        let first = used(2.0);
        let second = used(5.0);
        assert_eq!(connections(), [point(7.0, &tags)]);
        drop(first);
        assert_eq!(connections(), [point(5.0, &tags)]);
        drop(second);
        assert_eq!(connections(), []);
    }

    /// A store that goes away while its pool is read drops its watch on the
    /// sending thread.
    #[test]
    fn a_watch_may_be_dropped_while_it_is_read() {
        let recording = record_all(NO_DOMAINS);
        let own: Arc<Mutex<Option<Watch>>> = Arc::default();
        let inside = Arc::clone(&own);
        let watch = watch_gauge(&USERS_ACCOUNTS, move || {
            drop(inside.lock().unwrap().take());
            vec![(vec![], 1.0)]
        });
        *own.lock().unwrap() = watch;

        assert_eq!(recording.points(USERS_ACCOUNTS.name).len(), 1);
        assert_eq!(recording.points(USERS_ACCOUNTS.name).len(), 0);
    }

    /// A wrong tag stops a debug build where it was given, and not later on
    /// the sending thread. A release build drops it.
    #[test]
    fn a_wrong_tag_on_a_gauge_is_found_at_its_caller() {
        let recording = record_all(NO_DOMAINS);
        let changed = std::panic::catch_unwind(|| {
            change_gauge(&USERS_ACCOUNTS, |readings| {
                readings.insert(vec![("login", "ada".into())], Reading::Value(3.0));
            });
        });
        if cfg!(debug_assertions) {
            assert!(changed.is_err());
        } else {
            assert!(changed.is_ok());
            assert_eq!(recording.points(USERS_ACCOUNTS.name), [point(3.0, &[])]);
        }
    }

    #[test]
    fn only_an_observable_metric_is_a_gauge() {
        let _recording = record_all(NO_DOMAINS);
        let changed = std::panic::catch_unwind(|| change_gauge(&LATENESS, |_| {}));
        let watched = std::panic::catch_unwind(|| watch_gauge(&LATENESS, Vec::new).is_some());
        assert_eq!(changed.is_err(), cfg!(debug_assertions));
        assert_eq!(watched.is_err(), cfg!(debug_assertions));
    }
}
