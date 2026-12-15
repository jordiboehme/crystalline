//! The `subscriptions/listen` sinks a moved tool or skill list is announced
//! on.
//!
//! MCP 2026-07-28 removed the unsolicited notification channel outright: a
//! `notifications/tools/list_changed` either rides a subscription stream the
//! client opened or it does not exist. So a server with a list that can move
//! needs somewhere to keep the sinks of everyone currently listening, and this
//! is it.
//!
//! **It lives on the shared `crate::Engine` rather than on the MCP handler,
//! and that placement is the whole reason the module exists.** A server that
//! builds a fresh handler per request and routes every modern peer statelessly
//! has no handler-local place to keep a subscription alive: the handler that
//! takes a subscription and the handler that later flips a setting are
//! different objects which share only the engine. A handler-local registry
//! would work over stdio and on the legacy session path and silently do
//! nothing over a stateless transport. The flip is not even always an MCP
//! call: the control socket and the REST API write the same setting, which is
//! why `Engine::configure` is what sends on these sinks.
//!
//! The skill list moves too, and unlike the tool list it moves per caller:
//! which skills a subscriber is served depends on the domains it may read.
//! So a scoped entry keeps the caller's [`SkillSubject`] (a fixed
//! [`SkillReader`], or an [`AudienceSource`] that derives the session's
//! audience again at every compute) and the fingerprint of the skill list it
//! was last served, and the engine (`Engine::announce_skills_changed`)
//! recomputes each fingerprint and sends `notifications/resources/list_changed`
//! only to the entries whose own list moved. An entry registered with
//! [`ListSubscribers::register`] has no subject and is never told about
//! skills: the built-ins of one binary never move.
//!
//! [`ToolListSink`] is the seam: whatever wraps the live stream on the MCP
//! side (see the service crate's `RmcpListSink` in `mcp.rs`) is
//! `Send + Sync + 'static`, so an entry left behind after its stream ended
//! would pin a dead peer. [`Subscriber`] is the RAII guard that prevents
//! that: `listen` holds one for the life of the stream and dropping it
//! removes the entry, however the stream ended.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::read_limit::Limit;
use crate::scope::Scope;

/// One place a list-changed notification can be sent: in the daemon, a
/// `subscriptions/listen` stream (`crate::mcp` wraps rmcp's sink in it).
/// A trait so the engine, which owns the registry, never names the MCP crate.
#[async_trait::async_trait]
pub trait ToolListSink: Send + Sync + std::fmt::Debug {
    /// Announce that the tool list moved, and say how it went.
    async fn notify_tool_list_changed(&self) -> SinkDelivery;

    /// Announce that the resource list moved (here: the skills this
    /// subscriber is served), and say how it went.
    async fn notify_resource_list_changed(&self) -> SinkDelivery;
}

/// How one announcement went, in the terms the registry acts on.
#[derive(Debug)]
pub enum SinkDelivery {
    /// Sent.
    Delivered,
    /// The stream has ended: the registry drops the sink.
    Closed,
    /// The subscriber did not ask for the category.
    NotAccepted,
    /// Anything else, with the error's own text for the log line.
    Failed(String),
}

/// Which list a notification announces.
#[derive(Debug, Clone, Copy)]
enum ListKind {
    Tools,
    Resources,
}

impl ListKind {
    fn category(self) -> &'static str {
        match self {
            ListKind::Tools => "tools",
            ListKind::Resources => "resources",
        }
    }
}

/// The longest one notification may take to send before the registry gives
/// up on it and moves on to the next subscriber. A send that times out is
/// logged like a failed one and the entry stays, so the next announcement
/// tries again.
pub const SINK_SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// A caller's scope and a read limit: whose skill list is computed, as
/// `Engine::served_skills` for `scope` inside `limit`, the rule the serving
/// surface answers `skills/list` by.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillReader {
    pub scope: Scope,
    /// The read limit to compute under; `None` for a session that is not
    /// limited.
    pub limit: Option<Limit>,
}

impl From<Scope> for SkillReader {
    fn from(scope: Scope) -> SkillReader {
        SkillReader { scope, limit: None }
    }
}

/// Where a subscriber's audience comes from when it can change while the
/// stream is open: the MCP side derives it again from the session (its
/// leases, its run, the extension) every time the list is computed, so a
/// run that ends or a lease that is revoked takes effect at the next
/// announce. A trait so the engine never names the MCP crate.
#[async_trait::async_trait]
pub trait AudienceSource: Send + Sync + std::fmt::Debug {
    /// The audience as of now. Never [`SkillAudience::Live`].
    async fn audience(&self) -> SkillAudience;
}

/// What a subscriber's skill list is made of.
#[derive(Debug, Clone)]
pub enum SkillAudience {
    /// The built-ins only: an agent outside its run, or any caller while the
    /// skills extension is off. Its list never moves, so it is never told.
    BuiltInsOnly,
    /// The skills [`SkillReader`] is served.
    Reader(SkillReader),
    /// Whatever the source answers each time the list is computed.
    Live(Arc<dyn AudienceSource>),
}

impl From<Scope> for SkillAudience {
    fn from(scope: Scope) -> SkillAudience {
        SkillAudience::Reader(scope.into())
    }
}

impl From<SkillReader> for SkillAudience {
    fn from(reader: SkillReader) -> SkillAudience {
        SkillAudience::Reader(reader)
    }
}

/// What a registered entry's skill list is computed for.
#[derive(Debug, Clone)]
pub enum SkillSubject {
    /// A fixed reader. When its limit is pinned, `readable` holds the
    /// domains it could read when it subscribed, and every other domain is
    /// hidden when the list is computed, so a domain registered or renamed
    /// later never enters its list.
    Reader {
        /// Boxed: a reader carries its whole read limit.
        reader: Box<SkillReader>,
        readable: Option<std::collections::BTreeSet<String>>,
    },
    /// An audience derived again at every compute.
    Live(Arc<dyn AudienceSource>),
}

impl From<SkillReader> for SkillSubject {
    fn from(reader: SkillReader) -> SkillSubject {
        SkillSubject::Reader {
            reader: Box::new(reader),
            readable: None,
        }
    }
}

impl From<Scope> for SkillSubject {
    fn from(scope: Scope) -> SkillSubject {
        SkillReader::from(scope).into()
    }
}

/// One registered stream.
#[derive(Debug, Clone)]
struct Entry {
    id: u64,
    sink: Arc<dyn ToolListSink>,
    /// What the entry is told about skills for; `None` for an entry that is
    /// never told about skills.
    skills: Option<SkillEntry>,
}

/// The skill side of an entry.
#[derive(Debug, Clone)]
struct SkillEntry {
    subject: SkillSubject,
    /// The fingerprint of the skill list it was last served (`None` until
    /// one could be read).
    recorded: Option<String>,
    /// Whether the registration recorded its first list yet. An announce
    /// leaves an entry that is not seeded alone: its seed is read after the
    /// entry is in place, in its own announce turn, so it already holds
    /// every change committed before it.
    seeded: bool,
}

/// Every open `subscriptions/listen` stream, keyed by a registration id this
/// type hands out.
///
/// Registration is unconditional: `listen` records the sink whatever
/// categories the filter asked for, and rmcp applies the accepted filter on
/// send (`service/server.rs:180-215`). So a stream that subscribed to
/// resources only is held here too and simply declines a tools notification.
///
/// A plain `std` mutex on purpose: the critical section only ever clones,
/// compares or drops entries and never awaits. Sending is done on clones
/// taken outside the lock, so a send never holds the registry. Sends go out
/// one after the other, and each is given at most [`SINK_SEND_TIMEOUT`], so
/// a slow or wedged peer delays the caller (a `configure`, a sync, a
/// provisioning decision) and the subscribers after it by that much at most,
/// once per announcement.
#[derive(Debug, Default)]
pub struct ListSubscribers {
    sinks: std::sync::Mutex<Vec<Entry>>,
    next_id: AtomicU64,
    /// Held by `Engine::announce_skills_changed` across its compute and its
    /// record, so two announces never interleave them: one that computed an
    /// older list can no longer write it back over a newer one.
    announcing: tokio::sync::Mutex<()>,
    /// The skill folders' stamp at the last full sync (`Engine::sync_with`),
    /// so a sync that found them as they were re-reads no skill.
    folder_stamp: std::sync::Mutex<Option<u64>>,
    /// The committed changes the skill watch has not looked at yet
    /// (`Engine::watch_skill_changes`), kept only while somebody listens.
    pending: std::sync::Mutex<Vec<crate::changes::Change>>,
    /// Wakes the skill watch. Shared with its task, which holds no handle on
    /// the registry, so dropping the engine wakes it to end.
    wake: Arc<tokio::sync::Notify>,
    /// Whether the skill watch task runs.
    watching: std::sync::atomic::AtomicBool,
}

impl Drop for ListSubscribers {
    fn drop(&mut self) {
        // The skill watch waits on `wake`; it finds the engine gone and ends.
        self.wake.notify_one();
    }
}

impl ListSubscribers {
    /// Record `sink` and return the guard that removes it again. An entry
    /// registered this way has no scope and is never told about skills.
    ///
    /// An associated function rather than a method because the guard has to
    /// own a handle on the registry, and the engine is what holds the `Arc`.
    pub fn register(registry: &Arc<Self>, sink: Arc<dyn ToolListSink>) -> Subscriber {
        Self::insert(registry, sink, None)
    }

    /// Record `sink` with `subject` and `skills`, the fingerprint of the
    /// skill list it is served now (`None` when it could not be read: the
    /// next announce records one and tells it), and return the guard that
    /// removes it again.
    pub fn register_scoped(
        registry: &Arc<Self>,
        sink: Arc<dyn ToolListSink>,
        subject: impl Into<SkillSubject>,
        skills: Option<String>,
    ) -> Subscriber {
        Self::insert(
            registry,
            sink,
            Some(SkillEntry {
                subject: subject.into(),
                recorded: skills,
                seeded: true,
            }),
        )
    }

    /// Record `sink` with `subject` and no list yet, and return the guard
    /// that removes it again. An announce leaves it alone until
    /// [`ListSubscribers::seed`] records its first list. Held by
    /// `McpServer::listen` (through `Engine::register_list_sink`) for
    /// exactly as long as the stream is open.
    pub fn register_seeding(
        registry: &Arc<Self>,
        sink: Arc<dyn ToolListSink>,
        subject: SkillSubject,
    ) -> Subscriber {
        Self::insert(
            registry,
            sink,
            Some(SkillEntry {
                subject,
                recorded: None,
                seeded: false,
            }),
        )
    }

    /// Record `fingerprint` as the first list of entry `id`, from now on
    /// compared by every announce. The caller holds
    /// [`ListSubscribers::announce_turn`] across the compute and this call.
    pub fn seed(&self, id: u64, fingerprint: Option<String>) {
        let mut sinks = self.sinks.lock().unwrap();
        if let Some(entry) = sinks
            .iter_mut()
            .find(|e| e.id == id)
            .and_then(|e| e.skills.as_mut())
        {
            entry.recorded = fingerprint;
            entry.seeded = true;
        }
    }

    fn insert(
        registry: &Arc<Self>,
        sink: Arc<dyn ToolListSink>,
        skills: Option<SkillEntry>,
    ) -> Subscriber {
        let id = registry.next_id.fetch_add(1, Ordering::Relaxed);
        registry
            .sinks
            .lock()
            .unwrap()
            .push(Entry { id, sink, skills });
        Subscriber {
            registry: registry.clone(),
            id,
        }
    }

    /// How many streams are currently listening. Only used by tests and by the
    /// debug log line in `listen`.
    pub fn len(&self) -> usize {
        self.sinks.lock().unwrap().len()
    }

    /// How many entries are listening with their first list recorded: a
    /// registration that is still reading its seed is not counted. Only
    /// used by tests, which wait for it before they change a skill.
    pub fn seeded_len(&self) -> usize {
        self.sinks
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.skills.as_ref().is_none_or(|skills| skills.seeded))
            .count()
    }

    /// Whether nobody is listening.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Each scoped entry with its id and subject, for the engine to
    /// recompute its skill list. Clones taken under the lock.
    pub fn scoped(&self) -> Vec<(u64, SkillSubject)> {
        self.sinks
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| {
                e.skills
                    .as_ref()
                    .map(|skills| (e.id, skills.subject.clone()))
            })
            .collect()
    }

    /// Whether any entry is told about skills. Cheap: no clone.
    pub fn has_scoped(&self) -> bool {
        self.sinks
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.skills.is_some())
    }

    /// Record `fingerprint` for entry `id`, and answer whether it differs from
    /// the one recorded before. `false` for an entry that has gone, was
    /// never scoped or is not seeded yet. An entry with no fingerprint yet
    /// (its seed could not be read) records it and answers `true`: one
    /// needless re-list is cheaper than a missed change.
    ///
    /// The fingerprint was computed before the lock is taken here, so the
    /// caller holds [`ListSubscribers::announce_turn`] across the compute and
    /// this call, and two announces cannot write their lists in the wrong
    /// order.
    pub fn skills_moved(&self, id: u64, fingerprint: String) -> bool {
        let mut sinks = self.sinks.lock().unwrap();
        let Some(entry) = sinks
            .iter_mut()
            .find(|e| e.id == id)
            .and_then(|e| e.skills.as_mut())
            .filter(|entry| entry.seeded)
        else {
            return false;
        };
        if entry.recorded.as_deref() == Some(fingerprint.as_str()) {
            return false;
        }
        entry.recorded = Some(fingerprint);
        true
    }

    /// Wait for the turn to announce a skill change, and hold it for as long
    /// as the guard lives. See [`ListSubscribers::skills_moved`].
    pub async fn announce_turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.announcing.lock().await
    }

    /// Record `stamp`, the skill folders' stamp at a full sync, and answer
    /// whether it differs from the one recorded at the sync before (`true`
    /// the first time).
    pub fn folder_stamp_moved(&self, stamp: u64) -> bool {
        let mut recorded = self.folder_stamp.lock().unwrap();
        let moved = *recorded != Some(stamp);
        *recorded = Some(stamp);
        moved
    }

    /// Hand `change`, a change the store just committed, to the skill watch,
    /// when anybody is told about skills. Never awaits: called from
    /// `Engine::announce`, which runs under writers' locks.
    pub fn note_change(&self, change: &crate::changes::Change) {
        if !self.has_scoped() {
            return;
        }
        self.pending.lock().unwrap().push(change.clone());
        self.wake.notify_one();
    }

    /// The changes noted since the last call, oldest first.
    pub fn take_changes(&self) -> Vec<crate::changes::Change> {
        std::mem::take(&mut *self.pending.lock().unwrap())
    }

    /// Mark the skill watch as running; `true` only for the first caller,
    /// which starts it.
    pub fn start_watch(&self) -> bool {
        !self.watching.swap(true, Ordering::SeqCst)
    }

    /// What wakes the skill watch.
    pub fn wake(&self) -> Arc<tokio::sync::Notify> {
        self.wake.clone()
    }

    /// Announce that `tools/list` now answers differently, to every open
    /// stream and to nobody else.
    ///
    /// A peer that has gone away since it subscribed is dropped rather than
    /// retried: a closed stream reports [`SinkDelivery::Closed`], and the
    /// guard normally removes such an entry already, so this is the belt to
    /// that braces.
    ///
    /// [`SinkDelivery::NotAccepted`] is not a failure at all: it is what a
    /// live stream that subscribed to other categories answers, which is the
    /// ordinary outcome for every sink here that did not ask for tools. It
    /// stays registered - its other categories are still live - and is not
    /// worth a word of alarm. [`SinkDelivery::Failed`] is a live peer's
    /// transport trouble and is logged, also without unregistering, so the
    /// next flip tries again.
    pub async fn notify_tool_list_changed(&self) {
        let current: Vec<(u64, Arc<dyn ToolListSink>)> = self
            .sinks
            .lock()
            .unwrap()
            .iter()
            .map(|e| (e.id, e.sink.clone()))
            .collect();
        self.deliver(current, ListKind::Tools).await;
    }

    /// Send `notifications/resources/list_changed` to the entries `ids`
    /// names, under the same drop and keep rules as
    /// [`ListSubscribers::notify_tool_list_changed`]. An id that has gone
    /// since is skipped.
    pub async fn notify_resource_list_changed(&self, ids: &[u64]) {
        let current: Vec<(u64, Arc<dyn ToolListSink>)> = self
            .sinks
            .lock()
            .unwrap()
            .iter()
            .filter(|e| ids.contains(&e.id))
            .map(|e| (e.id, e.sink.clone()))
            .collect();
        self.deliver(current, ListKind::Resources).await;
    }

    /// Send one notification of `kind` to each of `targets`, cloned out of
    /// the lock, each send cut off after [`SINK_SEND_TIMEOUT`], and drop the
    /// entries whose stream has closed.
    async fn deliver(&self, targets: Vec<(u64, Arc<dyn ToolListSink>)>, kind: ListKind) {
        let mut closed: Vec<u64> = Vec::new();
        for (id, sink) in targets {
            let send = async {
                match kind {
                    ListKind::Tools => sink.notify_tool_list_changed().await,
                    ListKind::Resources => sink.notify_resource_list_changed().await,
                }
            };
            let delivery = tokio::time::timeout(SINK_SEND_TIMEOUT, send)
                .await
                .unwrap_or_else(|_| {
                    SinkDelivery::Failed(format!(
                        "no answer within {} s",
                        SINK_SEND_TIMEOUT.as_secs()
                    ))
                });
            match delivery {
                SinkDelivery::Delivered => {}
                SinkDelivery::Closed => closed.push(id),
                SinkDelivery::NotAccepted => {
                    tracing::debug!(
                        subscription = id,
                        category = kind.category(),
                        "subscriber did not ask for this category"
                    );
                }
                SinkDelivery::Failed(e) => {
                    tracing::debug!(
                        error = %e,
                        category = kind.category(),
                        "list_changed could not be delivered"
                    );
                }
            }
        }
        if !closed.is_empty() {
            self.sinks
                .lock()
                .unwrap()
                .retain(|e| !closed.contains(&e.id));
        }
    }
}

/// One registered subscription stream. Dropping it unregisters the sink, so a
/// stream that ended - cancelled, dropped, or its connection lost - leaves no
/// dead peer behind in the registry.
#[derive(Debug)]
pub struct Subscriber {
    registry: Arc<ListSubscribers>,
    id: u64,
}

impl Subscriber {
    /// The registration id of this stream's entry.
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        self.registry
            .sinks
            .lock()
            .unwrap()
            .retain(|e| e.id != self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A peer that never answers.
    #[derive(Debug)]
    struct Stalled;

    #[async_trait::async_trait]
    impl ToolListSink for Stalled {
        async fn notify_tool_list_changed(&self) -> SinkDelivery {
            std::future::pending().await
        }
        async fn notify_resource_list_changed(&self) -> SinkDelivery {
            std::future::pending().await
        }
    }

    #[derive(Debug, Default)]
    struct Counting(AtomicUsize);

    #[async_trait::async_trait]
    impl ToolListSink for Counting {
        async fn notify_tool_list_changed(&self) -> SinkDelivery {
            self.0.fetch_add(1, Ordering::SeqCst);
            SinkDelivery::Delivered
        }
        async fn notify_resource_list_changed(&self) -> SinkDelivery {
            self.0.fetch_add(1, Ordering::SeqCst);
            SinkDelivery::Delivered
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_peer_holds_up_the_others_for_the_send_timeout_at_most() {
        let registry = Arc::new(ListSubscribers::default());
        let _stalled = ListSubscribers::register(&registry, Arc::new(Stalled));
        let counting = Arc::new(Counting::default());
        let _counting = ListSubscribers::register(&registry, counting.clone());
        let started = tokio::time::Instant::now();
        registry.notify_tool_list_changed().await;
        assert_eq!(counting.0.load(Ordering::SeqCst), 1);
        assert!(started.elapsed() <= SINK_SEND_TIMEOUT + Duration::from_millis(10));
        assert_eq!(registry.len(), 2, "a timed-out peer stays registered");
    }
}
