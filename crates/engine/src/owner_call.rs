//! Whether a call comes from the owner of this machine.
//!
//! An error can name a file of this machine and say why it cannot be read.
//! That helps the person who runs the machine and is nobody else's business.
//! The engine cannot tell the two apart by a scope: an agent on the open tier
//! of the HTTP endpoint has the same scope as the owner. So the two doors only
//! the owner reaches, the control socket and MCP over stdio, mark their work
//! ([`within`]), and an error that names a file asks for the mark
//! ([`may_name_files`]). A command that opens the index without a daemon marks
//! the work that can name the file, too: its reader is the same person.
//!
//! The mark is a task-local value, and the default is silence: a door that
//! sets none, and work a marked call hands to a task of its own, build the
//! error without the path. The log has it either way.

use std::future::Future;

tokio::task_local! {
    static OWNER: bool;
}

/// Run `work` as a call of the machine owner.
pub fn within<F: Future>(work: F) -> impl Future<Output = F::Output> {
    within_if(true, work)
}

/// [`within`] when `owner` says so, else `work` as a call of somebody else:
/// for a door that serves both.
///
/// The work of a door is a very large future. It goes to the heap here, and
/// this is no `async fn`, so the mark does not put more copies of it on the
/// stack.
pub fn within_if<F: Future>(owner: bool, work: F) -> impl Future<Output = F::Output> {
    OWNER.scope(owner, Box::pin(work))
}

/// Whether the current work is a call of the machine owner.
pub fn current() -> bool {
    OWNER.try_with(|owner| *owner).unwrap_or(false)
}

/// Whether an error of the current work may name a file of this machine: it
/// is a call of the machine owner, and no unattended run, which writes pages
/// other people read.
pub fn may_name_files() -> bool {
    current() && crate::read_limit::current().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_limit::{self, Limit};

    #[tokio::test]
    async fn only_marked_work_is_the_owners_and_a_spawn_loses_the_mark() {
        assert!(!current() && !may_name_files());
        within(async {
            assert!(current() && may_name_files());
            let spawned = tokio::spawn(async { current() }).await.unwrap();
            assert!(!spawned, "a task of its own is silent");
            let blocking = tokio::task::spawn_blocking(current).await.unwrap();
            assert!(!blocking, "so is the blocking pool");
        })
        .await;
        assert!(!current());
        assert!(!within_if(false, async { current() }).await);
    }

    #[tokio::test]
    async fn an_unattended_run_names_no_file() {
        let run = Limit {
            unattended: true,
            ..Limit::default()
        };
        within(read_limit::within(Some(run), async {
            assert!(current());
            assert!(!may_name_files());
        }))
        .await;
    }
}
