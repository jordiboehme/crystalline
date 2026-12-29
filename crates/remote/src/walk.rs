//! Where a working tree is read, and what stays taken meanwhile.
//!
//! Reading a tree hashes every file of a domain, which takes minutes on a
//! large one. So no walk runs on a runtime thread: whatever async code needs
//! from a tree goes through [`WalkContext::off_runtime`], which runs it on the
//! blocking pool.
//!
//! A blocking task cannot be stopped. When a request is dropped, its walk goes
//! on, and whatever the request held is free again while the tree is still
//! being read. [`WalkContext`] closes that gap: it carries the guard of the
//! domain's lock, and every walk keeps a share of it until it has ended. The
//! context also hands the walks the domain's [`DigestMemory`]. It rides the
//! operation's own task as a task local, as
//! [`crate::progress`] does, so it reaches the walks deep inside
//! [`crate::ops`] without a parameter on every function between. Outside a
//! context a walk holds nothing and remembers nothing, which is right for a
//! process of its own such as the CLI.

use std::any::Any;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use crate::digests::DigestMemory;
use crate::error::RemoteError;

/// What the walks of one operation on one domain share.
#[derive(Clone, Default)]
pub struct WalkContext {
    memory: Option<Arc<DigestMemory>>,
    /// Never read: it is here to be dropped last.
    hold: Option<Arc<dyn Any + Send + Sync>>,
}

tokio::task_local! {
    static CONTEXT: WalkContext;
}

impl WalkContext {
    /// The context of walks that read from and add to `memory`.
    pub fn remembering(memory: Arc<DigestMemory>) -> WalkContext {
        WalkContext {
            memory: Some(memory),
            hold: None,
        }
    }

    /// This context, with a share of `hold` kept by every walk until it ended.
    pub fn holding<H: Any + Send + Sync>(mut self, hold: Arc<H>) -> WalkContext {
        self.hold = Some(hold);
        self
    }

    /// Runs `operation` with this context for every walk it makes.
    pub async fn scope<F: Future>(self, operation: F) -> F::Output {
        // Boxed, because an operation is a large future and this is one more
        // frame around it.
        Box::pin(CONTEXT.scope(self, operation)).await
    }

    /// Runs `work` in place under this context, for a caller that is on a
    /// blocking thread already.
    pub fn run<T>(self, work: impl FnOnce() -> T) -> T {
        CONTEXT.sync_scope(self, work)
    }

    /// Runs `work` on the blocking pool under this context. A panic in it goes
    /// on in the caller, as if the work had run in place.
    ///
    /// The context is dropped before the answer is handed back, so a caller
    /// that got its answer is the only holder again.
    pub async fn off_runtime<T, W>(self, work: W) -> Result<T, RemoteError>
    where
        T: Send + 'static,
        W: FnOnce() -> T + Send + 'static,
    {
        tokio::task::spawn_blocking(move || self.run(work))
            .await
            .map_err(|e| match e.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(stopped) => RemoteError::working_tree(".", std::io::Error::other(stopped)),
            })
    }

    /// The context this task or blocking piece runs under.
    fn current() -> WalkContext {
        CONTEXT.try_with(Clone::clone).unwrap_or_default()
    }

    /// The digests remembered of the tree at `root`, in the current context.
    pub(crate) fn memory_of(root: &Path) -> Option<Arc<DigestMemory>> {
        WalkContext::current()
            .memory
            .filter(|memory| memory.is_of(root))
    }
}

/// [`WalkContext::off_runtime`] under the context the caller runs in.
pub(crate) async fn off_runtime<T, W>(work: W) -> Result<T, RemoteError>
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
{
    WalkContext::current().off_runtime(work).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hold outlives a dropped caller by exactly the piece that runs.
    #[tokio::test]
    async fn a_dropped_caller_leaves_the_hold_with_the_running_piece() {
        let hold = Arc::new(());
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (started, running) = tokio::sync::oneshot::channel();
        let caller = tokio::spawn(
            WalkContext::default()
                .holding(hold.clone())
                .scope(off_runtime(move || {
                    let _ = started.send(());
                    let _ = wait.recv();
                })),
        );
        running.await.unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert_eq!(Arc::strong_count(&hold), 2, "the piece still holds it");

        go.send(()).unwrap();
        while Arc::strong_count(&hold) > 1 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_caller_with_its_answer_is_the_only_holder_again() {
        let hold = Arc::new(());
        let context = WalkContext::default().holding(hold.clone());
        assert_eq!(context.off_runtime(|| 7).await.unwrap(), 7);
        assert_eq!(Arc::strong_count(&hold), 1);
    }

    #[tokio::test]
    #[should_panic(expected = "the walk broke")]
    async fn a_panic_goes_on_in_the_caller() {
        let _ = off_runtime(|| panic!("the walk broke")).await;
    }
}
