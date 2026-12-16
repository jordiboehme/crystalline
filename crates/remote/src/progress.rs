//! How far one share has got: its step, how many files it sends and how many
//! of them have reached the forge.
//!
//! The engine runs a share as a job and shows this to whoever asks about it
//! (`Engine::share_job`). The counter rides the share's own task as a task
//! local ([`reporting`]), the way the engine carries a request's read limit:
//! the share reaches the file upload in [`crate::ops`] and the batched tree
//! write in [`crate::github`] through the `Provider` trait and the wrappers
//! around it, and a task local passes every one of them unchanged. A call
//! outside [`reporting`] counts nowhere.
//!
//! What counts as sent (`files_sent`): a file whose content GitHub has
//! accepted. A file sent inline in a tree write counts when the tree call
//! that carried it returned, a file sent as a blob when its blob call
//! returned. `files_total` is the added and modified files of the upload;
//! a deletion sends no content and counts in neither.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

/// The step a share is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareStep {
    /// Pulling the team's changes and working out what to send.
    Preparing,
    /// Sending the files to the forge.
    Uploading,
    /// Making the commit, moving the branch and opening or updating the
    /// proposal.
    Committing,
    /// Recording what was shared on this machine.
    Recording,
}

impl ShareStep {
    fn from_u8(value: u8) -> ShareStep {
        match value {
            1 => ShareStep::Uploading,
            2 => ShareStep::Committing,
            3 => ShareStep::Recording,
            _ => ShareStep::Preparing,
        }
    }

    fn as_u8(self) -> u8 {
        match self {
            ShareStep::Preparing => 0,
            ShareStep::Uploading => 1,
            ShareStep::Committing => 2,
            ShareStep::Recording => 3,
        }
    }

    /// The step as one word, as the job view and the log line spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            ShareStep::Preparing => "preparing",
            ShareStep::Uploading => "uploading",
            ShareStep::Committing => "committing",
            ShareStep::Recording => "recording",
        }
    }
}

/// The live counters of one share. Shared between the share's task, which
/// moves them, and whoever reads the job.
#[derive(Debug, Default)]
pub struct ShareProgress {
    step: AtomicU8,
    files_total: AtomicUsize,
    files_sent: AtomicUsize,
}

impl ShareProgress {
    /// Moves the share to `step`.
    pub fn set_step(&self, step: ShareStep) {
        self.step.store(step.as_u8(), Ordering::Relaxed);
    }

    /// The step the share is in.
    pub fn step(&self) -> ShareStep {
        ShareStep::from_u8(self.step.load(Ordering::Relaxed))
    }

    /// How many files the upload sends.
    pub fn files_total(&self) -> usize {
        self.files_total.load(Ordering::Relaxed)
    }

    /// How many of them have reached the forge, never more than
    /// [`ShareProgress::files_total`]: a tree write that is tried again
    /// after an expired token, or the layers an amend writes again, would
    /// otherwise count a file twice.
    pub fn files_sent(&self) -> usize {
        self.files_sent
            .load(Ordering::Relaxed)
            .min(self.files_total())
    }
}

tokio::task_local! {
    static PROGRESS: Arc<ShareProgress>;
}

/// Run `work`, a share, counting its progress into `progress`.
pub async fn reporting<F: Future>(progress: Arc<ShareProgress>, work: F) -> F::Output {
    PROGRESS.scope(progress, work).await
}

fn with(apply: impl FnOnce(&ShareProgress)) {
    let _ = PROGRESS.try_with(|progress| apply(progress));
}

/// The share moved on to `step`. For the steps this crate does not see:
/// the engine's own recording after the forge answered.
pub fn enter(step: ShareStep) {
    with(|progress| progress.set_step(step));
}

/// The upload starts over with `total` files to send. An upload that is
/// built again (a direct commit whose branch moved) starts its count again.
pub(crate) fn uploading(total: usize) {
    with(|progress| {
        progress.files_total.store(total, Ordering::Relaxed);
        progress.files_sent.store(0, Ordering::Relaxed);
        progress.set_step(ShareStep::Uploading);
    });
}

/// `count` more files reached the forge.
pub(crate) fn sent(count: usize) {
    if count > 0 {
        with(|progress| {
            progress.files_sent.fetch_add(count, Ordering::Relaxed);
        });
    }
}

/// The tree holding every file was written, so every file is up whatever
/// provider wrote it; the commit is next.
pub(crate) fn committing() {
    with(|progress| {
        progress
            .files_sent
            .store(progress.files_total(), Ordering::Relaxed);
        progress.set_step(ShareStep::Committing);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_share_counts_into_its_own_progress_and_nowhere_else() {
        let progress = Arc::new(ShareProgress::default());
        reporting(progress.clone(), async {
            uploading(3);
            sent(1);
            assert_eq!(progress.step(), ShareStep::Uploading);
            assert_eq!(progress.files_sent(), 1);
            sent(5);
            assert_eq!(progress.files_sent(), 3, "never more than the total");
            uploading(2);
            assert_eq!(
                progress.files_sent(),
                0,
                "an upload built again counts again"
            );
            committing();
        })
        .await;
        assert_eq!(progress.step(), ShareStep::Committing);
        assert_eq!(progress.files_total(), 2);
        assert_eq!(progress.files_sent(), 2, "the tree holds every file");

        // Outside `reporting` nothing is counted and nothing fails.
        sent(1);
        uploading(9);
        assert_eq!(progress.files_total(), 2);
        assert_eq!(progress.files_sent(), 2);
    }
}
