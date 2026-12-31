//! The threads the sweep's pairwise passes run on.
//!
//! The embedding model and its tokenizer compute on rayon's global pool. A job
//! that comes from outside a pool waits until one of its workers has nothing
//! else to do, so a pass on that pool would hold a query embedding up for as
//! long as the pass takes.

use std::sync::OnceLock;

use rayon::{ThreadPool, ThreadPoolBuilder};

/// Half the threads of the global pool, at least one, so a pass leaves cores
/// to everything else. Every pass of the process shares them. `None` when the
/// threads could not be started.
fn sweep_pool() -> Option<&'static ThreadPool> {
    static POOL: OnceLock<Option<ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        ThreadPoolBuilder::new()
            .num_threads((rayon::current_num_threads() / 2).max(1))
            .thread_name(|i| format!("evolve-sweep-{i}"))
            .build()
            .inspect_err(|e| {
                tracing::warn!("the evolve sweep runs without threads of its own: {e}");
            })
            .ok()
    })
    .as_ref()
}

/// Run `work` on the sweep's own pool and wait for the result. A panic in
/// `work` reaches the caller as if it had called `work` itself. Without the
/// pool `work` is called right here.
///
/// The passes do not call this themselves: they run on whatever pool their
/// caller is in, which is how a test chooses the number of threads.
pub(crate) fn on_sweep_pool<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    match sweep_pool() {
        Some(pool) => pool.install(work),
        None => work(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, Condvar, Mutex, PoisonError, mpsc};
    use std::time::Duration;

    use crystalline_core::time;

    use super::*;
    use crate::nli::{CandidateFacts, contradiction_candidates};
    use crate::store::EngramId;
    use crate::sweep::twins::find_twins_where;
    use crate::sweep::{EngramFacts, FactObservation, SweepInput, SweepOptions, detect};

    /// How long a test waits before it calls something stuck. Nothing passes
    /// by waiting this long, it only turns a deadlock into a failure.
    const STUCK: Duration = Duration::from_secs(30);

    /// Both pool tests hold every worker of one pool and wait for the other
    /// pool, so in one process they would wait for each other.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    /// A door that opens once.
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        opened: Condvar,
    }

    impl Gate {
        fn open(&self) {
            *self.open.lock().unwrap() = true;
            self.opened.notify_all();
        }

        fn wait(&self) {
            let guard = self.open.lock().unwrap();
            drop(self.opened.wait_while(guard, |open| !*open).unwrap());
        }
    }

    #[test]
    fn a_job_on_the_global_pool_does_not_wait_for_a_running_pass() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        // Enough rows that every worker of the pass gets some.
        let rows = 8 * rayon::current_num_threads().max(4);
        let vectors = vec![[1.0f32, 0.0]; rows];
        let refs: Vec<Option<&[f32]>> = vectors.iter().map(|v| Some(v.as_slice())).collect();
        let gate = Gate::default();
        let held = AtomicUsize::new(0);
        let (all_held, wait_all_held) = mpsc::channel();
        std::thread::scope(|s| {
            let pass = s.spawn(|| {
                on_sweep_pool(|| {
                    find_twins_where(&refs, &SweepOptions::default(), |_, _| {
                        // Reported once the last worker of the pass is held.
                        if held.fetch_add(1, Ordering::SeqCst) + 1 == rayon::current_num_threads() {
                            let _ = all_held.send(());
                        }
                        gate.wait();
                        true
                    })
                })
            });
            let running = wait_all_held.recv_timeout(STUCK);
            let (done, wait_done) = mpsc::channel();
            rayon::spawn(move || {
                let _ = done.send(());
            });
            let outside = wait_done.recv_timeout(STUCK);
            let still_running = !pass.is_finished();
            gate.open();
            let found = pass.join().unwrap();
            assert!(running.is_ok(), "the pass never held all its workers");
            assert!(still_running);
            assert!(outside.is_ok(), "the job waited for the whole pass");
            assert!(!found.pairs.is_empty());
        });
    }

    #[test]
    fn every_pass_runs_while_the_global_pool_is_busy() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let gate: &'static Gate = Box::leak(Box::default());
        let busy: &'static Barrier =
            Box::leak(Box::new(Barrier::new(rayon::current_num_threads() + 1)));
        rayon::spawn_broadcast(move |_| {
            busy.wait();
            gate.wait();
        });
        busy.wait();

        let (done, wait_done) = mpsc::channel();
        std::thread::spawn(move || {
            let today = time::parse_date("2026-08-02").unwrap();
            let body = "The deploy job runs on every push to the main branch and \
                        builds the whole workspace before it runs the full test \
                        suite. A failure anywhere in that chain stops the release \
                        and pages whoever happens to be on call at the time.";
            let mut input = SweepInput::new("engineering", today);
            for (id, body, vector) in [
                (1, body, [1.0, 0.0]),
                (2, body, [1.0, 0.0]),
                (3, "Short.", [0.0, 1.0]),
                (4, "Brief.", [0.0, 1.0]),
            ] {
                let mut fact = EngramFacts::new(EngramId(id), "engineering", format!("e{id}"));
                fact.title = format!("Title {id}");
                fact.body = body.to_string();
                fact.lead_vector = Some(vector.to_vec());
                input.engrams.push(fact);
            }
            let rules: Vec<&str> = detect(&input).findings.iter().map(|f| f.rule).collect();
            let _ = done.send(("V201", rules.contains(&"V201")));
            let _ = done.send(("V301", rules.contains(&"V301")));

            let observations = [FactObservation {
                line: 1,
                text: "A fact".to_string(),
            }];
            let facts = [1, 2].map(|id| CandidateFacts {
                id: EngramId(id),
                status: "stable",
                valid_from: None,
                valid_to: None,
                checksum: "c",
                lead_vector: Some(&[1.0, 0.0]),
                observations: &observations,
            });
            let found = contradiction_candidates(&facts, 0.80, 10, today);
            let _ = done.send(("V302", found.pairs.len() == 1));
        });
        let answers: Vec<_> = (0..3).map(|_| wait_done.recv_timeout(STUCK)).collect();
        gate.open();
        assert_eq!(
            answers,
            [Ok(("V201", true)), Ok(("V301", true)), Ok(("V302", true))],
            "a pass waited for the global pool"
        );
    }

    #[test]
    fn the_sweep_pool_has_half_the_threads_and_they_are_named() {
        let half = (rayon::current_num_threads() / 2).max(1);
        assert_eq!(on_sweep_pool(rayon::current_num_threads), half);
        let name = on_sweep_pool(|| std::thread::current().name().map(str::to_string));
        assert!(name.is_some_and(|name| name.starts_with("evolve-sweep-")));
    }

    #[test]
    fn a_panic_on_the_sweep_pool_reaches_the_caller() {
        let vectors = [[1.0f32, 0.0]; 2];
        let refs: Vec<Option<&[f32]>> = vectors.iter().map(|v| Some(v.as_slice())).collect();
        let caught = std::panic::catch_unwind(|| {
            on_sweep_pool(|| {
                find_twins_where(&refs, &SweepOptions::default(), |_, _| {
                    panic!("in the pass")
                })
            })
        })
        .unwrap_err();
        assert_eq!(caught.downcast_ref::<&str>(), Some(&"in the pass"));
        assert_eq!(on_sweep_pool(|| 7), 7, "the pool still works after it");
    }
}
