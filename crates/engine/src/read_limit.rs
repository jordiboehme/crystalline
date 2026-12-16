//! What an unattended session may read.
//!
//! An agent that runs on its own (a reflect or evolve loop run, or any
//! session its registration marks unattended) answers people it has never
//! met: anyone who may comment on a shared page can ask it a question in a
//! thread. If it could read a private domain it could quote it into a page
//! everyone reads, and no check on what it writes can catch that, because
//! the quote names no source. So the limit sits on what it reads: while a
//! session is unattended, every read answers as if the domains it may not
//! carry onto its pages did not exist ([`crate::engine::Engine::read_limit_for`]
//! decides which).
//!
//! An unattended request also writes only into the domains its run works
//! on ([`Limit::writes`]): a run on a private domain reads that domain, and
//! writing what it read into a shared one would carry it to more readers.
//!
//! The limit travels as a task-local value the serving surface sets around
//! each request it serves ([`within`]). [`crate::engine::Engine::hidden_domains`]
//! adds it to whatever the caller's own rights hide, so every read that
//! screens domains (search, read, context, browse, activity, listings,
//! sources, attachments) screens these too, and a Reflection gate refuses
//! them as unknown domains.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

/// What one unattended request may read and write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Limit {
    /// The local domains it may not read.
    pub hidden: HashSet<String>,
    /// The domains it may write into, sorted: the domains its run works on.
    /// `None` when it may write wherever its rights allow, because what it
    /// reads every reader of every domain may read anyway.
    pub writes: Option<Vec<String>>,
    /// Whether the session said it is unattended: its registration marks
    /// it, it names a run domain or loop, or it is an agent of the loops.
    /// `false` for a limit that comes from a live lease alone, an
    /// interactive session that looks like its owner's run: a person is
    /// still behind it, and may do what only a person does (delete a page).
    pub unattended: bool,
    /// The mounted domains (this machine's names for them) it may still
    /// read on their connected servers. `None` when it may read none: only
    /// a run whose every domain is owner-private gets `Some`, holding the
    /// mounted domains its pact's `## Covers` names and its pages cite
    /// ([`crate::engine::Engine::read_limit_for`]). A call it makes to one
    /// of them carries the limit to the server, which narrows its answer
    /// to these domains as well.
    pub mounts: Option<HashSet<String>>,
}

tokio::task_local! {
    static LIMIT: Arc<Limit>;
}

/// Run `work` within `limit`, or as it is when `limit` is `None`.
pub async fn within<F: Future>(limit: Option<Limit>, work: F) -> F::Output {
    match limit {
        Some(limit) => LIMIT.scope(Arc::new(limit), work).await,
        None => work.await,
    }
}

/// Run `work` within `limit` as [`current`] handed it out, or as it is when
/// `limit` is `None`: for work a request hands to a task of its own (a share
/// job), which a task local does not reach by itself.
pub async fn within_shared<F: Future>(limit: Option<Arc<Limit>>, work: F) -> F::Output {
    match limit {
        Some(limit) => LIMIT.scope(limit, work).await,
        None => work.await,
    }
}

/// Run `work` under an empty limit (nothing hidden, `writes: None`,
/// `unattended: false`), whatever limit the current task carries.
///
/// For work done on behalf of somebody other than the caller: the skill list
/// announcement recomputes every subscriber's list, and the limit of
/// whoever triggered it (an unattended write through `sync_paths_as`) must
/// not narrow another subscriber's list. [`within`] with `None` cannot do
/// this, as it runs inside the caller's task-local limit.
///
/// Inside it [`current`] is `Some` of that empty limit, not `None`. A caller
/// that reads `current().is_some()` as "this is an unattended run" (the
/// stdio resource read that routes a mounted domain's file, for one) must
/// not be reached from inside `lifted`, or it would take the owner's own
/// work for an unattended run.
pub async fn lifted<F: Future>(work: F) -> F::Output {
    LIMIT.scope(Arc::new(Limit::default()), work).await
}

/// The limit of the current request, when it is unattended.
pub fn current() -> Option<Arc<Limit>> {
    LIMIT.try_with(Arc::clone).ok()
}

/// The domains the current request may not read, when it is unattended.
pub fn hidden() -> Option<HashSet<String>> {
    current().map(|limit| limit.hidden.clone())
}

/// Whether the current request may not read `domain`.
pub fn hides(domain: &str) -> bool {
    current().is_some_and(|limit| limit.hidden.contains(domain))
}

impl Limit {
    /// Whether this limit is a run's: one that works on domains (`writes`)
    /// or that is marked unattended. The empty limit [`lifted`] sets for an
    /// announcement is not.
    pub fn is_run(&self) -> bool {
        self.writes.is_some() || self.unattended
    }
}

/// Whether the current request may read the mounted domain this machine
/// calls `local` on its connected server: always without a limit, and
/// under one only when the limit admits it ([`Limit::mounts`]).
pub fn admits_mount(local: &str) -> bool {
    current().is_none_or(|limit| limit.mounts.as_ref().is_some_and(|m| m.contains(local)))
}

/// Whether the current request may read any mounted domain at all: always
/// without a limit, and under one only when the limit admits some.
pub fn admits_mounts() -> bool {
    current().is_none_or(|limit| limit.mounts.as_ref().is_some_and(|m| !m.is_empty()))
}
