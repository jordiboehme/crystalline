//! The PostgreSQL-backed [`Store`] implementation.
//!
//! This is the parallel of [`crate::turso`], selected at runtime by the
//! `database` config block. It uses sqlx's runtime query API (never the
//! compile-time macros) so no live database is needed at build time and the
//! trait object stays object-safe, plus the `pgvector` crate for the chunk
//! embeddings. The design choices are recorded in `research/postgresql.md`; the
//! load-bearing ones:
//!
//! - Temporal columns are TEXT ISO strings and `metadata` is JSONB, so the
//!   canonical current filter and every lexical comparison are byte-identical to
//!   Turso and the shared parity suite ports directly.
//! - Every text sort key carries an explicit `COLLATE "C"`, and no `ORDER BY`
//!   here is positional. Turso sorts TEXT byte-wise; a Postgres database created
//!   under a locale collation does not (`Beta.md` sorts after `alpha.md`, and
//!   `multi_word` before `multi-word`), so an unpinned text `ORDER BY` returns
//!   the same rows in a different order on the two backends - and several
//!   callers cap the result, so a different order is a different answer. A
//!   positional key cannot carry a collation, so a compound select is wrapped in
//!   a subselect and its keys named. `every_text_order_by_is_collation_pinned`
//!   in this module's tests enforces both halves against the source of this file
//!   and of `search`.
//! - Full-text search is the same LIKE-candidate scan plus the identical Rust
//!   weighted scorer Turso uses (see `search`), not tsvector, so hybrid
//!   ranking and every search test match across backends. `store_info().fts_mode`
//!   is `CandidateScan` on both.
//! - Transactions pin one pool connection in `begin()` and route every statement
//!   to it until `commit()`/`rollback()`. Because the engine serializes all store
//!   access behind one mutex, this reproduces Turso's single-connection model and
//!   gives the CAS the same atomicity.
//! - Unlike Turso's unenforced `F32_BLOB`, pgvector enforces the `chunk.embedding`
//!   column's declared width at insert. `store_embeddings_in` resizes the
//!   column of the chunk table it writes to the active provider's `dims` on the
//!   fly (see `ensure_embedding_width`, which keeps the width per table), so any
//!   provider works on either backend; a dims change already invalidates every
//!   stored vector through the existing staleness machinery, so the resize rides
//!   that invalidation instead of adding a new one.
//! - `ensure_embedding_width`'s `ALTER TABLE ... TYPE vector({dims})` changes the
//!   `chunk.embedding` column's typmod, which is encoded in the row description
//!   of any sqlx-cached prepared statement whose result row includes that raw
//!   column. The pool has multiple connections; the ALTER only clears the plan
//!   cache of the one connection that ran it (`clear_cached_statements` in
//!   `ensure_embedding_width`), so any other pooled connection with a stale plan
//!   still cached raises Postgres's "cached plan must not change result type" on
//!   its next use. Three statements in this module return that raw column and
//!   are therefore the ones exposed to the hazard: `replace_chunks`' and
//!   `replace_reflection_chunks`' carry SELECTs and `lead_vectors`' SELECT.
//!   Nothing in `search` is - an expression over the column (the `<=>`
//!   distance operator, which yields `float8`) or a statement that only binds
//!   a vector parameter is unaffected and stays cached. Any statement added
//!   later that selects a raw `embedding` column joins that list and needs the
//!   same treatment.
//!
//!   The fix is `.persistent(false)` on each of those three statements: sqlx
//!   runs them as Postgres's unnamed prepared statement and never caches them,
//!   so whichever pooled connection runs one next plans it against the column
//!   as it is now. On sqlx 0.9.0 this flag failed with "unnamed prepared
//!   statement does not exist", because the driver's catalog lookup of a
//!   custom type's OID (pgvector's `vector`) destroyed the unnamed statement
//!   before it ran; sqlx 0.9.1 re-parses the statement after that lookup
//!   (sqlx#4361). Reproduced against a live
//!   database on 2026-11-22: the same three-statement change failed 231
//!   tests of this crate's parity suite on 0.9.0 and passed all of them on
//!   0.9.1, while 0.9.1 with no fix at all still failed
//!   `lead_vectors_on_read_connections_survive_a_width_flip_parity` with
//!   "cached plan must not change result type". Until 0.9.1 a counter folded
//!   into the SQL text of the three statements rotated their cache key on
//!   every resize instead. Retrying a failed statement in place is no
//!   alternative: the carry SELECTs run inside `sync`'s explicit transaction
//!   (the raw `BEGIN` in `begin()`), and Postgres aborts a transaction block
//!   on any error raised inside it, so a retry fails again with "current
//!   transaction is aborted".

#[cfg(feature = "rds-iam")]
mod iam;
mod migrations;
mod owner;
mod search;
pub(crate) mod session;

pub use migrations::{
    INDEX_SET, INSTANCE_TABLES, LockedRun, Migration, MigrationSet, SEARCH_EXTENSION, SEARCH_INDEX,
    SearchIndex, WIPE_TABLES, apply_locked_set,
};
pub use owner::{
    Acquired, ConfigDoc, EXIT_MARGIN, FENCE_DETECT_MAX, FenceState, GRACE, LOCK_IDLE_TIMEOUT,
    LOCK_STATEMENT_TIMEOUT, OwnerIdentity, OwnerRow, OwnerTimings, PROBE_PERIOD, PROBE_RETRIES,
    PROBE_TIMEOUT, PgOwner, ProbeAction, ProbeOutcome, ProbeState, SIDE_STATEMENT_TIMEOUT,
    STANDBY_POLL, SecretRow, SecretSummary, SecretTable, SideChannel, StandbyStatus,
    TERMINATE_WAIT_MS, TIMING_SCALE_ENV, TakeoverReport, VAULT_TIMEOUT, count_sealed_secrets,
    probe_owner, read_config_document, read_owner_row, timing_scale,
};
pub use session::{
    IamSettings, IamState, OwnerFence, PgRole, PgSessionOptions, PgTarget, application_name,
    connect_one, iam_states, lock_key, owner_key, stays_on_this_machine, weak_tls_warning,
};

/// The RDS IAM test seam: a fixed token for one database user.
#[cfg(all(feature = "rds-iam", any(test, feature = "testing")))]
#[doc(hidden)]
pub use iam::testing as iam_testing;

/// The search statements the plan registry (`tests/it/plans.rs`) reads, reachable
/// from outside the crate and from nowhere else in it. `search` is a private
/// submodule, so without this the registry would hold a second copy of each
/// statement, and a copy is a thing that can be right about SQL nobody runs.
/// [`DEFAULT_MIN_SIMILARITY`] is re-exported the same way, for the same
/// reason: the cross-backend parity test in `tests/it/store.rs` reads it rather
/// than holding a second copy of the number.
#[doc(hidden)]
pub use search::{
    DEFAULT_MIN_SIMILARITY, filter_only_sql, lexical_candidate_sql, node_hydrate_sql,
    search_term_clause, semantic_hydrate_sql, semantic_phase1_sql,
};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use crystalline_core::metrics::{self, DbSystem, Pool, PoolUse, PoolWatch};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgArguments, PgPoolOptions, PgRow};
use sqlx::query::Query;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, Postgres, Row};
use tokio::sync::{Mutex as TokioMutex, MutexGuard};

use crate::alias::{AliasMap, query_uses_tags};
use crate::error::{IndexError, Result};
use crate::reader::{
    CoverageCache, CoverageGuard, READ_POOL_SIZE, ReadPool, ReaderBackend, read_connections_enabled,
};
use crate::store::ReadStore;
use crate::store::WorkClaim;
use crate::store::{
    AssetTable, AttachmentRow, BrowseLevel, ChunkJob, ChunkTable, CitedEngram, ContentMention,
    ContradictionRow, CoverageGroup, DerivedRow, DerivedRows, DomainHost, DomainId, DomainKind,
    DomainStats, EdgeKind, EmbeddingCoverage, EmbeddingRow, EngramDescriptor, EngramId,
    EngramRecord, EngramSummary, FileStamp, FtsMode, GraphSlice, HostClaim, HostMove, InboundHit,
    InboundPage, InboundQuery, InboundRef, LINKS_TO, LeadVector, LinkRecord, NamedCount, NewChunk,
    NewReflectionChunk, OBSERVATION_VECTOR_CHUNK, ObservationRecord, ObservationVector,
    OutboundRef, Page, RebuildKind, RecentFilter, ReferenceCandidates, ReflectionCovered,
    ReflectionDismissal, ReflectionReconcile, ReflectionRow, ReflectionStamp, RelationRecord,
    ScoredPair, SearchHit, SearchMode, SearchQuery, SectionVector, SpellingPlan, Store, StoreInfo,
    StoredEngram, Tx, TxKey, Vocabulary, already_stored, build_vocabulary, changed_spellings,
    count_references_to_sql, domain_url_needles, folder_slash, in_transaction, names_a_domain_url,
    page_window, reference_match, referencing_domains_sql, rename_onto_taken_row,
    reset_spelled_references_sql, resolve_references_to_sql, resolve_spelled_references_sql,
    spelled_references_sql, spelling_plan,
};
use crate::store::{
    AutomationLease, AutomationRun, LeaseClaim, LeaseHolder, usage_from_cell, usage_to_cell,
};
use crate::sweep::{SpelledRef, UnresolvedRef};

/// `$from` through `$(from + count - 1)`, comma separated: an `IN` list's
/// placeholders.
fn placeholders(from: usize, count: usize) -> String {
    (from..from + count)
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Give `spelling` to domain `id` as its own name, taking it from any domain
/// that held it as a canonical name or alias: local names win.
async fn claim_own_spelling(conn: &mut PgConnection, spelling: &str, id: DomainId) -> Result<()> {
    sqlx::query(
        "INSERT INTO domain_spelling(spelling, domain_id) VALUES($1, $2) \
         ON CONFLICT(spelling) DO UPDATE SET domain_id=EXCLUDED.domain_id",
    )
    .bind(spelling)
    .bind(id.0)
    .execute(&mut *conn)
    .await
    .map_err(IndexError::from)?;
    Ok(())
}

/// [`claim_own_spelling`] for a renamed row. When another domain held the
/// spelling, the references bound through it pointed at that domain, so they
/// are unbound here for the next resolve pass: the spelling table changes
/// under them in this call, and no later diff would see it.
async fn take_spelling_for_rename(
    conn: &mut PgConnection,
    spelling: &str,
    id: DomainId,
) -> Result<()> {
    let holder: Option<(i64,)> =
        sqlx::query_as("SELECT domain_id FROM domain_spelling WHERE spelling=$1")
            .bind(spelling)
            .fetch_optional(&mut *conn)
            .await
            .map_err(IndexError::from)?;
    if holder.is_some_and(|(h,)| h != id.0) {
        let list = placeholders(1, 1);
        for table in ["relation", "link"] {
            let sql = reset_spelled_references_sql(table, &list);
            sqlx::query(AssertSqlSafe(sql.as_str()))
                .bind(spelling)
                .execute(&mut *conn)
                .await
                .map_err(IndexError::from)?;
        }
    }
    claim_own_spelling(conn, spelling, id).await
}

/// Unlock the work claim `id` on its own session and give the connection
/// back to the pool. When the unlock fails or finds nothing held, the
/// connection is closed instead, so a session that might still hold the lock
/// never serves another statement.
pub(crate) async fn release_work_claim(mut conn: PoolConnection<Postgres>, id: i64) {
    let unlocked = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(id)
        .fetch_one(&mut *conn)
        .await;
    match unlocked {
        Ok(true) => drop(conn),
        Ok(false) => {
            tracing::warn!("a work claim was not held at its release; closing its session");
            drop(conn.detach());
        }
        Err(e) => {
            tracing::warn!("could not release a work claim, closing its session: {e}");
            drop(conn.detach());
        }
    }
}

/// A PostgreSQL-backed store. Open one with [`PostgresStore::open`].
pub struct PostgresStore {
    pool: PgPool,
    // The pinned transaction connection, set by `begin()` and cleared by
    // `commit()`/`rollback()`. Every statement routes to it while it is present;
    // the engine mutex serializes access so there is never contention.
    tx: TokioMutex<Option<PoolConnection<Postgres>>>,
    // Set when a `Tx` was dropped unsettled while `tx` was locked, so its
    // transaction could not be taken out there and then: whatever `tx` holds
    // is that dead transaction, rolled back by the next `begin` or statement
    // (`settle_abandoned`).
    abandoned: AtomicBool,
    // A sanitized `host:port/dbname`, never the credentials. `None` when the
    // url is not clean enough to show any part of it.
    db_path: Option<String>,
    // What tells this store apart from another, never shown
    // ([`database_key`]).
    db_key: Option<String>,
    schema_version: i64,
    // The schema this store operates in, when scoped (test isolation). `None`
    // uses the connection's default search_path.
    schema: Option<String>,
    // Tag name to id, to avoid re-interning tags during a sync. Cleared on
    // rollback and wipe so a rolled-back tag id is never served stale.
    tag_cache: Mutex<HashMap<String, i64>>,
    // The `embedding` column width last confirmed by this store, per chunk
    // table, so a same-width `store_embeddings_in` call skips the catalog
    // lookup. Absent until the first call on that table; set by
    // `ensure_embedding_width`, never by wipe (wiping rows never changes the
    // column type).
    embedding_width: Mutex<HashMap<ChunkTable, i64>>,
    // The last computed embedding coverage snapshot per chunk table, shared by
    // effective_mode, the search staleness gate and CLI status so they issue
    // one aggregate scan, not three. A table with no entry recomputes on its
    // next read. Interior mutability with the same std::sync discipline as
    // tag_cache: the guard is taken in a tight scope and never held across an
    // await (clippy::await_holding_lock).
    //
    // Invalidated (cleared, every table at once) by exactly the Store methods
    // that can change a chunk's embedding state, derived from the trait:
    // store_embeddings_in (writes embeddings), prune_embeddings_except_in
    // (clears them), replace_chunks (deletes and reinserts an engram's chunks),
    // delete_engram (deletes an engram's chunks), clear_domain (deletes a
    // domain's chunks), wipe (deletes every chunk) and rollback (reverts any of
    // the above that ran inside the transaction). upsert_engram,
    // upsert_engram_checked and rename_engram never touch the chunk table, so
    // they are not invalidators.
    //
    // Shared with the read connections, which fill it too; see
    // `CoverageCache` for when a fill is kept.
    coverage: Arc<CoverageCache>,
    // `Some` on a read connection: the cache generation it saw before its
    // read transaction began. `None` on the writer.
    reader_generation: Option<AtomicU64>,
    // The read connections beside this writer: a pool of their own with
    // read-only sessions. `None` on a reader and with read connections off.
    readers: Option<Arc<ReadPool<PostgresStore>>>,
    // Held by the writer while RDS IAM sign-in is on: the signer keeps
    // giving new tokens to this store's pools while it lives, and drops them
    // once it is gone. `None` on a reader and without IAM.
    #[cfg_attr(not(feature = "rds-iam"), allow(dead_code))]
    iam_alive: Option<Arc<()>>,
    // Count the connections of this writer's pool and of its readers' pool
    // for the metrics while this store lives. Empty on a reader and with
    // metrics off.
    counted: Vec<CountedPool>,
}

/// Counts the open connections of a pool for the metrics until it is dropped.
///
/// The metrics are read on a thread of their own, which must never be the one
/// that drops the last handle on a pool. So what is read there is a slot, and
/// this empties the slot when it goes.
struct CountedPool {
    slot: Arc<Mutex<Option<PgPool>>>,
    _watch: PoolWatch,
}

impl CountedPool {
    /// `None` while metrics are off.
    fn new(which: Pool, pool: &PgPool) -> Option<CountedPool> {
        if !metrics::on() {
            return None;
        }
        let slot = Arc::new(Mutex::new(Some(pool.clone())));
        let seen = Arc::downgrade(&slot);
        let read = move || seen.upgrade().map_or((0, 0), |slot| idle_and_used(&slot));
        Some(CountedPool {
            slot,
            _watch: metrics::watch_pool(which, DbSystem::Postgres, Box::new(read)),
        })
    }
}

impl Drop for CountedPool {
    fn drop(&mut self) {
        let _pool = self.slot.lock().unwrap_or_else(|p| p.into_inner()).take();
    }
}

/// The idle and the used connections of the pool in `slot`, none once it is
/// empty. Neither number waits for the pool.
fn idle_and_used(slot: &Mutex<Option<PgPool>>) -> (u32, u32) {
    let pool = slot.lock().unwrap_or_else(|p| p.into_inner());
    pool.as_ref().map_or((0, 0), |pool| {
        let open = pool.size();
        let idle = u32::try_from(pool.num_idle()).unwrap_or(u32::MAX).min(open);
        (idle, open - idle)
    })
}

/// The read connections of a writer: their pool, for the IAM signer and the
/// metrics, and the stores that use it.
struct ReadConnections {
    pool: PgPool,
    slots: ReadPool<PostgresStore>,
}

/// A target with no IAM sign-in, for the opens that take a bare URL.
fn plain_target(url: &str, schema: Option<&str>) -> PgTarget {
    PgTarget {
        url: url.to_string(),
        schema: schema.map(str::to_string),
        iam: None,
    }
}

/// A connection handle for one store method: either the pinned transaction
/// connection (holding the tx mutex for the method's duration) or a connection
/// borrowed from the pool for autocommit statements. Either way a single method
/// runs all its statements on one connection, reproducing Turso's model.
enum Conn<'a> {
    Pinned(MutexGuard<'a, Option<PoolConnection<Postgres>>>),
    Owned {
        conn: PoolConnection<Postgres>,
        /// Ends with the handle. `None` while metrics are off.
        _used: Option<PoolUse>,
    },
}

impl Conn<'_> {
    fn as_mut(&mut self) -> &mut PgConnection {
        match self {
            Conn::Pinned(g) => g.as_mut().expect("pinned connection present"),
            Conn::Owned { conn, .. } => conn,
        }
    }
}

/// How long [`ScratchSchema`]'s drop waits for the cleanup before it gives up.
/// A schema another connection still holds a lock on would otherwise hang the
/// test that dropped it.
const SCRATCH_DROP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A test-only Postgres schema that is dropped when the guard goes out of
/// scope, even when the test panics or fails an assertion halfway.
///
/// Declare it before every store opened in it, so it drops last. The drop runs
/// on a thread of its own with its own runtime (a test's runtime may be the
/// one that is unwinding or blocked), bounded by a timeout: a cleanup that
/// fails or times out is printed to stderr and given up on, never retried and never
/// allowed to hang the test.
#[doc(hidden)]
pub struct ScratchSchema {
    url: String,
    schema: String,
}

impl ScratchSchema {
    /// A distinct schema name for `url`, `prefix` first, salted so a recycled
    /// pid never adopts a schema a crashed run left behind. The schema itself
    /// is created by the first [`PostgresStore::open_in_schema`] on its name.
    pub fn new(url: &str, prefix: &str) -> ScratchSchema {
        use std::hash::{BuildHasher, RandomState};
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        ScratchSchema {
            url: url.to_string(),
            schema: format!(
                "{prefix}_{}_{n}_{:x}",
                std::process::id(),
                RandomState::new().hash_one(n)
            ),
        }
    }

    /// The schema's name, for [`PostgresStore::open_in_schema`].
    pub fn name(&self) -> &str {
        &self.schema
    }

    /// The database URL the schema lives in.
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// Drops the schema on a thread of its own, waiting at most
/// [`SCRATCH_DROP_TIMEOUT`].
///
/// A connection still held by a background task of the test (an engine's tick,
/// a spawned writer) can keep a lock on the schema, so `DROP SCHEMA` waits for
/// it. After the 30 s the drop logs to stderr and gives up, and the schema is
/// left behind.
impl Drop for ScratchSchema {
    fn drop(&mut self) {
        let (url, schema) = (self.url.clone(), self.schema.clone());
        let cleanup = std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => {
                    crystalline_core::say_err!(
                        "could not drop the scratch schema {schema}: no runtime: {e}"
                    );
                    return;
                }
            };
            // The timeout is built inside the future: it needs the runtime's
            // timer, which exists only once `block_on` runs.
            let dropped = runtime.block_on(async {
                tokio::time::timeout(SCRATCH_DROP_TIMEOUT, async {
                    PostgresStore::open_in_schema(&url, &schema)
                        .await?
                        .drop_schema()
                        .await
                })
                .await
            });
            match dropped {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    crystalline_core::say_err!("could not drop the scratch schema {schema}: {e}")
                }
                Err(_) => crystalline_core::say_err!(
                    "gave up dropping the scratch schema {schema}: timed out"
                ),
            }
        });
        let _ = cleanup.join();
    }
}

impl PostgresStore {
    /// Open a pool at `url` (validated by the caller) and migrate. Uses the
    /// connection's default search_path. `max_connections` is small: the engine
    /// mutex plus the pinned-connection transaction model means effective write
    /// concurrency is one, matching Turso.
    ///
    /// Beside the writer's pool it opens [`READ_POOL_SIZE`] read connections
    /// of their own (lazily, read-only sessions) unless
    /// `CRYSTALLINE_READ_CONNECTIONS=0` turns them off.
    pub async fn open(url: &str) -> Result<PostgresStore> {
        Self::build_with(
            &plain_target(url, None),
            default_readers(),
            &PgSessionOptions::default(),
        )
        .await
    }

    /// Open a pool at `url`, routing every connection to `schema` (created if
    /// absent) via `search_path`, and migrate into it. The `public` schema stays
    /// on the path so the shared `vector` extension type still resolves. This is
    /// the per-test isolation seam for the parity suite; drop it afterwards with
    /// [`PostgresStore::drop_schema`].
    pub async fn open_in_schema(url: &str, schema: &str) -> Result<PostgresStore> {
        Self::build_with(
            &plain_target(url, Some(schema)),
            default_readers(),
            &PgSessionOptions::default(),
        )
        .await
    }

    /// [`PostgresStore::open_in_schema`] with `readers` read connections,
    /// whatever the environment says; `0` opens none.
    pub async fn open_in_schema_with_readers(
        url: &str,
        schema: &str,
        readers: usize,
    ) -> Result<PostgresStore> {
        Self::build_with(
            &plain_target(url, Some(schema)),
            readers,
            &PgSessionOptions::default(),
        )
        .await
    }

    /// Open a pool at `target` (its URL, in its schema or the database
    /// default) with `readers` read connections, every connection built
    /// with `opts`:
    /// its `application_name`, keepalives and, when `opts` carries a fence,
    /// the fence check on every new connection of either pool. A connect the
    /// fence refuses fails the open, and later fails the statement that
    /// needed the connection.
    ///
    /// The schema itself is created under the migration lock, so two first
    /// opens of one schema do not race on `CREATE SCHEMA`.
    ///
    /// With RDS IAM sign-in on, both pools are registered with the process's
    /// signer, which gives them each new token for as long as this store
    /// (the writer) lives.
    pub async fn build_with(
        target: &PgTarget,
        readers: usize,
        opts: &PgSessionOptions,
    ) -> Result<PostgresStore> {
        let url = target.url.as_str();
        let schema = target.schema.clone();
        let db_path = sanitize_url(url);
        let db_key = database_key(url, schema.as_deref());
        let connect = session::connect_options(target, PgRole::Pool, opts).await?;
        let pool = with_session_setup(
            PgPoolOptions::new()
                .max_connections(crate::error::WRITE_POOL_SIZE)
                .acquire_timeout(crate::error::POOL_ACQUIRE_TIMEOUT),
            schema.clone(),
            PgRole::Pool,
            opts.fence,
            None,
        )
        .connect_with(connect)
        .await
        .map_err(|e| match e {
            // The first connect at start: the database did not answer, which
            // is no busy pool.
            sqlx::Error::PoolTimedOut => IndexError::db(start_connect_timeout(
                url,
                crate::error::POOL_ACQUIRE_TIMEOUT.as_secs(),
            )),
            other => session::with_iam_hint(target, IndexError::from(other)),
        })?;
        let iam_alive = target.iam.as_ref().map(|_| Arc::new(()));
        #[cfg(feature = "rds-iam")]
        if let (Some(iam), Some(alive)) = (&target.iam, &iam_alive) {
            iam::auth_for(iam, &pool.connect_options())?.register(&pool, Arc::downgrade(alive));
        }
        // The lock, the steps and the unlock all run on this one connection,
        // so the session-level migration lock pairs with its release.
        let mut conn = pool.acquire().await.map_err(IndexError::from)?;
        let run = migrations::apply_locked(&mut conn, schema.as_deref()).await;
        if run.tainted {
            drop(conn.detach());
        } else {
            drop(conn);
        }
        let schema_version = run.version?;
        // The text search's trigram index, which needs an extension the
        // migrations cannot count on: built when missing, a warning when it
        // cannot be, never a failed open (see `ensure_search_index`).
        let mut conn = pool.acquire().await.map_err(IndexError::from)?;
        let (_, tainted) =
            migrations::ensure_search_index(&mut conn, migrations::SEARCH_EXTENSION).await;
        if tainted {
            drop(conn.detach());
        } else {
            drop(conn);
        }
        let mut store = PostgresStore {
            pool,
            tx: TokioMutex::new(None),
            abandoned: AtomicBool::new(false),
            db_path,
            db_key,
            schema_version,
            schema,
            tag_cache: Mutex::new(HashMap::new()),
            embedding_width: Mutex::new(HashMap::new()),
            coverage: Arc::new(CoverageCache::default()),
            reader_generation: None,
            readers: None,
            iam_alive,
            counted: Vec::new(),
        };
        store
            .counted
            .extend(CountedPool::new(Pool::Write, &store.pool));
        if readers > 0 {
            let connect = session::connect_options(target, PgRole::Read, opts).await?;
            let read = store.read_pool_at(connect.clone(), readers, opts)?;
            #[cfg(feature = "rds-iam")]
            if let (Some(iam), Some(alive)) = (&target.iam, &store.iam_alive) {
                iam::auth_for(iam, &connect)?.register(&read.pool, Arc::downgrade(alive));
            }
            store
                .counted
                .extend(CountedPool::new(Pool::Read, &read.pool));
            store.readers = Some(Arc::new(read.slots));
        }
        Ok(store)
    }

    /// `count` read connections beside this writer: a pool of their own,
    /// opened lazily, whose sessions are read-only by default and use the
    /// writer's schema. Each reader is a store of its own whose pinned
    /// connection is its read transaction's, never the writer's. Their
    /// connections are built with `opts` in the `read` role.
    fn read_pool_at(
        &self,
        connect: sqlx::postgres::PgConnectOptions,
        count: usize,
        opts: &PgSessionOptions,
    ) -> Result<ReadConnections> {
        let pool = with_session_setup(
            PgPoolOptions::new()
                .max_connections(count as u32)
                .acquire_timeout(crate::error::POOL_ACQUIRE_TIMEOUT),
            self.schema.clone(),
            PgRole::Read,
            opts.fence,
            Some("SET default_transaction_read_only = on"),
        )
        .connect_lazy_with(connect);
        let slots = (0..count)
            .map(|_| PostgresStore {
                pool: pool.clone(),
                tx: TokioMutex::new(None),
                abandoned: AtomicBool::new(false),
                db_path: self.db_path.clone(),
                db_key: self.db_key.clone(),
                schema_version: self.schema_version,
                schema: self.schema.clone(),
                tag_cache: Mutex::new(HashMap::new()),
                embedding_width: Mutex::new(HashMap::new()),
                coverage: self.coverage.clone(),
                reader_generation: Some(AtomicU64::new(0)),
                readers: None,
                iam_alive: None,
                counted: Vec::new(),
            })
            .collect();
        let slots = ReadPool::new(slots)
            .map_err(|e| IndexError::db(format!("could not start the read connections: {e}")))?;
        Ok(ReadConnections { pool, slots })
    }

    /// Drop every cached embedding coverage snapshot so the next read of any
    /// table recomputes it. One write invalidates every table: simple, and never
    /// stale. Called by every mutator that can change a chunk's embedding state.
    /// Kept in a tight scope with no await so the std::sync guard never crosses a
    /// suspension point.
    ///
    /// The returned guard invalidates once more when the write is over (or
    /// the commit does, inside a transaction), so a read connection that
    /// filled the cache from the state before the write never leaves that
    /// value behind.
    fn invalidate_coverage(&self) -> CoverageGuard<'_> {
        self.coverage.invalidate()
    }

    /// Recompute the embedding coverage snapshot of one chunk table. This is the
    /// one aggregate scan the cached `embedding_coverage_in(table, None)` fills
    /// from on a miss.
    async fn compute_coverage(&self, table: ChunkTable) -> Result<EmbeddingCoverage> {
        let mut conn = self.acquire().await?;
        let rows = query_all(conn.as_mut(), chunk_sql(table).coverage_all, vec![]).await?;
        Ok(EmbeddingCoverage::from_groups(
            rows.iter().map(coverage_group),
        ))
    }

    /// The coverage a semantic or hybrid search gates on: the named domains'
    /// when the query names any, else the table-wide snapshot. The engine
    /// decides the mode on the same scope, so the two never disagree about
    /// which vectors are in range. A name that is not a registered domain
    /// counts nothing.
    async fn search_coverage(&self, query: &SearchQuery) -> Result<EmbeddingCoverage> {
        let Some(names) = query.domains.as_deref() else {
            return self.embedding_coverage().await;
        };
        self.embedding_coverage_of_names(names).await
    }

    /// The same fold over the named domains, one grouped read each. A name
    /// listed twice counts once.
    async fn compute_coverage_in(
        &self,
        table: ChunkTable,
        domains: &[DomainId],
    ) -> Result<EmbeddingCoverage> {
        let mut ids: Vec<i64> = domains.iter().map(|d| d.0).collect();
        ids.sort_unstable();
        ids.dedup();
        let mut conn = self.acquire().await?;
        let mut groups = Vec::new();
        for id in ids {
            let rows = query_all(
                conn.as_mut(),
                chunk_sql(table).coverage_domain,
                vec![Param::Int(id)],
            )
            .await?;
            groups.extend(rows.iter().map(coverage_group));
        }
        Ok(EmbeddingCoverage::from_groups(groups))
    }

    /// Drop the schema this store was opened in (test teardown). A no-op for a
    /// store opened without a schema.
    pub async fn drop_schema(&self) -> Result<()> {
        if let Some(schema) = &self.schema {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| self.acquire_failed(e))?;
            sqlx::query(AssertSqlSafe(format!(
                "DROP SCHEMA IF EXISTS {} CASCADE",
                quote_ident(schema)
            )))
            .execute(&mut *conn)
            .await
            .map_err(IndexError::from)?;
        }
        Ok(())
    }

    /// `EXPLAIN (FORMAT JSON)` for one statement, with `enable_seqscan` off for
    /// the duration, as the parsed first row.
    ///
    /// Test scaffolding for the plan registry (`tests/it/plans.rs`). All three
    /// statements run on ONE acquired connection, which is the whole reason
    /// this is a method rather than three calls: `SET` is per session, the
    /// store hands out pooled connections, and a `SET` on one connection with
    /// the `EXPLAIN` on another silently measures the default planner. `RESET`
    /// afterwards, so the connection goes back to the pool as it came out.
    ///
    /// `enable_seqscan = off` is a cost penalty rather than a prohibition: a
    /// statement no index can serve is still planned as a scan, and that is
    /// exactly the signal the registry reads.
    #[doc(hidden)]
    pub async fn explain_json(&self, sql: &str) -> Result<serde_json::Value> {
        let mut conn = self.acquire().await?;
        sqlx::query("SET enable_seqscan = off")
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        let explained = sqlx::query_scalar::<_, serde_json::Value>(AssertSqlSafe(format!(
            "EXPLAIN (FORMAT JSON) {sql}"
        )))
        .fetch_one(conn.as_mut())
        .await
        .map_err(IndexError::from);
        sqlx::query("RESET enable_seqscan")
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        explained
    }

    /// Run `ANALYZE` on every table of this store's own schema, so the planner
    /// has statistics for the rows a fixture just seeded. Test scaffolding for
    /// the plan registry: a planner that has never seen a row plans everything
    /// as a scan, and a statistics-free fixture would make the whole guard
    /// vacuous.
    ///
    /// Never a bare `ANALYZE`: that walks every table of every schema in the
    /// database, including the schemas concurrent tests create and drop, and
    /// in a busy workspace run it left two near-equal plans for one statement
    /// to a coin toss. `ANALYZE` takes no schema name, so each table is named
    /// schema-qualified.
    #[doc(hidden)]
    pub async fn analyze(&self) -> Result<()> {
        let mut conn = self.acquire().await?;
        let tables: Vec<(String, String)> = sqlx::query_as(
            "SELECT schemaname::text, tablename::text FROM pg_catalog.pg_tables \
             WHERE schemaname = current_schema()",
        )
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        for (schema, table) in tables {
            sqlx::query(AssertSqlSafe(format!(
                "ANALYZE {}.{}",
                quote_ident(&schema),
                quote_ident(&table)
            )))
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        }
        Ok(())
    }

    /// Drop one index by name. Test scaffolding for the plan registry's
    /// red-first leg, which proves the guard has teeth by taking an index away
    /// and watching the plan turn into a scan. Nothing ships calling this: the
    /// schema is the migrations' business.
    #[doc(hidden)]
    pub async fn drop_index(&self, name: &str) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query(AssertSqlSafe(format!(
            "DROP INDEX IF EXISTS {}",
            quote_ident(name)
        )))
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    /// The error of a failed acquire from this store's pool. A wait that
    /// ran out is told apart by the pool's state (busy, or the time went
    /// into connecting), and names the pool this store holds, whichever it
    /// is (the writer's or the readers').
    fn acquire_failed(&self, e: sqlx::Error) -> IndexError {
        match e {
            sqlx::Error::PoolTimedOut => IndexError::pool_timeout(
                self.pool.size(),
                u32::try_from(self.pool.num_idle()).unwrap_or(u32::MAX),
                self.pool.options().get_max_connections(),
                self.pool.options().get_acquire_timeout().as_secs(),
            ),
            other => IndexError::from(other),
        }
    }

    /// Acquire the connection this method runs on: the pinned transaction
    /// connection when a transaction is open, else one borrowed from the pool.
    async fn acquire(&self) -> Result<Conn<'_>> {
        let mut guard = self.tx.lock().await;
        settle_abandoned(&self.abandoned, &mut guard).await;
        if guard.is_some() {
            Ok(Conn::Pinned(guard))
        } else {
            drop(guard);
            let (conn, used) = self.take_for_use().await?;
            Ok(Conn::Owned { conn, _used: used })
        }
    }

    /// Take a connection out of this store's pool. Every connection taken
    /// while the store runs comes from here: a wait that runs out is counted
    /// as a timeout, and with `measured` a wait that ends well is recorded.
    /// The second value says whether it was, so with metrics off a caller
    /// asks for nothing more.
    async fn take(&self, measured: bool) -> Result<(PoolConnection<Postgres>, bool)> {
        let asked = (measured && metrics::on()).then(Instant::now);
        let conn = self.pool.acquire().await.map_err(|e| {
            if matches!(e, sqlx::Error::PoolTimedOut) {
                metrics::pool_timeout(self.which_pool(), DbSystem::Postgres);
            }
            self.acquire_failed(e)
        })?;
        if let Some(asked) = asked {
            metrics::pool_wait(self.which_pool(), DbSystem::Postgres, asked.elapsed());
        }
        Ok((conn, asked.is_some()))
    }

    /// [`Self::take`], measured, with the use that starts now.
    async fn take_for_use(&self) -> Result<(PoolConnection<Postgres>, Option<PoolUse>)> {
        let (conn, measured) = self.take(true).await?;
        let used = measured.then(|| metrics::pool_use(self.which_pool(), DbSystem::Postgres));
        Ok((conn, used))
    }

    /// Which of the two pools this store takes its connections from.
    fn which_pool(&self) -> Pool {
        match self.reader_generation {
            Some(_) => Pool::Read,
            None => Pool::Write,
        }
    }

    /// Intern a tag name, returning its id, using the in-process cache. Runs on
    /// the caller's connection so it stays inside the current transaction. Tag
    /// identity is case-folded: the interned row and every cache key are the
    /// lowercase form, so `Foo` and `foo` collapse onto one id. Files keep their
    /// verbatim tag text; only the derived index folds.
    async fn tag_id(&self, conn: &mut PgConnection, name: &str) -> Result<i64> {
        let folded = name.to_lowercase();
        let cached = self.tag_cache.lock().unwrap().get(&folded).copied();
        if let Some(id) = cached {
            return Ok(id);
        }
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO tag(name) VALUES($1) ON CONFLICT(name) DO UPDATE SET name=EXCLUDED.name RETURNING id",
        )
        .bind(&folded)
        .fetch_one(&mut *conn)
        .await
        .map_err(IndexError::from)?;
        self.tag_cache.lock().unwrap().insert(folded, row.0);
        Ok(row.0)
    }

    /// Make the `chunk.embedding` column's width match `dims`, resizing it
    /// first when it does not. `dims` always comes from the active provider,
    /// so a resize means the provider (or its model) changed, which already
    /// invalidates every stored vector through the staleness machinery in
    /// [`crate::postgres::search`]: stored embeddings at another width or
    /// model are already treated as stale and re-embedded in the background,
    /// so this resize rides that invalidation rather than adding a new one.
    /// The `USING NULL` clears every existing vector regardless of its old
    /// width, since none of them are valid at the new one anyway. The HNSW
    /// index is dropped first and recreated after, because Postgres refuses
    /// to change a column's type while an index depends on it.
    ///
    /// Idempotent and cheap once the width is known: a single cached
    /// comparison, or failing that one `pg_attribute` lookup, on every call
    /// that already matches.
    ///
    /// The `ALTER ... TYPE` below changes the `chunk.embedding` column's
    /// typmod, which invalidates any sqlx-cached prepared statement whose
    /// result row includes that raw column (Postgres error: "cached plan must
    /// not change result type"). The `clear_cached_statements` at the end
    /// sheds `conn`'s own stale plans but cannot reach the pool's other
    /// connections. The statements that return that raw column
    /// (`replace_chunks`' and `replace_reflection_chunks`' carry SELECTs and
    /// `lead_vectors`' SELECT) therefore run with `.persistent(false)`, so no
    /// connection holds a cached plan for them. See the module doc for the
    /// full hazard and why those statements cannot instead retry in place.
    ///
    /// The width is kept per chunk table: each table's `embedding` column is
    /// probed and resized on its own, through the statements `chunk_width_sql`
    /// picks for `table`.
    async fn ensure_embedding_width(
        &self,
        conn: &mut PgConnection,
        table: ChunkTable,
        dims: usize,
    ) -> Result<()> {
        let dims = dims as i64;
        if self.embedding_width.lock().unwrap().get(&table) == Some(&dims) {
            return Ok(());
        }
        let ddl = chunk_width_sql(table);
        // `atttypmod` on a pgvector column is the declared dimension count
        // itself (pgvector stores it unmodified, unlike the `length + 4`
        // convention `char(n)`/`varchar(n)` use), so no decoding is needed.
        // `to_regclass` resolves through the connection's `search_path`, so
        // this finds the right `chunk` table under per-test schema isolation
        // without any schema-qualification.
        let current: Option<(i32,)> = sqlx::query_as(ddl.probe)
            .fetch_optional(&mut *conn)
            .await
            .map_err(IndexError::from)?;
        if current.map(|(t,)| t as i64) == Some(dims) {
            self.embedding_width.lock().unwrap().insert(table, dims);
            return Ok(());
        }
        sqlx::query(ddl.drop_index)
            .execute(&mut *conn)
            .await
            .map_err(IndexError::from)?;
        sqlx::query(AssertSqlSafe((ddl.alter)(dims)))
            .execute(&mut *conn)
            .await
            .map_err(IndexError::from)?;
        sqlx::query(ddl.create_index)
            .execute(&mut *conn)
            .await
            .map_err(IndexError::from)?;
        // The DDL above just changed the `chunk.embedding` column's typmod, so
        // any plan this connection had cached for a statement returning that
        // column is now stale. `clear_cached_statements` sheds `conn`'s own
        // stale plans directly; it only reaches this one connection, so it is
        // a courtesy (the statements returning that raw column,
        // `replace_chunks`' and `replace_reflection_chunks`' carry SELECTs and
        // `lead_vectors`' SELECT, are never cached), not what makes the pool's
        // other connections safe. `.persistent(false)` on those statements is
        // what does that.
        Connection::clear_cached_statements(&mut *conn)
            .await
            .map_err(IndexError::from)?;
        self.embedding_width.lock().unwrap().insert(table, dims);
        Ok(())
    }
}

// --- helpers -----------------------------------------------------------------

/// A dynamically bound parameter for the query builder. The search planner and
/// the filtered listings build their WHERE clause at runtime, so their binds are
/// heterogeneous; the fixed-shape statements bind typed values directly instead.
///
/// `Clone` because a statement built once and run six times - the vocabulary
/// scans - needs its binds once per run. The Turso twin gets this for free from
/// `turso::Value`.
#[derive(Clone)]
pub(super) enum Param {
    Text(String),
    Int(i64),
    Vector(pgvector::Vector),
    // Nullable variants for multi-row child inserts, where a NULL context,
    // `to_domain`, or a carried-over chunk's model/dims/embedding binds as a
    // typed NULL rather than a literal.
    TextOpt(Option<String>),
    IntOpt(Option<i64>),
    VectorOpt(Option<pgvector::Vector>),
}

fn bind_all<'q>(
    mut q: Query<'q, Postgres, PgArguments>,
    params: Vec<Param>,
) -> Query<'q, Postgres, PgArguments> {
    for p in params {
        q = match p {
            Param::Text(s) => q.bind(s),
            Param::Int(i) => q.bind(i),
            Param::Vector(v) => q.bind(v),
            Param::TextOpt(s) => q.bind(s),
            Param::IntOpt(i) => q.bind(i),
            Param::VectorOpt(v) => q.bind(v),
        };
    }
    q
}

/// Execute a statement with dynamically bound parameters, returning the affected
/// row count. The multi-row child inserts route through this; the RETURNING
/// observation insert uses [`query_all`] instead.
pub(super) async fn exec(conn: &mut PgConnection, sql: &str, params: Vec<Param>) -> Result<u64> {
    Ok(bind_all(sqlx::query(AssertSqlSafe(sql)), params)
        .execute(&mut *conn)
        .await
        .map_err(IndexError::from)?
        .rows_affected())
}

/// The maximum number of value tuples in one multi-row INSERT. Postgres caps a
/// statement at 65535 bind parameters, far above this, so the chunk size stays in
/// step with the Turso backend rather than tracking a different ceiling.
const INSERT_CHUNK: usize = 100;

/// [`INSERT_CHUNK`] for `reflection_chunk`, whose rows bind 11 parameters
/// each, in step with the Turso backend's.
const REFLECTION_INSERT_CHUNK: usize = 90;

/// Build the parenthesized value tuples for a multi-row INSERT: `count` tuples of
/// `width` sequential `$n` placeholders each, plus an optional fixed trailing
/// column (a literal `NULL` `to_id` for relations and links). `count` must be
/// non-zero; callers iterate chunks of a possibly-empty slice and skip the
/// statement entirely when there is nothing to insert.
fn value_rows(width: usize, count: usize, trailing: Option<&str>) -> String {
    let mut n = 1;
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let mut cells = Vec::with_capacity(width + usize::from(trailing.is_some()));
        for _ in 0..width {
            cells.push(format!("${n}"));
            n += 1;
        }
        if let Some(t) = trailing {
            cells.push(t.to_string());
        }
        rows.push(format!("({})", cells.join(",")));
    }
    rows.join(",")
}

/// How many engrams one page of the `engram_meta_value` backfill reads, the
/// Turso `BACKFILL_PAGE` twin.
const BACKFILL_PAGE: i64 = 1000;

/// Write one engram's `engram_meta_value` rows, the Turso
/// `insert_meta_values` twin, on the caller's connection so it stays in the
/// caller's transaction.
async fn insert_meta_values(
    conn: &mut PgConnection,
    engram_id: i64,
    metadata: &serde_json::Value,
) -> Result<()> {
    let rows: Vec<(i64, String, String)> = crate::store::meta_value_rows(metadata)
        .into_iter()
        .map(|(key, value)| (engram_id, key, value))
        .collect();
    insert_meta_rows(conn, &rows).await
}

/// Insert `(engram id, key, value)` rows into `engram_meta_value`, any number
/// of engrams' rows per statement, [`INSERT_CHUNK`] rows at a time.
async fn insert_meta_rows(conn: &mut PgConnection, rows: &[(i64, String, String)]) -> Result<()> {
    for batch in rows.chunks(INSERT_CHUNK) {
        let mut params: Vec<Param> = Vec::with_capacity(batch.len() * 3);
        for (engram_id, key, value) in batch {
            params.push(Param::Int(*engram_id));
            params.push(Param::Text(key.clone()));
            params.push(Param::Text(value.clone()));
        }
        let sql = format!(
            "INSERT INTO engram_meta_value(engram_id, key, value) VALUES {} ON CONFLICT DO NOTHING",
            value_rows(3, batch.len(), None)
        );
        exec(&mut *conn, &sql, params).await?;
    }
    Ok(())
}

/// The multi-row observation INSERT for `count` rows, returning each new row's id
/// with its source line so observation tags map to the right observation without
/// depending on `RETURNING` row order.
fn observation_insert_sql(count: usize) -> String {
    format!(
        "INSERT INTO observation(engram_id, line, category, content, context) VALUES {} RETURNING id, line",
        value_rows(5, count, None)
    )
}

pub(super) async fn query_all(
    conn: &mut PgConnection,
    sql: &str,
    params: Vec<Param>,
) -> Result<Vec<PgRow>> {
    bind_all(sqlx::query(AssertSqlSafe(sql)), params)
        .fetch_all(&mut *conn)
        .await
        .map_err(IndexError::from)
}

pub(super) async fn query_first(
    conn: &mut PgConnection,
    sql: &str,
    params: Vec<Param>,
) -> Result<Option<PgRow>> {
    bind_all(sqlx::query(AssertSqlSafe(sql)), params)
        .fetch_optional(&mut *conn)
        .await
        .map_err(IndexError::from)
}

pub(super) async fn scalar_i64(
    conn: &mut PgConnection,
    sql: &str,
    params: Vec<Param>,
) -> Result<i64> {
    Ok(query_first(conn, sql, params)
        .await?
        .and_then(|r| cell_i64(&r, 0))
        .unwrap_or(0))
}

/// The `path, permalink, content, sha256, actor, tombstone, id` projection as a
/// [`StoredEngram`], in that column order.
fn stored_engram_from_row(row: &PgRow) -> StoredEngram {
    StoredEngram {
        path: cell_text(row, 0).unwrap_or_default(),
        permalink: cell_text(row, 1).unwrap_or_default(),
        content: cell_text(row, 2).unwrap_or_default(),
        sha256: cell_text(row, 3).unwrap_or_default(),
        actor: cell_text(row, 4).unwrap_or_default(),
        tombstone: row
            .try_get::<Option<bool>, _>(5)
            .ok()
            .flatten()
            .unwrap_or(false),
        id: EngramId(cell_i64(row, 6).unwrap_or_default()),
    }
}

pub(super) fn cell_i64(row: &PgRow, idx: usize) -> Option<i64> {
    row.try_get::<Option<i64>, _>(idx).ok().flatten()
}

pub(super) fn cell_text(row: &PgRow, idx: usize) -> Option<String> {
    row.try_get::<Option<String>, _>(idx).ok().flatten()
}

/// The read of a domain's host lock row, in [`domain_host_of`]'s column
/// order.
const DOMAIN_HOST_SQL: &str = "SELECT holder_instance_id, COALESCE(NULLIF(holder_label,''), holder_instance_id), heartbeat_at, acquired_at FROM domain_lock WHERE domain_id=$1";

/// A [`DomainHost`] from a row read by [`DOMAIN_HOST_SQL`]'s columns.
fn domain_host_of(r: &sqlx::postgres::PgRow) -> DomainHost {
    DomainHost {
        instance_id: cell_text(r, 0).unwrap_or_default(),
        label: cell_text(r, 1).unwrap_or_default(),
        heartbeat_at: cell_text(r, 2).unwrap_or_default(),
        token: cell_text(r, 3).unwrap_or_default(),
    }
}

/// The read of one automation lease row, in [`automation_lease_of`]'s column
/// order.
const AUTOMATION_LEASE_SQL: &str = "SELECT instance_id, account, runner, token, taken_at, renewed_at, unshared_at_start, due_at_start, pr_url, written FROM automation_lease WHERE domain_id=$1 AND loop_kind=$2";

/// The token-guarded release of one automation lease row, answering the row
/// in [`automation_lease_of`]'s column order.
const AUTOMATION_LEASE_RELEASE_SQL: &str = "DELETE FROM automation_lease WHERE domain_id=$1 AND loop_kind=$2 AND token=$3 RETURNING instance_id, account, runner, token, taken_at, renewed_at, unshared_at_start, due_at_start, pr_url, written";

/// An [`AutomationLease`] from a row read by [`AUTOMATION_LEASE_SQL`]'s
/// columns.
fn automation_lease_of(r: &PgRow) -> Result<AutomationLease> {
    let (written, written_checksums) = crate::store::read_written(serde_json::from_str(
        &cell_text(r, 9).unwrap_or_else(|| "[]".to_string()),
    )?);
    Ok(AutomationLease {
        holder: LeaseHolder {
            instance_id: cell_text(r, 0).unwrap_or_default(),
            account: cell_text(r, 1),
            runner: cell_text(r, 2).unwrap_or_default(),
            unshared_at_start: serde_json::from_str(&cell_text(r, 6).unwrap_or_default())?,
            due_at_start: serde_json::from_str(&cell_text(r, 7).unwrap_or_default())?,
        },
        token: cell_text(r, 3).unwrap_or_default(),
        taken_at: cell_text(r, 4).unwrap_or_default(),
        renewed_at: cell_text(r, 5).unwrap_or_default(),
        pr_url: cell_text(r, 8),
        written,
        written_checksums,
    })
}

/// An [`AutomationRun`] from a row of `automation_run`'s columns from
/// `started_at` on.
fn automation_run_of(r: &PgRow) -> Result<AutomationRun> {
    let count = |i| cell_i64(r, i).unwrap_or(0).max(0) as u64;
    Ok(AutomationRun {
        started_at: cell_text(r, 0).unwrap_or_default(),
        ended_at: cell_text(r, 1).unwrap_or_default(),
        runner: cell_text(r, 2).unwrap_or_default(),
        account: cell_text(r, 3),
        outcome: cell_text(r, 4).unwrap_or_default(),
        done: count(5),
        left: count(6),
        judgment_waiting: count(7),
        summary: cell_text(r, 8).unwrap_or_default(),
        pr_url: cell_text(r, 9),
        left_items: serde_json::from_str(&cell_text(r, 10).unwrap_or_default())?,
        // An empty cell reads as no due set, like a row from before it.
        due_at_start: match cell_text(r, 11).filter(|t| !t.is_empty()) {
            Some(text) => serde_json::from_str(&text)?,
            None => Vec::new(),
        },
        failure_kind: cell_text(r, 12),
        usage: usage_from_cell(cell_text(r, 13)),
    })
}

pub(super) fn cell_real(row: &PgRow, idx: usize) -> Option<f64> {
    row.try_get::<Option<f64>, _>(idx).ok().flatten()
}

/// The statements of one asset table. Picked by `match`, never built with
/// `format!`, so each statement stays a literal a grep reads.
struct AssetSql {
    upsert: &'static str,
    /// The blob rows that go with a deleted row, for a table that has blobs.
    delete_blobs: Option<&'static str>,
    delete: &'static str,
    get: &'static str,
    list: &'static str,
}

const ATTACHMENT_SQL: AssetSql = AssetSql {
    upsert: "INSERT INTO attachment(domain_id, path, sha256, mime, size, modified) \
             VALUES($1, $2, $3, $4, $5, $6) \
             ON CONFLICT(domain_id, path) DO UPDATE SET \
                 sha256=excluded.sha256, mime=excluded.mime, \
                 size=excluded.size, modified=excluded.modified",
    delete_blobs: Some(
        "DELETE FROM attachment_blob WHERE attachment_id IN \
         (SELECT id FROM attachment WHERE domain_id=$1 AND path=$2)",
    ),
    delete: "DELETE FROM attachment WHERE domain_id=$1 AND path=$2",
    get: "SELECT path, sha256, mime, size, modified FROM attachment \
          WHERE domain_id=$1 AND path=$2",
    // The path is a text sort key, so it is pinned to `COLLATE "C"` to match
    // Turso's byte order: a locale-collated database would otherwise return
    // the same rows in a different order.
    list: "SELECT path, sha256, mime, size, modified FROM attachment \
           WHERE domain_id=$1 ORDER BY path COLLATE \"C\"",
};

const REFLECTION_ASSET_SQL: AssetSql = AssetSql {
    upsert: "INSERT INTO reflection_asset(domain_id, path, sha256, mime, size, modified) \
             VALUES($1, $2, $3, $4, $5, $6) \
             ON CONFLICT(domain_id, path) DO UPDATE SET \
                 sha256=excluded.sha256, mime=excluded.mime, \
                 size=excluded.size, modified=excluded.modified",
    // No blob table: a Reflection's bytes are always files.
    delete_blobs: None,
    delete: "DELETE FROM reflection_asset WHERE domain_id=$1 AND path=$2",
    get: "SELECT path, sha256, mime, size, modified FROM reflection_asset \
          WHERE domain_id=$1 AND path=$2",
    list: "SELECT path, sha256, mime, size, modified FROM reflection_asset \
           WHERE domain_id=$1 ORDER BY path COLLATE \"C\"",
};

fn asset_sql(table: AssetTable) -> &'static AssetSql {
    match table {
        AssetTable::Engram => &ATTACHMENT_SQL,
        AssetTable::Reflection => &REFLECTION_ASSET_SQL,
    }
}

/// The statements of one chunk table that do not depend on the query's shape.
/// Picked by `match`, never built with `format!` for the table name, so each
/// statement stays a literal the query-plan guard and a grep both read. The
/// dynamic parts (placeholder lists, the cursor) are appended as before.
struct ChunkSql {
    /// `SELECT id, <owner>, seq, text, text_hash FROM <table> WHERE (embedding IS NULL OR model IS NULL OR model != $1)`
    needing: &'static str,
    /// The domain scope clause, opened with ` AND `; the placeholder list
    /// goes between head and tail.
    needing_scope_head: &'static str,
    needing_scope_tail: &'static str,
    /// The column the keyset cursor and the `ORDER BY` lead with (`seq` follows).
    owner_col: &'static str,
    store: &'static str,
    prune: &'static str,
    /// The table-wide coverage groups: `model, dims, count(*), count(embedding)`.
    coverage_all: &'static str,
    /// The same four columns for the one domain bound as the only parameter.
    coverage_domain: &'static str,
}

/// One row of a coverage aggregate (`model, dims, count(*), count(embedding)`)
/// as the group the fold takes.
fn coverage_group(r: &PgRow) -> CoverageGroup {
    CoverageGroup {
        model: cell_text(r, 0).unwrap_or_default(),
        dims: cell_i64(r, 1).unwrap_or(0).max(0) as usize,
        chunks: cell_i64(r, 2).unwrap_or(0).max(0) as usize,
        embedded: cell_i64(r, 3).unwrap_or(0).max(0) as usize,
    }
}

/// The table-wide coverage groups of the engram chunks, behind the cached
/// `embedding_coverage_in(Engram, None)`. A full pass over `chunk` by design.
#[doc(hidden)]
pub const ENGRAM_COVERAGE_ALL_SQL: &str =
    "SELECT model, dims, count(*), count(embedding) FROM chunk GROUP BY model, dims";

/// The same for the reflection chunks.
#[doc(hidden)]
pub const REFLECTION_COVERAGE_ALL_SQL: &str =
    "SELECT model, dims, count(*), count(embedding) FROM reflection_chunk GROUP BY model, dims";

const CHUNK_SQL: ChunkSql = ChunkSql {
    needing: "SELECT id, engram_id, seq, text, text_hash FROM chunk \
              WHERE (embedding IS NULL OR model IS NULL OR model != $1)",
    // -- actor: all - a draft's chunks reach the same embedding backlog a base
    // row's do, which is what makes an overlay entry a full engram row rather
    // than a second shape.
    needing_scope_head: " AND engram_id IN (SELECT id FROM engram WHERE domain_id IN (",
    needing_scope_tail: "))",
    owner_col: "engram_id",
    store: "UPDATE chunk SET embedding=$1, dims=$2, model=$3 WHERE id=$4",
    prune: "UPDATE chunk SET embedding=NULL, dims=NULL, model=NULL \
            WHERE embedding IS NOT NULL AND (model IS NULL OR model <> $1)",
    coverage_all: ENGRAM_COVERAGE_ALL_SQL,
    coverage_domain: ENGRAM_COVERAGE_SQL,
};

fn chunk_sql(table: ChunkTable) -> &'static ChunkSql {
    match table {
        ChunkTable::Engram => &CHUNK_SQL,
        ChunkTable::Reflection => &REFLECTION_CHUNK_SQL,
    }
}

/// The Reflection's chunk table, the twin of Turso's. A reflection has no
/// actor, so nothing here names one, and nothing here reads the `engram`
/// table. A chunk has no owning row id (R51), so the backlog projects and
/// orders by the chunk's own `id`.
const REFLECTION_CHUNK_SQL: ChunkSql = ChunkSql {
    needing: "SELECT id, id, seq, text, text_hash FROM reflection_chunk \
              WHERE (embedding IS NULL OR model IS NULL OR model != $1)",
    needing_scope_head: " AND domain_id IN (",
    needing_scope_tail: ")",
    owner_col: "id",
    store: "UPDATE reflection_chunk SET embedding=$1, dims=$2, model=$3 WHERE id=$4",
    prune: "UPDATE reflection_chunk SET embedding=NULL, dims=NULL, model=NULL \
            WHERE embedding IS NOT NULL AND (model IS NULL OR model <> $1)",
    coverage_all: REFLECTION_COVERAGE_ALL_SQL,
    coverage_domain: REFLECTION_COVERAGE_SQL,
};

/// The DDL `ensure_embedding_width` runs against one chunk table's `embedding`
/// column. Picked by `match` like [`ChunkSql`]; the one statement that carries
/// the width is a function, since the width is a type modifier, not a bind.
struct ChunkWidthSql {
    /// The column's declared width (`atttypmod`), or no row when the table is
    /// missing. `to_regclass` resolves through the connection's `search_path`.
    probe: &'static str,
    /// Drops the HNSW index, which Postgres requires before a type change.
    drop_index: &'static str,
    /// Resizes the column to the given width, clearing every stored vector.
    alter: fn(i64) -> String,
    /// Recreates the HNSW index on the resized column.
    create_index: &'static str,
}

const CHUNK_WIDTH_SQL: ChunkWidthSql = ChunkWidthSql {
    probe: "SELECT atttypmod FROM pg_attribute \
            WHERE attrelid = to_regclass('chunk') AND attname = 'embedding' AND NOT attisdropped",
    drop_index: "DROP INDEX IF EXISTS idx_chunk_embedding",
    alter: |dims| {
        format!("ALTER TABLE chunk ALTER COLUMN embedding TYPE vector({dims}) USING NULL")
    },
    create_index: "CREATE INDEX idx_chunk_embedding ON chunk USING hnsw (embedding vector_cosine_ops)",
};

const REFLECTION_CHUNK_WIDTH_SQL: ChunkWidthSql = ChunkWidthSql {
    probe: "SELECT atttypmod FROM pg_attribute \
            WHERE attrelid = to_regclass('reflection_chunk') AND attname = 'embedding' AND NOT attisdropped",
    drop_index: "DROP INDEX IF EXISTS idx_reflection_chunk_embedding",
    alter: |dims| {
        format!(
            "ALTER TABLE reflection_chunk ALTER COLUMN embedding TYPE vector({dims}) USING NULL"
        )
    },
    create_index: "CREATE INDEX idx_reflection_chunk_embedding ON reflection_chunk \
                   USING hnsw (embedding vector_cosine_ops)",
};

fn chunk_width_sql(table: ChunkTable) -> &'static ChunkWidthSql {
    match table {
        ChunkTable::Engram => &CHUNK_WIDTH_SQL,
        ChunkTable::Reflection => &REFLECTION_CHUNK_WIDTH_SQL,
    }
}

/// Decode one attachment row: path, sha256, mime, size, modified. The column
/// layout is identical across both backends.
fn attachment_from_row(r: &PgRow) -> AttachmentRow {
    AttachmentRow {
        path: cell_text(r, 0).unwrap_or_default(),
        sha256: cell_text(r, 1).unwrap_or_default(),
        mime: cell_text(r, 2).unwrap_or_default(),
        size: cell_i64(r, 3).unwrap_or(0).max(0) as u64,
        modified: cell_text(r, 4).unwrap_or_default(),
    }
}

/// Decode one reflection row: path, title, content, sha256, size, modified.
/// The column layout is identical across both backends.
/// The reads behind [`ReadStore::derived_rows`]: the engram rows with their
/// text, then each table a write derives rows in, in the order the method
/// takes them. Each names a list of paths or ids, so a batch is seven round
/// trips whatever its size.
#[doc(hidden)]
pub const DERIVED_ROWS_SQL: [&str; 7] = [
    "SELECT e.id, e.path, e.permalink, e.title, e.engram_type, e.status, e.recorded_at, \
     e.valid_from, e.valid_to, e.timestamp, e.description, e.metadata::text, e.mtime, e.size, \
     e.sha256, COALESCE(ec.content, '') FROM engram e \
     LEFT JOIN engram_content ec ON ec.engram_id=e.id \
     WHERE e.domain_id=$1 AND e.path= ANY($2) AND e.actor = ''",
    "SELECT engram_id, id, line, category, content, context FROM observation WHERE engram_id= ANY($1)",
    "SELECT o.id, t.name FROM observation o \
     JOIN observation_tag ot ON ot.observation_id=o.id JOIN tag t ON t.id=ot.tag_id \
     WHERE o.engram_id= ANY($1)",
    "SELECT engram_id, line, rel_type, to_target, to_domain, to_raw, to_alias, to_whole \
     FROM relation WHERE engram_id= ANY($1)",
    "SELECT engram_id, line, to_target, to_domain, to_raw, to_alias, to_whole \
     FROM link WHERE engram_id= ANY($1)",
    "SELECT et.engram_id, t.name FROM engram_tag et JOIN tag t ON t.id=et.tag_id \
     WHERE et.engram_id= ANY($1)",
    "SELECT engram_id, key, value FROM engram_meta_value WHERE engram_id= ANY($1)",
];

/// One row of [`DERIVED_ROWS_SQL`]'s first statement: the id and the record
/// without its child rows.
fn derived_record(r: &PgRow) -> (i64, EngramRecord) {
    let text = |idx| cell_text(r, idx).unwrap_or_default();
    let record = EngramRecord {
        path: text(1),
        permalink: text(2),
        title: text(3),
        engram_type: text(4),
        status: text(5),
        recorded_at: cell_text(r, 6),
        valid_from: cell_text(r, 7),
        valid_to: cell_text(r, 8),
        timestamp: cell_text(r, 9),
        description: cell_text(r, 10),
        content: text(15),
        metadata: serde_json::from_str(&text(11)).unwrap_or_default(),
        tags: Vec::new(),
        observations: Vec::new(),
        relations: Vec::new(),
        links: Vec::new(),
        stamp: FileStamp {
            mtime: cell_i64(r, 12).unwrap_or(0),
            size: cell_i64(r, 13).unwrap_or(0).max(0) as u64,
            sha256: text(14),
        },
        actor: String::new(),
        tombstone: false,
    };
    (cell_i64(r, 0).unwrap_or(0), record)
}

/// Put one row of the child statement `n` of [`DERIVED_ROWS_SQL`] where it
/// belongs.
fn derived_child(rows: &mut DerivedRows, n: usize, r: &PgRow) {
    let owner = cell_i64(r, 0).unwrap_or(0);
    let text = |idx| cell_text(r, idx).unwrap_or_default();
    let line = |idx| cell_i64(r, idx).unwrap_or(0).max(0) as usize;
    match n {
        1 => rows.observation(
            owner,
            cell_i64(r, 1).unwrap_or(0),
            ObservationRecord {
                line: line(2),
                category: text(3),
                content: text(4),
                tags: Vec::new(),
                context: cell_text(r, 5),
            },
        ),
        2 => rows.observation_tag(owner, text(1)),
        3 => rows.relation(
            owner,
            RelationRecord {
                line: line(1),
                rel_type: text(2),
                to_target: text(3),
                to_domain: cell_text(r, 4),
                to_raw: text(5),
                to_alias: cell_text(r, 6),
                to_whole: cell_text(r, 7),
            },
        ),
        4 => rows.link(
            owner,
            LinkRecord {
                line: line(1),
                to_target: text(2),
                to_domain: cell_text(r, 3),
                to_raw: text(4),
                to_alias: cell_text(r, 5),
                to_whole: cell_text(r, 6),
            },
        ),
        5 => rows.tag(owner, text(1)),
        _ => rows.meta_value(owner, text(1), text(2)),
    }
}

/// One stored chunk of a reflection page.
fn reflection_chunk_from_row(r: &PgRow) -> NewReflectionChunk {
    NewReflectionChunk {
        section_ord: cell_i64(r, 0).unwrap_or(0),
        section: cell_text(r, 1),
        heading: cell_text(r, 2).unwrap_or_default(),
        chunk: NewChunk {
            seq: cell_i64(r, 3).unwrap_or(0),
            text: cell_text(r, 4).unwrap_or_default(),
            text_hash: cell_text(r, 5).unwrap_or_default(),
        },
    }
}

/// The stored chunks of one reflection page, by `seq`.
const REFLECTION_CHUNKS_SQL: &str = "SELECT section_ord, section, heading, seq, text, text_hash, \
     embedding IS NOT NULL FROM reflection_chunk WHERE domain_id=$1 AND path=$2 ORDER BY seq";

/// The stored chunks of one engram, by `seq`, and whether each has a vector.
const ENGRAM_CHUNKS_SQL: &str = "SELECT seq, text, text_hash, embedding IS NOT NULL \
     FROM chunk WHERE engram_id=$1 ORDER BY seq";

/// The `embedding IS NOT NULL` column of a chunk row.
fn has_vector(r: &PgRow, idx: usize) -> bool {
    r.try_get::<bool, _>(idx).unwrap_or(false)
}

fn reflection_from_row(r: &PgRow) -> ReflectionRow {
    ReflectionRow {
        path: cell_text(r, 0).unwrap_or_default(),
        title: cell_text(r, 1).unwrap_or_default(),
        content: cell_text(r, 2).unwrap_or_default(),
        sha256: cell_text(r, 3).unwrap_or_default(),
        size: cell_i64(r, 4).unwrap_or(0).max(0) as u64,
        modified: cell_text(r, 5).unwrap_or_default(),
    }
}

fn descriptor_from_row(r: &PgRow) -> EngramDescriptor {
    EngramDescriptor {
        id: EngramId(cell_i64(r, 0).unwrap_or(0)),
        domain_id: DomainId(cell_i64(r, 1).unwrap_or(0)),
        domain: cell_text(r, 2).unwrap_or_default(),
        path: cell_text(r, 3).unwrap_or_default(),
        permalink: cell_text(r, 4).unwrap_or_default(),
        title: cell_text(r, 5).unwrap_or_default(),
        engram_type: cell_text(r, 6).unwrap_or_default(),
        status: cell_text(r, 7).unwrap_or_default(),
    }
}

/// Whether one reference row resolves, read in one actor's view, as one SQL
/// expression per reference table. `None` when nobody is named, which is what
/// keeps every statement below byte for byte the one that was there.
///
/// The Turso twin, predicate for predicate; see that one for what the two arms
/// of the `CASE` mean.
fn view_verdicts(
    actor: Option<&str>,
    params: &mut Vec<Param>,
    n: &mut usize,
) -> Option<(String, String)> {
    let actor = actor?;
    let dst_screen = search::actor_screen_on("dst", Some(actor), params, n);
    let drafts = search::drafts_only_on("e", actor, params, n);
    let verdict = |alias: &str| {
        let reach = reference_match(alias, ReferenceCandidates::DraftsOnly { screen: &drafts });
        // `tgt` is the bound row, read for its address alone; `dst` beside it
        // is the screen that says what this reader holds there.
        format!(
            "CASE WHEN {alias}.to_id IS NOT NULL THEN EXISTS (\
             SELECT 1 FROM engram tgt \
             JOIN engram dst ON dst.domain_id=tgt.domain_id AND dst.path=tgt.path \
               AND {dst_screen} \
             WHERE tgt.id = {alias}.to_id) \
             ELSE ({reach} IS NOT NULL) END"
        )
    };
    Some((verdict("r"), verdict("l")))
}

/// [`view_verdicts`] as the integer flag `outbound_refs` selects, one per
/// table. The wrapping `CASE` is what keeps the column an integer here, where
/// a bare `EXISTS` is a boolean.
fn actor_verdicts(actor: Option<&str>, params: &mut Vec<Param>, n: &mut usize) -> (String, String) {
    match view_verdicts(actor, params, n) {
        None => (
            "CASE WHEN r.to_id IS NULL THEN 0 ELSE 1 END".to_string(),
            "CASE WHEN l.to_id IS NULL THEN 0 ELSE 1 END".to_string(),
        ),
        Some((rel, link)) => (
            format!("CASE WHEN {rel} THEN 1 ELSE 0 END"),
            format!("CASE WHEN {link} THEN 1 ELSE 0 END"),
        ),
    }
}

/// [`view_verdicts`] as the predicate `unresolved_refs` filters on, one per
/// table: a row is in the queue exactly when it does not resolve.
fn pending_predicates(
    actor: Option<&str>,
    params: &mut Vec<Param>,
    n: &mut usize,
) -> (String, String) {
    match view_verdicts(actor, params, n) {
        None => ("r.to_id IS NULL".to_string(), "l.to_id IS NULL".to_string()),
        Some((rel, link)) => (format!("NOT ({rel})"), format!("NOT ({link})")),
    }
}

/// Decode one `outbound_refs` row: line, kind discriminator (0 relation, 1
/// link), rel_type (NULL for a link), target text, target domain, resolved
/// flag and the whole target text with its `#heading`. The column layout is
/// identical across both backends.
fn outbound_ref_from_row(r: &PgRow) -> OutboundRef {
    OutboundRef {
        line: cell_i64(r, 0).unwrap_or(0) as usize,
        kind: if cell_i64(r, 1).unwrap_or(0) == 0 {
            EdgeKind::Relation
        } else {
            EdgeKind::Link
        },
        rel_type: cell_text(r, 2),
        to_target: cell_text(r, 3).unwrap_or_default(),
        to_domain: cell_text(r, 4),
        to_whole: cell_text(r, 6),
        resolved: cell_i64(r, 5).unwrap_or(0) != 0,
    }
}

/// Decode one row of the unresolved-reference query. The column layout is
/// identical across both backends; column 6 is the source path, selected only to
/// order by, so it is not read back, column 7 is the bracket text as written,
/// which the repair scores against, and column 9 the whole target text with
/// its `#heading`, which a quote rebuilds it from.
fn unresolved_ref_from_row(r: &PgRow) -> UnresolvedRef {
    UnresolvedRef {
        from: EngramId(cell_i64(r, 0).unwrap_or(0)),
        kind: if cell_i64(r, 1).unwrap_or(0) == 0 {
            EdgeKind::Relation
        } else {
            EdgeKind::Link
        },
        rel_type: cell_text(r, 2).unwrap_or_default(),
        target_domain: cell_text(r, 3),
        target: cell_text(r, 4).unwrap_or_default(),
        // A row written before `to_raw` existed reads as an empty string, which
        // the repair treats as "nothing extra to score" rather than as a match.
        raw: cell_text(r, 7).unwrap_or_default(),
        alias: cell_text(r, 8),
        whole: cell_text(r, 9),
        // The parser writes 0 when it has no line to report, which the sweep
        // reads as "no line" rather than as line zero.
        line: cell_i64(r, 5).filter(|l| *l > 0).map(|l| l as usize),
    }
}

/// Escape `%`, `_` and `\` for a `LIKE ... ESCAPE '\'` prefix pattern.
pub(super) fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '%' || c == '_' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The folder-prefix comparison every path filter uses, with BOTH sides lowered
/// in SQL: `lower(e.path) LIKE lower($n) ESCAPE '\'`, negated for a depth cut.
///
/// Three things about this shape, because they are the reasons and not the
/// spelling:
///
/// 1. **Both sides are lowered by the same expression, in SQL.** The database
///    decides what "lowered" means for the column and for the pattern in one
///    place, so the comparison cannot disagree with itself. The parameter
///    arrives escaped but unfolded; `lower()` in the statement folds it.
/// 2. **The other folding shape in this crate was deliberately not copied.**
///    The inbound-links `q` filter lowercases its parameter in Rust and wraps
///    only the column. That loses rows on a C or POSIX collated database:
///    `lower()` there follows the argument's collation and returns `Ünter/a.md`
///    unchanged, while Rust's `to_lowercase()` has already folded the pattern to
///    `ünter/`, so a row that matches today stops matching. Measured on a
///    `--lc-collate=C` database, not assumed.
/// 3. **That `q` filter's own instance of the Rust-side shape is a known
///    follow-up, not the house convention.** Do not harmonize these sites toward
///    it; harmonize it toward these.
///
/// What it costs, stated because it is a real trade and not a free lunch: on a C
/// or POSIX collated database `e.path LIKE 'notes/%'` can drive
/// `idx_engram_path_actor(domain_id, path, actor)` as a prefix range scan on its
/// leading columns, and wrapping the
/// column in `lower()` gives that up. The filter becomes O(table) rather than
/// O(result), which is the part that matters: it scales with how much the
/// database holds, not with how much the query returns. Measured on a
/// 50,505-row C-collated replica, a filtered `list_engrams` goes from 0.4-2.7 ms
/// on the index scan to 153-250 ms on a sequential scan that discards 50,000
/// rows in the filter, and the browse page's estimated cost goes from 9.6 to
/// 1735. Correctness first. A deployment that meets this buys the plan back with
/// an expression index on `(domain_id, lower(path) text_pattern_ops)` - the
/// opclass is not optional, since the plain `(domain_id, lower(path))` shape is
/// used on a C-collated database and ignored entirely on a UTF-8 one, while the
/// `text_pattern_ops` variant serves both (0.375 ms on the same replica). None
/// exists yet; on any non-C collation the prefix never drove that index
/// in the first place, so this fold took nothing away there, and that collation
/// was already scanning the table before the fold.
///
/// A note on how `lower()` behaves, because folding can NARROW as well as widen:
/// where `lower()` is context-sensitive (an ICU provider), a prefix ending in a
/// capital sigma folds to a FINAL sigma while the same letter mid-path folds to
/// a medial one, so a row that matched before the fold can stop matching. It is
/// unreachable through the service today - every caller-supplied folder prefix
/// is slash-terminated, and the prefix-passing `list_engrams` callers pass
/// exact `.md` paths - but a future caller that hands a bare word must know the
/// fold is not purely a widening.
pub(super) fn path_prefix_like(n: usize, negated: bool) -> String {
    let not = if negated { " NOT" } else { "" };
    format!("lower(e.path){not} LIKE lower(${n}) ESCAPE '\\'")
}

/// Quote a schema identifier for interpolation, doubling any embedded quote. The
/// schema names come from the test harness (safe identifiers) but this keeps the
/// interpolation defensive.
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The stored discriminator string for a domain kind.
fn kind_str(kind: DomainKind) -> &'static str {
    match kind {
        DomainKind::File => "file",
        DomainKind::Virtual => "virtual",
    }
}

/// The `host:port/dbname` of a connection URL for display, with no scheme,
/// credentials, query or fragment; `None` whenever that cannot be said for
/// sure, and the caller then names "the configured database" instead.
///
/// Splitting the text by hand cannot be made safe: a password written with a
/// raw `?`, `#`, `/` or `@` in it moves where every such split lands, and the
/// URL that does not connect is exactly the one a failed open shows. So the
/// URL is parsed strictly, and anything in doubt gives `None`: a URL that
/// does not parse, a scheme other than `postgres`/`postgresql`, no host, or
/// an `@` anywhere but the one between clean credentials and the host (an
/// `@` in the query, the path or a password, or one the parser did not read
/// as the end of the credentials).
/// The text of a first pool connect at start that got no connection within
/// `secs`: it names the host and port, never the credentials.
fn start_connect_timeout(url: &str, secs: u64) -> String {
    let at = url::Url::parse(url)
        .ok()
        .and_then(|u| {
            let host = u.host_str()?.to_string();
            Some(match u.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or_else(|| "the configured address".to_string());
    format!("could not connect to the database at {at} within {secs} s")
}

pub(crate) fn sanitize_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "postgres" | "postgresql") {
        return None;
    }
    let has_credentials = !parsed.username().is_empty() || parsed.password().is_some();
    let ats = raw.matches('@').count();
    if ats != usize::from(has_credentials) {
        return None;
    }
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = parsed.path();
    // The raw text has to say the same as the parse up to the path: the
    // scheme, then the credentials when there are any, then exactly the host
    // and port. A raw reserved character in a password breaks that.
    let authority = raw.split_once("://")?.1;
    let after_credentials = match authority.split_once('@') {
        Some((_, rest)) => rest,
        None => authority,
    };
    // The parser lowercases the host, so the comparison ignores ASCII case.
    let shown = format!("{host}{port}{path}");
    let raw_head = after_credentials.get(..shown.len())?;
    if !raw_head.eq_ignore_ascii_case(&shown) {
        return None;
    }
    Some(shown)
}

/// What tells one Postgres store apart from another, for a comparison and
/// never for display: the host, port and database the connection options
/// parse to (as a connect reads the URL, credentials and the rest of the
/// query left out) and the schema, hashed. `None` when the URL does not
/// parse as connection options, which no connect gets past either.
///
/// Separate from [`sanitize_url`] on purpose: that one gives up on any URL
/// it cannot show safely, and two such URLs naming different databases must
/// still not compare equal.
pub(crate) fn database_key(url: &str, schema: Option<&str>) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::str::FromStr as _;
    let opts = sqlx::postgres::PgConnectOptions::from_str(url).ok()?;
    let mut hash = Sha256::new();
    for part in [
        opts.get_host(),
        &opts.get_port().to_string(),
        opts.get_database().unwrap_or_default(),
        schema.unwrap_or_default(),
    ] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    let digest = hash.finalize();
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    Some(format!("postgres:{hex}"))
}

/// The child rows recreated on every upsert, deleted in one statement and so
/// one round trip: the observation tags, the observations, the engram tags,
/// the frontmatter values, the relations and the links of engram `$1`. Each
/// data-modifying `WITH` arm reads the snapshot from before the statement, so
/// the tag arm still finds the observations its sibling deletes, and the
/// foreign key from `observation_tag` to `observation` is checked at the end
/// of the statement, when both are gone.
#[doc(hidden)]
pub const DELETE_CHILDREN_SQL: &str = "WITH observation_tags AS (\
       DELETE FROM observation_tag WHERE observation_id IN \
       (SELECT id FROM observation WHERE engram_id=$1)), \
     observations AS (DELETE FROM observation WHERE engram_id=$1), \
     engram_tags AS (DELETE FROM engram_tag WHERE engram_id=$1), \
     meta_values AS (DELETE FROM engram_meta_value WHERE engram_id=$1), \
     relations AS (DELETE FROM relation WHERE engram_id=$1) \
     DELETE FROM link WHERE engram_id=$1";

/// Delete the child rows recreated on every upsert. Chunk rows are NOT cleared
/// here so [`Store::replace_chunks`] can carry over embeddings whose fingerprint
/// is unchanged; deleting an engram clears its chunks in [`Store::delete_engram`].
/// One statement, [`DELETE_CHILDREN_SQL`], so a full reindex pays one round trip
/// here per engram instead of six.
async fn delete_children(conn: &mut PgConnection, engram_id: i64) -> Result<()> {
    sqlx::query(DELETE_CHILDREN_SQL)
        .bind(engram_id)
        .execute(&mut *conn)
        .await
        .map_err(IndexError::from)?;
    Ok(())
}

// --- the hot statements ------------------------------------------------------
//
// Named here rather than written inline in their methods so `tests/it/plans.rs`
// can explain the statement this store issues rather than a copy of it. Every
// one of them is in the registry there, and a rewrite that costs one its index
// fails with the name of the function that issues it. Nothing else about them
// changed when they moved: the text each method runs is byte for byte the text
// it ran inline.

/// A domain's unresolved host move, read by every complete walk's apply on
/// a shared database and by the Reflection queue: one primary-key seek.
#[doc(hidden)]
pub const HOST_MOVE_SQL: &str = "SELECT host_move FROM domain WHERE id=$1";

/// What [`ReadStore::domain_stats`] reads: every domain with its counts.
///
/// Each count is taken once for all domains and joined to them. As a count
/// per domain, Postgres read the whole of `link` twice for each one, which has
/// no index on its domain: seconds with a few dozen domains. `MATERIALIZED`
/// keeps it at one pass whatever the planner expects of the domain table.
/// Turso groups the per-domain counts of its twin by itself.
#[doc(hidden)]
pub const DOMAIN_STATS_SQL: &str = "WITH \
     bases AS MATERIALIZED (SELECT e.domain_id, count(*) AS n FROM engram e \
      WHERE e.actor = '' GROUP BY e.domain_id), \
     observations AS MATERIALIZED (SELECT e.domain_id, count(*) AS n \
      FROM observation o JOIN engram e ON e.id=o.engram_id \
      WHERE e.actor = '' GROUP BY e.domain_id), \
     relations AS MATERIALIZED (SELECT r.domain_id, count(*) AS n, \
      count(*) - count(r.to_id) AS unresolved \
      FROM relation r JOIN engram e ON e.id=r.engram_id \
      WHERE e.actor = '' GROUP BY r.domain_id), \
     links AS MATERIALIZED (SELECT l.domain_id, count(*) AS n, \
      count(*) - count(l.to_id) AS unresolved \
      FROM link l JOIN engram e ON e.id=l.engram_id \
      WHERE e.actor = '' GROUP BY l.domain_id) \
     SELECT d.id, d.name, d.path, d.kind, d.last_sync, \
     COALESCE(bases.n, 0), COALESCE(observations.n, 0), \
     COALESCE(relations.n, 0), COALESCE(relations.unresolved, 0), \
     COALESCE(links.n, 0), COALESCE(links.unresolved, 0), \
     dl.holder_instance_id, COALESCE(NULLIF(dl.holder_label,''), dl.holder_instance_id), dl.heartbeat_at, \
     d.last_registered, d.rebuild_started, d.rebuild_kind, d.host_move \
     FROM domain d LEFT JOIN domain_lock dl ON dl.domain_id=d.id \
     LEFT JOIN bases ON bases.domain_id=d.id \
     LEFT JOIN observations ON observations.domain_id=d.id \
     LEFT JOIN relations ON relations.domain_id=d.id \
     LEFT JOIN links ON links.domain_id=d.id ORDER BY d.id";

/// The sync stamp an apply writes when it changed the index, when the domain
/// has none yet, or when the one it has is older than `$4`: one primary-key
/// seek. `$3` is whether it changed.
#[doc(hidden)]
pub const RECORD_SYNC_SQL: &str = "UPDATE domain SET last_sync=$1 WHERE id=$2 \
     AND ($3 OR last_sync IS NULL OR last_sync < $4)";

/// The on-disk snapshot behind [`ReadStore::file_stamps`].
///
/// The snapshot names what is on disk, so it is the base rows and only the base
/// rows. The sync driver derives its deletes by subtracting the walk from this
/// map, so a draft here - a row that is on nobody's disk - would be proposed as
/// a deletion on every single sync, and a draft at a base path would corrupt
/// change detection outright.
#[doc(hidden)]
pub const FILE_STAMPS_SQL: &str =
    "SELECT path, mtime, size, sha256 FROM engram WHERE domain_id=$1 AND actor = ''";

/// The rows behind [`ReadStore::engram_paths`]: the base rows alone.
#[doc(hidden)]
pub const ENGRAM_PATHS_SQL: &str = "SELECT id, path FROM engram WHERE domain_id=$1 AND actor = ''";

/// The gate's fast path: base engram rows whose first path segment is the
/// Reflection folder in any ASCII letter case (R82). A seek on the full key of
/// `idx_engram_reflection_head` (v24), whose expression is this one byte for
/// byte; a rewrite of either side turns every gate into a walk of the
/// domain's rows, which `tests/it/plans.rs` catches. `COLLATE "C"` folds
/// ASCII only, as `is_under_reflections` does, whatever the database collation.
#[doc(hidden)]
pub const ENGRAM_ROWS_UNDER_REFLECTIONS_SQL: &str = "SELECT path FROM engram WHERE domain_id=$1 AND actor = '' AND lower(substr(path, 1, 12) COLLATE \"C\") = 'reflections/' LIMIT $2";

/// Whether one path holds a base engram row, behind [`ReadStore::base_paths`]:
/// a full-key seek of the unique `idx_engram_path_actor`, run once per path,
/// reading no body.
#[doc(hidden)]
pub const BASE_PATH_SQL: &str =
    "SELECT 1 FROM engram WHERE domain_id=$1 AND path=$2 AND actor = '' LIMIT 1";

/// One cited engram by permalink, behind [`ReadStore::cited_engrams`]: a
/// full-key seek of the unique `idx_engram_permalink_actor`, run once per
/// permalink. A plain equality rather than an `IN` list, which turso would
/// back with an ephemeral table.
#[doc(hidden)]
pub const CITED_ENGRAM_SQL: &str = "SELECT permalink, title, status, sha256, mtime FROM engram WHERE domain_id=$1 AND permalink=$2 AND actor = ''";

/// Whether the domain has any base engram row: an empty one takes the disk walk.
#[doc(hidden)]
pub const HAS_ENGRAM_ROWS_SQL: &str =
    "SELECT 1 FROM engram WHERE domain_id=$1 AND actor = '' LIMIT 1";

/// Whether a domain holds a base engram of one type, behind
/// [`ReadStore::has_engram_of_type`]: stopped at the first row.
#[doc(hidden)]
pub const HAS_ENGRAM_OF_TYPE_SQL: &str = "SELECT 1 FROM engram e JOIN domain d ON d.id=e.domain_id \
     WHERE d.name=$1 AND e.actor = '' AND e.engram_type=$2 LIMIT 1";

/// The reflection rows without their text, behind
/// [`ReadStore::list_reflection_stamps`]; the method sorts them by path.
#[doc(hidden)]
pub const REFLECTION_STAMPS_SQL: &str =
    "SELECT path, title, sha256, size, modified FROM reflection WHERE domain_id=$1";

/// Whether the domain has any reflection row, half of
/// [`ReadStore::has_reflection_rows`].
#[doc(hidden)]
pub const HAS_REFLECTION_PAGE_SQL: &str = "SELECT 1 FROM reflection WHERE domain_id=$1 LIMIT 1";

/// Whether the domain has any Reflection file row, the other half of
/// [`ReadStore::has_reflection_rows`].
#[doc(hidden)]
pub const HAS_REFLECTION_ASSET_SQL: &str =
    "SELECT 1 FROM reflection_asset WHERE domain_id=$1 LIMIT 1";

/// The base screen of every statement that resolves a base reference
/// ([`crate::store::reference_match`]): `e.actor = ''`, spelled so that no
/// index can serve it and only the address decides the index.
///
/// On a table without statistics each equality is estimated at one row in
/// 200, two of them at one in 40,000. The plain screen is one such equality,
/// so `domain_id` and the actor alone looked as good as the address itself:
/// through the partial `idx_engram_base_path_c`, whose condition the constant
/// proves, or through a unique index with the address skipped. Either reads
/// the whole domain. A first load is one transaction and has no statistics
/// until it commits, so each reference read every engram, once per arm. As an
/// expression the screen is only a filter: an address has one row per actor
/// that holds it, so there is next to nothing to filter.
#[doc(hidden)]
pub const REFERENCE_BASE_SCREEN: &str = "e.actor || '' = ''";

/// The probe behind every upsert, the twin of the turso one: two arms, each a
/// seek of its own unique index on the domain and the address. Run with
/// `persistent(false)` (see `upsert_row`), so it is planned for the table as
/// it is and for the values it is given. Two of them are kept from the index
/// choice:
///
/// - the actor, spelled as an expression for the reason
///   [`REFERENCE_BASE_SCREEN`] gives: a first load read every row loaded so
///   far per upsert (4 to 50 ms each at 15,000 engrams, 2026-12-29).
/// - the domain, behind a subselect the planner does not look into. Beside
///   older statistics a new domain's id is a value they have never seen,
///   estimated at one row, so `idx_engram_domain` looked as cheap as the
///   address. Unseen, the domain is estimated as an average one.
#[doc(hidden)]
pub const UPSERT_PROBE_SQL: &str = "SELECT id, path FROM engram \
     WHERE domain_id=(SELECT $1::bigint) AND path=$2 AND actor || '' = $4 \
     UNION ALL SELECT id, path FROM engram \
     WHERE domain_id=(SELECT $1::bigint) AND permalink=$3 AND actor || '' = $4";

/// The probe behind [`ReadStore::folder_holds_other`]: one base row under a folder
/// other than the write's own path, at any depth, never a reserved name. The
/// range is over `path COLLATE "C"`, the bytewise order that keeps every path
/// under `notes/` between `notes/` and `notes0`, and `idx_engram_base_path_c`
/// (migration v19, partial on `actor = ''`) is the index that seeks it
/// (pinned in `tests/it/plans.rs`).
#[doc(hidden)]
pub const FOLDER_HOLDS_OTHER_SQL: &str = "SELECT 1 FROM engram e WHERE e.domain_id=$1 AND e.actor = '' \
     AND e.path COLLATE \"C\" >= $2 AND e.path COLLATE \"C\" < $3 \
     AND e.path <> $4 \
     AND right(e.path, 9) <> '/index.md' AND right(e.path, 7) <> '/log.md' \
     LIMIT 1";

/// The read behind [`ReadStore::contradiction_pairs_scored`], one domain's pair
/// rows for one model through `idx_contradiction_pair_domain`. The Turso text
/// with `$n` placeholders.
#[doc(hidden)]
pub const CONTRADICTION_PAIRS_SCORED_SQL: &str = "SELECT cp.engram_a, cp.engram_b, cp.checksum_a, cp.checksum_b FROM contradiction_pair cp \
     WHERE cp.domain_id=$1 AND cp.model=$2 ORDER BY cp.engram_a, cp.engram_b";

/// The sweep's read behind [`ReadStore::contradictions`], through
/// `idx_contradiction_domain`. The floor applies to the higher reading order.
#[doc(hidden)]
pub const CONTRADICTIONS_SQL: &str = "SELECT cn.engram_a, cn.engram_b, cn.line_a, cn.line_b, cn.hash_a, cn.hash_b, \
     cn.score_ab, cn.score_ba, cn.similarity, cn.period FROM contradiction cn \
     WHERE cn.domain_id=$1 AND cn.model=$2 AND (cn.score_ab >= $3 OR cn.score_ba >= $3) \
     ORDER BY cn.engram_a, cn.engram_b, cn.line_a, cn.line_b";

/// The pair row [`Store::replace_contradictions`] writes, stored only while
/// both engrams still exist: a delete that lands while a batch scores the
/// pair stores nothing instead of failing on the foreign key. Each `EXISTS`
/// seeks the engram primary key.
///
/// -- actor: by id - both engrams are named by their ids, which are base
/// rows: drafts are never scored.
#[doc(hidden)]
pub const INSERT_CONTRADICTION_PAIR_SQL: &str = "INSERT INTO contradiction_pair (domain_id, engram_a, engram_b, checksum_a, checksum_b, cosine, model, scored_at) \
     SELECT $1, $2, $3, $4, $5, $6, $7, $8 \
     WHERE EXISTS (SELECT 1 FROM engram e WHERE e.id=$2) AND EXISTS (SELECT 1 FROM engram e WHERE e.id=$3)";

/// One pair's line rows for one model, deleted by
/// [`Store::replace_contradictions`] before a rescore and by
/// [`Store::delete_contradiction_pair`]: the primary key serves all three
/// columns.
#[doc(hidden)]
pub const DELETE_PAIR_CONTRADICTIONS_SQL: &str =
    "DELETE FROM contradiction WHERE engram_a=$1 AND engram_b=$2 AND model=$3";

/// One pair row for one model, deleted like [`DELETE_PAIR_CONTRADICTIONS_SQL`]
/// through the primary key `(engram_a, engram_b, model)`.
#[doc(hidden)]
pub const DELETE_CONTRADICTION_PAIR_SQL: &str =
    "DELETE FROM contradiction_pair WHERE engram_a=$1 AND engram_b=$2 AND model=$3";

/// One engram's line rows, deleted by [`Store::delete_engram`]: the primary
/// key serves `engram_a`, `idx_contradiction_engram_b` serves `engram_b`.
#[doc(hidden)]
pub const DELETE_ENGRAM_CONTRADICTIONS_SQL: &str =
    "DELETE FROM contradiction WHERE engram_a=$1 OR engram_b=$1";

/// One engram's pair rows, deleted by [`Store::delete_engram`]: the primary
/// key serves `engram_a`, `idx_contradiction_pair_engram_b` serves `engram_b`.
#[doc(hidden)]
pub const DELETE_ENGRAM_CONTRADICTION_PAIRS_SQL: &str =
    "DELETE FROM contradiction_pair WHERE engram_a=$1 OR engram_b=$1";

/// The wikilinks that name one engram, unbound by [`Store::delete_engram`]
/// and [`Store::clear_overlay_entry`] through `idx_link_to`. See the turso
/// twin.
#[doc(hidden)]
pub const UNBIND_INBOUND_LINKS_SQL: &str = "UPDATE link SET to_id = NULL WHERE to_id = $1";

/// The relation twin, through `idx_relation_to`.
#[doc(hidden)]
pub const UNBIND_INBOUND_RELATIONS_SQL: &str = "UPDATE relation SET to_id = NULL WHERE to_id = $1";

/// The wikilinks from other domains that name an engram of a domain being
/// cleared, unbound by [`Store::clear_domain`] before the engram rows go.
/// See the turso twin.
// -- actor: all - the clear takes every actor's engram rows in the domain,
// so every reference that named one of them is unbound, a draft's too.
#[doc(hidden)]
pub const CLEAR_DOMAIN_UNBIND_INBOUND_LINKS_SQL: &str =
    "UPDATE link SET to_id = NULL WHERE to_id IN (SELECT id FROM engram WHERE domain_id = $1)";

/// The relation twin, through `idx_relation_to`.
// -- actor: all - the clear takes every actor's engram rows in the domain,
// so every reference that named one of them is unbound, a draft's too.
#[doc(hidden)]
pub const CLEAR_DOMAIN_UNBIND_INBOUND_RELATIONS_SQL: &str =
    "UPDATE relation SET to_id = NULL WHERE to_id IN (SELECT id FROM engram WHERE domain_id = $1)";

/// The read behind [`ReadStore::scored_pair_count`], through
/// `idx_contradiction_pair_model`: unlike [`CONTRADICTION_PAIRS_SCORED_SQL`],
/// this names no domain, so it cannot seek `idx_contradiction_pair_domain`,
/// which leads with `domain_id`. Called on every `ctl status` and every
/// daemon-mode `doctor` run.
#[doc(hidden)]
pub const SCORED_PAIR_COUNT_SQL: &str = "SELECT COUNT(*) FROM contradiction_pair WHERE model=$1";

/// One domain's line rows, deleted by [`Store::clear_contradictions`] through
/// `idx_contradiction_domain`.
#[doc(hidden)]
pub const CLEAR_DOMAIN_CONTRADICTIONS_SQL: &str = "DELETE FROM contradiction WHERE domain_id=$1";

/// One domain's pair rows, deleted by [`Store::clear_contradictions`] through
/// `idx_contradiction_pair_domain`.
#[doc(hidden)]
pub const CLEAR_DOMAIN_CONTRADICTION_PAIRS_SQL: &str =
    "DELETE FROM contradiction_pair WHERE domain_id=$1";

/// Every line row, deleted by [`Store::clear_contradictions`] with no domain
/// named: the contradiction check's off switch, a full pass by design.
#[doc(hidden)]
pub const CLEAR_ALL_CONTRADICTIONS_SQL: &str = "DELETE FROM contradiction";

/// Every pair row, deleted by [`Store::clear_contradictions`] with no domain
/// named: the contradiction check's off switch, a full pass by design.
#[doc(hidden)]
pub const CLEAR_ALL_CONTRADICTION_PAIRS_SQL: &str = "DELETE FROM contradiction_pair";

/// The pruning read behind [`ReadStore::observation_vector_hashes`]: the primary
/// key `(model, hash)` serves `model=$1` as its leading column.
#[doc(hidden)]
pub const OBSERVATION_VECTOR_HASHES_SQL: &str =
    "SELECT ov.hash FROM observation_vector ov WHERE ov.model=$1";

/// The presence check behind [`ReadStore::observation_vectors_present`] for `n`
/// hashes, through the primary key.
#[doc(hidden)]
pub fn observation_vectors_present_sql(n: usize) -> String {
    format!(
        "SELECT ov.hash FROM observation_vector ov WHERE ov.model=$1 AND ov.hash IN ({})",
        placeholders(2, n)
    )
}

/// The read behind [`ReadStore::observation_vectors`] for `n` hashes.
#[doc(hidden)]
pub fn observation_vectors_sql(n: usize) -> String {
    format!(
        "SELECT ov.hash, ov.dims, ov.vector FROM observation_vector ov \
         WHERE ov.model=$1 AND ov.hash IN ({})",
        placeholders(2, n)
    )
}

/// The prune behind [`Store::delete_observation_vectors`] for `n` hashes.
#[doc(hidden)]
pub fn delete_observation_vectors_sql(n: usize) -> String {
    format!(
        "DELETE FROM observation_vector WHERE model=$1 AND hash IN ({})",
        placeholders(2, n)
    )
}

/// The delete behind [`Store::delete_observation_vectors_except`]: every
/// other model's line vectors, a full pass by design, once per process.
#[doc(hidden)]
pub const DELETE_OBSERVATION_VECTORS_EXCEPT_SQL: &str =
    "DELETE FROM observation_vector WHERE model <> $1";

/// The delete behind [`Store::clear_observation_vectors`]: every line vector,
/// the contradiction check's off switch.
#[doc(hidden)]
pub const CLEAR_OBSERVATION_VECTORS_SQL: &str = "DELETE FROM observation_vector";

/// The vector half of a reflection search: the closest chunk of each section
/// of one domain's pages. Two narrow columns and the distance go into the
/// grouping sorter, never a chunk's text (the turso sorter spill rule of
/// `semantic_phase1_sql`), and the `LIMIT` bounds it. The `100` is
/// `rank::SEMANTIC_TOPK` written out so the statement stays a `const`; a unit
/// test in `reflection.rs` holds the two together.
///
/// `COLLATE "C"` pins the path tiebreak to byte order, the order turso's
/// TEXT sorts in.
#[doc(hidden)]
pub const REFLECTION_VECTOR_SQL: &str = "SELECT rc.path, rc.section_ord, min(rc.embedding <=> $1) AS dist \
     FROM reflection_chunk rc \
     WHERE rc.domain_id=$2 AND rc.embedding IS NOT NULL AND rc.model=$3 AND rc.dims=$4 \
     GROUP BY rc.path, rc.section_ord ORDER BY dist ASC, rc.path COLLATE \"C\" ASC, rc.section_ord ASC LIMIT 100";

/// The aggregate behind [`ReadStore::embedding_coverage_in`] on the engram chunks:
/// one domain's chunks grouped by model and width, each group with its row
/// count and its embedded count. A chunk has no domain of its own, so the
/// engram row carries it; every actor's rows count, as the embedding backlog
/// does.
// -- actor: all - a draft's chunks reach the same embedding backlog a base
// row's do, so the coverage counts every actor's rows, as the table-wide count does.
#[doc(hidden)]
pub const ENGRAM_COVERAGE_SQL: &str = "SELECT c.model, c.dims, count(*), count(c.embedding) \
     FROM chunk c JOIN engram e ON e.id=c.engram_id WHERE e.domain_id=$1 \
     GROUP BY c.model, c.dims";

/// The aggregate behind [`ReadStore::embedding_coverage_in`] on the reflection chunks: one domain's reflection
/// chunks grouped by model and width, each group with its row count and its
/// embedded count. A chunk not embedded yet has no model and no width, so it
/// lands in the one group whose embedded count is 0. The domain index serves
/// the domain and hands the groups over in order.
#[doc(hidden)]
pub const REFLECTION_COVERAGE_SQL: &str = "SELECT rc.model, rc.dims, count(*), count(rc.embedding) \
     FROM reflection_chunk rc WHERE rc.domain_id=$1 GROUP BY rc.model, rc.dims";

/// The address lookup behind [`ReadStore::find_engram`].
///
/// A permalink hit wins over a title hit; among title hits the lowest path
/// wins, and `LIMIT 1` makes that tie-break the whole answer, so the path key
/// is pinned to `COLLATE "C"` to match turso's byte order. That pin is the one
/// difference from the turso text, and it is why the two are two constants.
///
/// The tie-break is deliberately NOT the one `reference_match` uses - it ties
/// by `e.id` - so where two engrams in one domain share a title, the oldest of
/// them answers a reference and the byte-first of them answers a lookup.
#[doc(hidden)]
pub const FIND_ENGRAM_SQL: &str = "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
     FROM engram e JOIN domain d ON d.id=e.domain_id \
     WHERE e.actor = '' AND d.name=$1 AND (e.permalink=$2 OR lower(e.title)=lower($2)) \
     ORDER BY CASE WHEN e.permalink=$2 THEN 0 ELSE 1 END, e.path COLLATE \"C\" LIMIT 1";

/// The listing behind [`ReadStore::list_engrams`], for the filters the caller built.
#[doc(hidden)]
pub fn list_engrams_sql(clauses: &str) -> String {
    format!(
        "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
         FROM engram e JOIN domain d ON d.id=e.domain_id WHERE e.actor = '' AND {clauses} \
         ORDER BY e.path COLLATE \"C\""
    )
}

/// The folder derivation inside [`ReadStore::browse_level`]: each first segment
/// below the prefix with how many rows sit under it at any depth, read out of
/// the path column alone.
///
/// `rel` is the relative-path expression and `under` the under-prefix filter,
/// both built by the method. The claim on `browse_level` - that no body is read
/// to learn a folder exists - holds exactly while `idx_engram_path_actor`
/// covers this on its `(domain_id, path)` prefix.
#[doc(hidden)]
pub fn folder_level_sql(rel: &str, under: &str) -> String {
    format!(
        "SELECT split_part({rel}, '/', 1) AS folder, count(*) \
         FROM engram e JOIN domain d ON d.id=e.domain_id \
         WHERE e.actor = '' AND {under} AND strpos({rel}, '/') > 0 \
         GROUP BY 1"
    )
}

/// The sweep's dangling-reference read behind [`ReadStore::unresolved_refs`].
///
/// The turso query, column for column. The kind discriminator is cast to `int8`
/// so `cell_i64` decodes it (a bare integer literal is `int4`), and the prose
/// arm reports `links_to`, the same relation type the graph gives a wikilink
/// edge. Both arms filter on `to_id IS NULL` and the source domain, which is
/// exactly the pair of partial unresolved indexes.
///
/// The compound select is wrapped so the sort keys can carry an explicit
/// `COLLATE "C"`: turso sorts TEXT byte-wise, while a postgres database created
/// under a locale collation sorts `Beta.md` after `alpha.md`, so without the pin
/// the two backends would return the same rows in different orders on any
/// domain with a mixed-case path. Turso keeps the flat form because BINARY is
/// already its default. The sort is (path, line, kind, target) on both.
#[doc(hidden)]
pub fn unresolved_refs_sql(src_screen: &str, rel_pending: &str, link_pending: &str) -> String {
    format!(
        "SELECT u.engram_id, u.kind, u.rel_type, u.to_domain, u.to_target, u.line, u.path, u.to_raw, \
                u.to_alias, u.to_whole \
         FROM ( \
           SELECT r.engram_id, 0::int8 AS kind, r.rel_type, r.to_domain, r.to_target, \
                  r.line, e.path, r.to_raw, r.to_alias, r.to_whole \
           FROM relation r JOIN engram e ON e.id=r.engram_id \
           WHERE {src_screen} AND {rel_pending} AND r.domain_id=$1 \
           UNION ALL \
           SELECT l.engram_id, 1::int8, 'links_to', l.to_domain, l.to_target, l.line, e.path, \
                  l.to_raw, l.to_alias, l.to_whole \
           FROM link l JOIN engram e ON e.id=l.engram_id \
           WHERE {src_screen} AND {link_pending} AND l.domain_id=$1 \
         ) u \
         ORDER BY u.path COLLATE \"C\", u.line, u.kind, u.to_target COLLATE \"C\""
    )
}

/// The per-domain twin read behind [`ReadStore::lead_vectors`]: one row per engram
/// whose first chunk carries an embedding for the model asked about.
///
/// This selects the raw `embedding` column, whose type includes the column's
/// typmod, so it is the second of the two statements in this module exposed to
/// `ensure_embedding_width`'s DDL-vs-cached-plan hazard (see the module doc, and
/// `replace_chunks` for the first). `lead_vectors` therefore runs it with
/// `.persistent(false)`, so whichever pooled connection runs it next plans it
/// against the current column shape instead of raising "cached plan must not
/// change result type".
#[doc(hidden)]
pub fn lead_vectors_sql(actor_screen: &str) -> String {
    format!(
        "SELECT c.engram_id, c.dims, c.embedding FROM chunk c \
         JOIN engram e ON e.id=c.engram_id \
         WHERE {actor_screen} AND e.domain_id=$1 AND c.seq=0 AND c.model=$2 \
           AND c.embedding IS NOT NULL \
         ORDER BY c.engram_id ASC"
    )
}

/// A `reflection_reconcile` row: path, last reconciled, outcome, pact hash
/// and version.
type ReconcileTuple = (String, String, String, String, String);

fn reconcile_of(
    (path, last_reconciled, outcome, pact_hash, version): ReconcileTuple,
) -> ReflectionReconcile {
    ReflectionReconcile {
        path,
        last_reconciled,
        outcome,
        pact_hash,
        version,
    }
}

#[async_trait]
impl ReadStore for PostgresStore {
    async fn domain_spellings(&self) -> Result<Vec<(String, DomainId)>> {
        let mut conn = self.acquire().await?;
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT spelling, domain_id FROM domain_spelling ORDER BY spelling COLLATE \"C\"",
        )
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows
            .into_iter()
            .map(|(spelling, id)| (spelling, DomainId(id)))
            .collect())
    }

    async fn meta_values(&self) -> Result<Vec<(EngramId, String, String)>> {
        let mut conn = self.acquire().await?;
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT engram_id, key, value FROM engram_meta_value \
             ORDER BY engram_id, key COLLATE \"C\", value COLLATE \"C\"",
        )
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows
            .into_iter()
            .map(|(id, key, value)| (EngramId(id), key, value))
            .collect())
    }

    async fn engrams_referencing_domains(
        &self,
        spellings: &[String],
    ) -> Result<Vec<(String, String)>> {
        if spellings.is_empty() {
            return Ok(Vec::new());
        }
        let list = placeholders(1, spellings.len());
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        let params = spellings.iter().map(|s| Param::Text(s.clone())).collect();
        let mut found: std::collections::BTreeSet<(String, String)> =
            query_all(&mut *c, &referencing_domains_sql(&list), params)
                .await?
                .iter()
                .map(|r| {
                    (
                        cell_text(r, 0).unwrap_or_default(),
                        cell_text(r, 1).unwrap_or_default(),
                    )
                })
                .collect();
        // The URL half. `strpos` for the reason `engrams_mentioning` gives, and
        // the body is read back only for the rows whose text holds a needle, so
        // the scan can rule out a longer name that starts with a spelling.
        let needles = domain_url_needles(spellings);
        let predicate = (1..=needles.len())
            .map(|i| format!("strpos(ec.content, ${i}) > 0"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let rows = query_all(
            &mut *c,
            &format!(
                "SELECT d.name, e.path, ec.content \
                 FROM engram e JOIN engram_content ec ON ec.engram_id=e.id \
                      JOIN domain d ON d.id=e.domain_id \
                 WHERE e.actor = '' AND ({predicate})"
            ),
            needles.into_iter().map(Param::Text).collect(),
        )
        .await?;
        for r in &rows {
            if names_a_domain_url(&cell_text(r, 2).unwrap_or_default(), spellings) {
                found.insert((
                    cell_text(r, 0).unwrap_or_default(),
                    cell_text(r, 1).unwrap_or_default(),
                ));
            }
        }
        Ok(found.into_iter().collect())
    }

    async fn spelled_references(
        &self,
        domain: DomainId,
        spellings: &[String],
    ) -> Result<Vec<SpelledRef>> {
        if spellings.is_empty() {
            return Ok(Vec::new());
        }
        let list = placeholders(2, spellings.len());
        let mut params = vec![Param::Int(domain.0)];
        params.extend(spellings.iter().map(|s| Param::Text(s.clone())));
        let mut conn = self.acquire().await?;
        let rows = query_all(conn.as_mut(), &spelled_references_sql("$1", &list), params).await?;
        // Sorted here rather than in SQL, so the order is byte order on both
        // backends without a collation clause.
        let mut refs: Vec<(String, SpelledRef)> = rows
            .iter()
            .map(|r| {
                (
                    cell_text(r, 4).unwrap_or_default(),
                    SpelledRef {
                        from: EngramId(cell_i64(r, 0).unwrap_or(0)),
                        line: cell_i64(r, 1).unwrap_or(0).max(0) as usize,
                        spelling: cell_text(r, 2).unwrap_or_default(),
                        raw: cell_text(r, 3).unwrap_or_default(),
                        alias: cell_text(r, 5),
                        whole: cell_text(r, 6),
                    },
                )
            })
            .collect();
        refs.sort_by(|(pa, a), (pb, b)| (pa, a.line, &a.raw).cmp(&(pb, b.line, &b.raw)));
        Ok(refs.into_iter().map(|(_, r)| r).collect())
    }

    async fn domain_id(&self, name: &str) -> Result<Option<DomainId>> {
        // The read-only twin of the upsert above: an unregistered name is an
        // ordinary answer rather than an error, so this fetches optionally
        // instead of insisting on a row the way the insert can.
        let mut conn = self.acquire().await?;
        let row: Option<(i64,)> = sqlx::query_as("SELECT id FROM domain WHERE name=$1")
            .bind(name)
            .fetch_optional(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(row.map(|r| DomainId(r.0)))
    }

    async fn file_stamps(&self, domain: DomainId) -> Result<HashMap<String, FileStamp>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(FILE_STAMPS_SQL)
            .bind(domain.0)
            .fetch_all(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        let mut out = HashMap::with_capacity(rows.len());
        for r in &rows {
            let Some(path) = cell_text(r, 0) else {
                continue;
            };
            out.insert(
                path,
                FileStamp {
                    mtime: cell_i64(r, 1).unwrap_or(0),
                    size: cell_i64(r, 2).unwrap_or(0).max(0) as u64,
                    sha256: cell_text(r, 3).unwrap_or_default(),
                },
            );
        }
        Ok(out)
    }

    async fn engram_paths(&self, domain: DomainId) -> Result<Vec<(EngramId, String)>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(ENGRAM_PATHS_SQL)
            .bind(domain.0)
            .fetch_all(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(rows
            .iter()
            .filter_map(|r| Some((EngramId(cell_i64(r, 0)?), cell_text(r, 1)?)))
            .collect())
    }

    async fn engram_rows_under_reflections(
        &self,
        domain: DomainId,
        limit: usize,
    ) -> Result<Vec<String>> {
        let mut conn = self.acquire().await?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = query_all(
            conn.as_mut(),
            ENGRAM_ROWS_UNDER_REFLECTIONS_SQL,
            vec![Param::Int(domain.0), Param::Int(limit)],
        )
        .await?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn has_engram_rows(&self, domain: DomainId) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let rows = query_all(
            conn.as_mut(),
            HAS_ENGRAM_ROWS_SQL,
            vec![Param::Int(domain.0)],
        )
        .await?;
        Ok(!rows.is_empty())
    }

    async fn has_engram_of_type(&self, domain: &str, engram_type: &str) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let rows = query_all(
            conn.as_mut(),
            HAS_ENGRAM_OF_TYPE_SQL,
            vec![
                Param::Text(domain.to_string()),
                Param::Text(engram_type.to_string()),
            ],
        )
        .await?;
        Ok(!rows.is_empty())
    }

    async fn has_reflection_rows(&self, domain: DomainId) -> Result<bool> {
        let mut conn = self.acquire().await?;
        for sql in [HAS_REFLECTION_PAGE_SQL, HAS_REFLECTION_ASSET_SQL] {
            if !query_all(conn.as_mut(), sql, vec![Param::Int(domain.0)])
                .await?
                .is_empty()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn base_paths(&self, domain: DomainId, paths: &[String]) -> Result<HashSet<String>> {
        let wanted: BTreeSet<&str> = paths.iter().map(String::as_str).collect();
        let mut out = HashSet::new();
        if wanted.is_empty() {
            return Ok(out);
        }
        let mut conn = self.acquire().await?;
        for path in wanted {
            let rows = query_all(
                conn.as_mut(),
                BASE_PATH_SQL,
                vec![Param::Int(domain.0), Param::Text(path.to_string())],
            )
            .await?;
            if !rows.is_empty() {
                out.insert(path.to_string());
            }
        }
        Ok(out)
    }

    async fn cited_engrams(
        &self,
        domain: DomainId,
        permalinks: &[String],
    ) -> Result<Vec<CitedEngram>> {
        let wanted: std::collections::BTreeSet<&str> =
            permalinks.iter().map(String::as_str).collect();
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.acquire().await?;
        let mut out = Vec::with_capacity(wanted.len());
        for permalink in wanted {
            let rows = query_all(
                conn.as_mut(),
                CITED_ENGRAM_SQL,
                vec![Param::Int(domain.0), Param::Text(permalink.to_string())],
            )
            .await?;
            if let Some(r) = rows.first() {
                out.push(CitedEngram {
                    permalink: cell_text(r, 0).unwrap_or_default(),
                    title: cell_text(r, 1).unwrap_or_default(),
                    status: cell_text(r, 2).unwrap_or_default(),
                    sha256: cell_text(r, 3).unwrap_or_default(),
                    mtime: cell_i64(r, 4).unwrap_or(0),
                });
            }
        }
        Ok(out)
    }

    async fn engram_content(&self, domain: DomainId, path: &str) -> Result<Option<String>> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query(
            "SELECT COALESCE(ec.content, '') FROM engram e \
             LEFT JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.domain_id=$1 AND e.path=$2 AND e.actor = ''",
        )
        .bind(domain.0)
        .bind(path)
        .fetch_optional(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(row.and_then(|r| cell_text(&r, 0)))
    }

    async fn all_engram_contents(&self, domain: DomainId) -> Result<Vec<StoredEngram>> {
        let mut conn = self.acquire().await?;
        // Deliberately unordered in SQL and sorted by path in Rust, mirroring
        // the Turso backend: this projection carries every body in the domain
        // and an `ORDER BY path` sorts all of them. The caller's contract (a
        // path-ordered listing) is unchanged, and sorting in Rust makes the two
        // backends agree byte for byte, where Postgres' locale collation could
        // otherwise differ from turso's binary one.
        let rows = sqlx::query(
            "SELECT e.path, e.permalink, COALESCE(ec.content, ''), e.sha256, e.actor, \
             e.tombstone, e.id FROM engram e \
             LEFT JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.domain_id=$1 AND e.actor = ''",
        )
        .bind(domain.0)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        // Each row goes as soon as it is mapped, so the domain's texts are not
        // held twice.
        let mut out: Vec<StoredEngram> = rows
            .into_iter()
            .map(|row| stored_engram_from_row(&row))
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    async fn derived_rows(&self, domain: DomainId, paths: &[String]) -> Result<Vec<DerivedRow>> {
        let mut rows = DerivedRows::default();
        let mut conn = self.acquire().await?;
        let [engram, children @ ..] = DERIVED_ROWS_SQL;
        // Planned on every call, as the upsert probe is: a generic plan made
        // while a table was empty would walk it for every later batch.
        let found = sqlx::query(engram)
            .persistent(false)
            .bind(domain.0)
            .bind(paths)
            .fetch_all(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        for r in &found {
            let (id, record) = derived_record(r);
            rows.push(id, record);
        }
        drop(found);
        let ids = rows.ids();
        for (n, sql) in children.into_iter().enumerate() {
            let found = sqlx::query(sql)
                .persistent(false)
                .bind(&ids)
                .fetch_all(conn.as_mut())
                .await
                .map_err(IndexError::from)?;
            for r in &found {
                derived_child(&mut rows, n + 1, r);
            }
        }
        Ok(rows.finish())
    }

    async fn reflection_chunks(
        &self,
        domain: DomainId,
        path: &str,
    ) -> Result<Vec<NewReflectionChunk>> {
        let mut conn = self.acquire().await?;
        let rows = query_all(
            conn.as_mut(),
            REFLECTION_CHUNKS_SQL,
            vec![Param::Int(domain.0), Param::Text(path.to_string())],
        )
        .await?;
        Ok(rows.iter().map(reflection_chunk_from_row).collect())
    }

    async fn lookup_id(&self, domain: &str, permalink: &str) -> Result<Option<EngramId>> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query(
            "SELECT e.id FROM engram e JOIN domain d ON d.id=e.domain_id \
             WHERE d.name=$1 AND e.permalink=$2 AND e.actor = ''",
        )
        .bind(domain)
        .bind(permalink)
        .fetch_optional(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(row.and_then(|r| cell_i64(&r, 0)).map(EngramId))
    }

    async fn find_engram(&self, domain: &str, key: &str) -> Result<Option<EngramDescriptor>> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query(FIND_ENGRAM_SQL)
            .bind(domain)
            .bind(key)
            .fetch_optional(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(row.as_ref().map(descriptor_from_row))
    }

    async fn find_engram_any(&self, key: &str) -> Result<Vec<EngramDescriptor>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(
            "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
             FROM engram e JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (e.permalink=$1 OR lower(e.title)=lower($1)) \
             ORDER BY CASE WHEN e.permalink=$1 THEN 0 ELSE 1 END, \
                      d.name COLLATE \"C\", e.path COLLATE \"C\"",
        )
        .bind(key)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows.iter().map(descriptor_from_row).collect())
    }

    async fn list_engrams(
        &self,
        domain: &str,
        path_prefix: Option<&str>,
        engram_type: Option<&str>,
    ) -> Result<Vec<EngramDescriptor>> {
        let mut clauses = vec!["d.name=$1".to_string()];
        let mut params = vec![Param::Text(domain.to_string())];
        let mut n = 2;
        if let Some(prefix) = path_prefix.filter(|p| !p.is_empty()) {
            clauses.push(path_prefix_like(n, false));
            params.push(Param::Text(format!("{}%", like_escape(prefix))));
            n += 1;
        }
        if let Some(t) = engram_type {
            clauses.push(format!("e.engram_type=${n}"));
            params.push(Param::Text(t.to_string()));
        }
        let sql = list_engrams_sql(&clauses.join(" AND "));
        let mut conn = self.acquire().await?;
        let rows = query_all(conn.as_mut(), &sql, params).await?;
        Ok(rows.iter().map(descriptor_from_row).collect())
    }

    async fn browse_level(
        &self,
        domain: &str,
        path_prefix: Option<&str>,
        depth: usize,
        limit: usize,
    ) -> Result<BrowseLevel> {
        // The trailing slash is what makes the prefix a folder, so it is added
        // here when a caller left it off rather than trusted: without it the
        // folder derivation would cut its first segment out of a `rel` that
        // starts with a slash and report a folder with no name.
        let prefix = folder_slash(path_prefix.unwrap_or_default());
        let depth = depth.max(1);
        let escaped = like_escape(&prefix);

        // Under the prefix. The pattern is escaped, so a folder named `50%` is
        // a folder rather than a wildcard, and both sides are lowered so the
        // filter folds case (see `path_prefix_like`).
        // Bound values are collected as text and turned into parameters at each
        // use: three queries share this filter, and `Param` is not `Clone`.
        let mut clauses = vec!["d.name=$1".to_string()];
        let mut binds = vec![domain.to_string()];
        let mut n = 2;
        if !prefix.is_empty() {
            clauses.push(path_prefix_like(n, false));
            binds.push(format!("{escaped}%"));
            n += 1;
        }
        let under = clauses.join(" AND ");
        let bound =
            |values: &[String]| -> Vec<Param> { values.iter().cloned().map(Param::Text).collect() };

        // The level itself: no more than `depth` segments below the prefix. A
        // path with at least `depth` slashes under the prefix matches
        // `<prefix>%/%` with one `/%` per level, so excluding that pattern is
        // the depth cut - pushed into SQL rather than applied after the fact,
        // because a cap over unfiltered rows could otherwise spend the whole
        // page on engrams too deep to show. It folds case exactly as the
        // under-prefix clause does, and that is not optional: folding one and
        // not the other would let a case-variant path pass the folded
        // under-prefix test AND pass the unfolded depth cut, landing an engram
        // two levels down in a one-level listing - a leak that does not exist
        // while neither side folds.
        let mut level = clauses.clone();
        let mut level_binds = binds.clone();
        level.push(path_prefix_like(n, true));
        level_binds.push(format!("{escaped}%{}", "/%".repeat(depth)));
        let level = level.join(" AND ");

        let mut conn = self.acquire().await?;
        // The count runs under exactly the filter the page runs under, so a
        // truncated level can say how much it is not showing without the two
        // queries ever disagreeing.
        let total = scalar_i64(
            conn.as_mut(),
            &format!(
                "SELECT count(*) FROM engram e JOIN domain d ON d.id=e.domain_id \
                 WHERE e.actor = '' AND {level}"
            ),
            bound(&level_binds),
        )
        .await?
        .max(0) as usize;

        let rows = query_all(
            conn.as_mut(),
            &format!(
                "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
                 FROM engram e JOIN domain d ON d.id=e.domain_id \
                 WHERE e.actor = '' AND {level} \
                 ORDER BY e.path COLLATE \"C\" LIMIT {limit}"
            ),
            bound(&level_binds),
        )
        .await?;
        let engrams: Vec<EngramDescriptor> = rows.iter().map(descriptor_from_row).collect();

        // The folder names come from the path column alone - the distinct first
        // segment below the prefix - so no body is read to learn that a folder
        // exists and the row cap above can never hide one. `substr` and `strpos`
        // count characters, so the offset is a character count.
        //
        // The offset is the caller's prefix length, and the folded filter above
        // admits rows whose own leading characters are a case VARIANT of that
        // prefix rather than the prefix itself. It still cuts in the right place
        // for one reason only: every fold in play is LENGTH-PRESERVING (the
        // per-character mappings of the locales in use map one code point to
        // one). A provider whose `lower()` is not - an ICU build folding U+0130
        // to two code points - would cut here in the wrong place and derive a
        // wrong or empty folder name. That is what a future reader has to
        // re-check, not where the number came from.
        let rel = format!("substr(e.path, {})", prefix.chars().count() + 1);
        let folder_rows = query_all(
            conn.as_mut(),
            &folder_level_sql(&rel, &under),
            bound(&binds),
        )
        .await?;
        let folder_counts: std::collections::BTreeMap<String, usize> = folder_rows
            .iter()
            .filter_map(|r| {
                let name = cell_text(r, 0)?;
                Some((name, cell_i64(r, 1).unwrap_or(0).max(0) as usize))
            })
            .collect();
        let mut folders: Vec<String> = folder_counts.keys().cloned().collect();
        // Sorted here rather than in SQL, so both backends order folder names
        // by bytes without either dialect's collation having a say.
        folders.sort();

        Ok(BrowseLevel {
            engrams,
            folders,
            folder_counts,
            total,
        })
    }

    async fn engrams_with_tag(
        &self,
        tag: &str,
        domain: Option<&str>,
    ) -> Result<Vec<EngramDescriptor>> {
        let mut params = vec![Param::Text(tag.to_lowercase())];
        let mut where_domain = String::new();
        if let Some(d) = domain {
            where_domain = " AND d.name=$2".to_string();
            params.push(Param::Text(d.to_string()));
        }
        let sql = format!(
            "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
             FROM engram e JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (EXISTS (SELECT 1 FROM engram_tag et JOIN tag t ON t.id=et.tag_id \
                            WHERE et.engram_id=e.id AND t.name=$1) \
                 OR EXISTS (SELECT 1 FROM observation_tag ot JOIN tag t ON t.id=ot.tag_id \
                            JOIN observation o ON o.id=ot.observation_id \
                            WHERE o.engram_id=e.id AND t.name=$1)){where_domain} \
             ORDER BY d.name COLLATE \"C\", e.path COLLATE \"C\""
        );
        let mut conn = self.acquire().await?;
        let rows = query_all(conn.as_mut(), &sql, params).await?;
        Ok(rows.iter().map(descriptor_from_row).collect())
    }

    async fn tag_aliases(&self, domains: Option<&[String]>) -> Result<Vec<(String, String)>> {
        // SELECT DISTINCT so an all-domain sweep unions duplicate pairs across
        // domains into one; the ORDER BY makes the binding order deterministic
        // for expansion and the vocabulary surface.
        //
        // The distinct select is wrapped so both sort keys can carry an explicit
        // `COLLATE "C"`: Postgres refuses an ORDER BY expression that is not in a
        // DISTINCT select list, and a positional key cannot carry a collation at
        // all. Turso keeps the flat positional form because BINARY is already its
        // default.
        let mut params: Vec<Param> = Vec::new();
        let where_domain = match domains {
            Some(names) if !names.is_empty() => {
                let ph: Vec<String> = names
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        params.push(Param::Text(name.clone()));
                        format!("${}", i + 1)
                    })
                    .collect();
                format!(
                    " JOIN domain d ON d.id=ta.domain_id WHERE d.name IN ({})",
                    ph.join(",")
                )
            }
            _ => String::new(),
        };
        let sql = format!(
            "SELECT a.alias, a.canonical FROM ( \
               SELECT DISTINCT ta.alias, ta.canonical FROM tag_alias ta{where_domain} \
             ) a ORDER BY a.alias COLLATE \"C\", a.canonical COLLATE \"C\""
        );
        let mut conn = self.acquire().await?;
        let rows = query_all(conn.as_mut(), &sql, params).await?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    cell_text(r, 0).unwrap_or_default(),
                    cell_text(r, 1).unwrap_or_default(),
                )
            })
            .collect())
    }

    async fn inbound_refs(
        &self,
        engram_id: EngramId,
        domain_id: DomainId,
        permalink: &str,
        title: &str,
    ) -> Result<Vec<InboundRef>> {
        let mut conn = self.acquire().await?;
        // The kind discriminator is cast to `int8`: a bare Postgres integer
        // literal is `int4`, which `cell_i64` (`try_get::<Option<i64>>`) fails to
        // decode, collapsing every ref to kind 0 (relation). The cast matches
        // `outbound_refs`. Ordered by source domain then path so
        // `read_engram`'s capped sample is deterministic across both backends.
        //
        // The compound select is wrapped so both text sort keys can carry an
        // explicit `COLLATE "C"`, which a positional key cannot: `read_engram`
        // shows only the first five of these, so a locale collation would not
        // just reorder the list, it would hand the user a different five than
        // Turso does. Turso keeps the flat positional form because BINARY is
        // already its default.
        let rows = sqlx::query(
            "SELECT i.name, i.domain_id, i.path, i.to_target, i.kind, i.to_domain FROM ( \
               SELECT d.name AS name, r.domain_id AS domain_id, e.path AS path, \
                      r.to_target AS to_target, 0::int8 AS kind, r.to_domain AS to_domain \
               FROM relation r JOIN engram e ON e.id=r.engram_id \
                    JOIN domain d ON d.id=e.domain_id \
               WHERE e.actor = '' AND (r.to_id=$1 \
                  OR (r.to_id IS NULL AND r.domain_id=$2 AND r.to_domain IS NULL \
                      AND (r.to_target=$3 OR lower(r.to_target)=lower($4)))) \
               UNION ALL \
               SELECT d.name, l.domain_id, e.path, l.to_target, 1::int8, l.to_domain \
               FROM link l JOIN engram e ON e.id=l.engram_id \
                    JOIN domain d ON d.id=e.domain_id \
               WHERE e.actor = '' AND (l.to_id=$1 \
                  OR (l.to_id IS NULL AND l.domain_id=$2 AND l.to_domain IS NULL \
                      AND (l.to_target=$3 OR lower(l.to_target)=lower($4)))) \
             ) i ORDER BY i.name COLLATE \"C\", i.path COLLATE \"C\"",
        )
        .bind(engram_id.0)
        .bind(domain_id.0)
        .bind(permalink)
        .bind(title)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows
            .iter()
            .map(|r| InboundRef {
                src_domain: cell_text(r, 0).unwrap_or_default(),
                src_domain_id: DomainId(cell_i64(r, 1).unwrap_or(0)),
                src_path: cell_text(r, 2).unwrap_or_default(),
                to_target: cell_text(r, 3).unwrap_or_default(),
                to_domain: cell_text(r, 5),
                kind: if cell_i64(r, 4).unwrap_or(0) == 0 {
                    EdgeKind::Relation
                } else {
                    EdgeKind::Link
                },
            })
            .collect())
    }

    async fn engrams_mentioning(&self, needle: &str) -> Result<Vec<ContentMention>> {
        // `strpos` rather than `LIKE`, for the reason the turso twin gives for
        // `instr`: `%` and `_` in the needle are literal here. Both sort keys
        // pinned to `COLLATE "C"` so the order matches turso's byte order.
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(
            "SELECT d.name, e.domain_id, e.path \
             FROM engram e JOIN engram_content ec ON ec.engram_id=e.id \
                  JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND strpos(ec.content, $1) > 0 \
             ORDER BY d.name COLLATE \"C\", e.path COLLATE \"C\"",
        )
        .bind(needle)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows
            .iter()
            .map(|r| ContentMention {
                domain: cell_text(r, 0).unwrap_or_default(),
                domain_id: DomainId(cell_i64(r, 1).unwrap_or(0)),
                path: cell_text(r, 2).unwrap_or_default(),
            })
            .collect())
    }

    async fn inbound_page(&self, query: InboundQuery<'_>) -> Result<InboundPage> {
        // The Turso twin's query, param for param; see it for what the
        // predicate is and why it is `inbound_refs`'s unchanged. Two things are
        // this backend's own: the relation label is cast to `text` so the union
        // of a column and a literal has a type, and every text sort key carries
        // an explicit `COLLATE "C"`, because a locale collation here would not
        // merely reorder a page - it would hand a reader a different page than
        // Turso does under the same offset.
        let source = format!(
            "SELECT d.name AS domain, e.permalink AS permalink, e.title AS title, \
                    e.path AS path, e.status AS status, r.rel_type AS rel \
             FROM relation r JOIN engram e ON e.id=r.engram_id JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (r.to_id=$1 \
                OR (r.to_id IS NULL AND r.domain_id=$2 AND r.to_domain IS NULL \
                    AND (r.to_target=$3 OR lower(r.to_target)=lower($4)))) \
             UNION ALL \
             SELECT d.name, e.permalink, e.title, e.path, e.status, '{LINKS_TO}'::text \
             FROM link l JOIN engram e ON e.id=l.engram_id JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (l.to_id=$1 \
                OR (l.to_id IS NULL AND l.domain_id=$2 AND l.to_domain IS NULL \
                    AND (l.to_target=$3 OR lower(l.to_target)=lower($4))))"
        );
        let target = || {
            vec![
                Param::Int(query.engram_id.0),
                Param::Int(query.domain_id.0),
                Param::Text(query.permalink.to_string()),
                Param::Text(query.title.to_string()),
            ]
        };

        // The filters are held as values and bound freshly per statement: the
        // count and the page take the same list, and `Param` is deliberately
        // not `Clone` (it carries embedding vectors elsewhere).
        let rel = query.rel.filter(|r| !r.is_empty()).map(str::to_string);
        let pattern = query
            .q
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|text| format!("%{}%", like_escape(&text.to_lowercase())));
        let mut clauses: Vec<String> = Vec::new();
        let mut n = 5;
        // The visibility exclusion, bound first so the summary below - which
        // takes no reader-chosen filter - can bind exactly this prefix.
        let mut exclude_sql = String::new();
        if !query.exclude_domains.is_empty() {
            let holes: Vec<String> = query
                .exclude_domains
                .iter()
                .enumerate()
                .map(|(i, _)| format!("${}", n + i))
                .collect();
            exclude_sql = format!("i.domain NOT IN ({})", holes.join(", "));
            clauses.push(exclude_sql.clone());
            n += query.exclude_domains.len();
        }
        let excluded = || {
            let mut params = target();
            for domain in query.exclude_domains {
                params.push(Param::Text(domain.clone()));
            }
            params
        };
        if rel.is_some() {
            clauses.push(format!("i.rel=${n}"));
            n += 1;
        }
        if pattern.is_some() {
            clauses.push(format!(
                "(lower(i.title) LIKE ${n} ESCAPE '\\' OR lower(i.path) LIKE ${} ESCAPE '\\')",
                n + 1
            ));
            n += 2;
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let filtered = || {
            let mut params = excluded();
            if let Some(rel) = &rel {
                params.push(Param::Text(rel.clone()));
            }
            if let Some(pattern) = &pattern {
                params.push(Param::Text(pattern.clone()));
                params.push(Param::Text(pattern.clone()));
            }
            params
        };

        let mut conn = self.acquire().await?;
        let total = scalar_i64(
            conn.as_mut(),
            &format!("SELECT COUNT(*) FROM ({source}) i{where_sql}"),
            filtered(),
        )
        .await?
        .max(0) as usize;

        let (limit, offset) = page_window(query.page, query.limit);
        let mut paged = filtered();
        paged.push(Param::Int(limit));
        paged.push(Param::Int(offset));
        let rows = query_all(
            conn.as_mut(),
            &format!(
                "SELECT i.domain, i.permalink, i.title, i.path, i.status, i.rel \
                 FROM ({source}) i{where_sql} \
                 ORDER BY i.title COLLATE \"C\", i.permalink COLLATE \"C\", \
                          i.domain COLLATE \"C\", i.rel COLLATE \"C\" \
                 LIMIT ${n} OFFSET ${}",
                n + 1
            ),
            paged,
        )
        .await?;
        let hits = rows
            .iter()
            .map(|r| InboundHit {
                domain: cell_text(r, 0).unwrap_or_default(),
                permalink: cell_text(r, 1).unwrap_or_default(),
                title: cell_text(r, 2).unwrap_or_default(),
                path: cell_text(r, 3).unwrap_or_default(),
                status: cell_text(r, 4).unwrap_or_default(),
                rel: cell_text(r, 5).unwrap_or_default(),
            })
            .collect();

        // The Turso twin's summary: over the unfiltered set, because the
        // caller filters *with* it, minus the domains the caller may not see.
        let summary_sql = if exclude_sql.is_empty() {
            String::new()
        } else {
            format!(" WHERE {exclude_sql}")
        };
        let summary = query_all(
            conn.as_mut(),
            &format!(
                "SELECT i.rel, COUNT(*) FROM ({source}) i{summary_sql} GROUP BY i.rel \
                 ORDER BY COUNT(*) DESC, i.rel COLLATE \"C\""
            ),
            excluded(),
        )
        .await?;
        let types = summary
            .iter()
            .map(|r| NamedCount {
                name: cell_text(r, 0).unwrap_or_default(),
                count: cell_i64(r, 1).unwrap_or(0),
            })
            .collect();

        Ok(InboundPage { total, types, hits })
    }

    async fn outbound_refs(
        &self,
        engram_id: EngramId,
        actor: Option<&str>,
    ) -> Result<Vec<OutboundRef>> {
        // Relation rows then link rows for one engram, each row decoded
        // identically: line, kind discriminator, rel_type (NULL for a link),
        // target text, target domain and a resolved flag derived from whether the
        // forward reference has been bound to a `to_id`. The integer literals are
        // cast to `int8` so `cell_i64` decodes them; ordered by source line.
        //
        // With an actor the flag is derived in that actor's view instead, and
        // the stored column is left exactly as it is: this is a reading of one
        // row by one reader, never a rebinding.
        let mut params = vec![Param::Int(engram_id.0)];
        let mut n = 2usize;
        let (rel_resolved, link_resolved) = actor_verdicts(actor, &mut params, &mut n);
        let mut conn = self.acquire().await?;
        let rows = query_all(
            conn.as_mut(),
            &format!(
                "SELECT r.line AS line, 0::int8 AS kind, r.rel_type, r.to_target, r.to_domain, \
                    ({rel_resolved})::int8 AS resolved, r.to_whole \
             FROM relation r WHERE r.engram_id=$1 \
             UNION ALL \
             SELECT l.line, 1::int8, NULL, l.to_target, l.to_domain, \
                    ({link_resolved})::int8, l.to_whole \
             FROM link l WHERE l.engram_id=$1 \
             ORDER BY line"
            ),
            params,
        )
        .await?;
        Ok(rows.iter().map(outbound_ref_from_row).collect())
    }

    async fn unresolved_refs(
        &self,
        domain: DomainId,
        actor: Option<&str>,
    ) -> Result<Vec<UnresolvedRef>> {
        // What the two arms are and why they are shaped this way is on
        // `unresolved_refs_sql`, which holds the statement. With an actor the
        // source join carries their screen and "is this dangling" is asked in
        // their view rather than off the stored column, exactly as in the turso
        // twin.
        let mut params = vec![Param::Int(domain.0)];
        let mut n = 2usize;
        let src_screen = search::actor_screen_on("e", actor, &mut params, &mut n);
        let (rel_pending, link_pending) = pending_predicates(actor, &mut params, &mut n);
        let mut conn = self.acquire().await?;
        let rows = query_all(
            conn.as_mut(),
            &unresolved_refs_sql(&src_screen, &rel_pending, &link_pending),
            params,
        )
        .await?;
        Ok(rows.iter().map(unresolved_ref_from_row).collect())
    }

    async fn search_with_candidate_cap(
        &self,
        query: &SearchQuery,
        candidate_cap: usize,
    ) -> Result<Page<SearchHit>> {
        // Compute the coverage snapshot for the semantic and hybrid modes (which
        // gate on embedding staleness) BEFORE acquiring the search connection:
        // embedding_coverage() acquires its own connection, and holding two
        // acquisitions at once would relock the tx mutex on the pinned path. The
        // cache makes this essentially free once effective_mode has warmed it, and
        // folds the old second aggregate scan into the same shared snapshot. The
        // lexical modes never touch embeddings, so they skip the snapshot.
        let coverage = match query.mode {
            SearchMode::Semantic | SearchMode::Hybrid => Some(self.search_coverage(query).await?),
            _ => None,
        };
        // Load the alias map only when the query filters on tags, so every other
        // search pays nothing. Scoped to the query's domains, so a search over B
        // never folds through A's map. Load it BEFORE acquiring the search
        // connection, since `tag_aliases` acquires its own and holding two at
        // once would relock the tx mutex on the pinned path.
        let aliases = if query_uses_tags(query) {
            AliasMap::from_pairs(&self.tag_aliases(query.domains.as_deref()).await?)
        } else {
            AliasMap::default()
        };
        let mut conn = self.acquire().await?;
        search::run_search(
            conn.as_mut(),
            query,
            coverage.as_ref(),
            &aliases,
            candidate_cap,
        )
        .await
    }

    async fn neighbors(
        &self,
        ids: &[EngramId],
        depth: u8,
        actor: Option<&str>,
    ) -> Result<GraphSlice> {
        let mut conn = self.acquire().await?;
        search::neighbors(conn.as_mut(), ids, depth, actor).await
    }

    async fn recent(&self, filter: &RecentFilter) -> Result<Vec<EngramSummary>> {
        let mut where_clauses: Vec<String> = Vec::new();
        let mut params: Vec<Param> = Vec::new();
        let mut n = 1;

        if let Some(domains) = &filter.domains
            && !domains.is_empty()
        {
            let placeholders: Vec<String> = domains
                .iter()
                .map(|d| {
                    params.push(Param::Text(d.clone()));
                    let p = format!("${n}");
                    n += 1;
                    p
                })
                .collect();
            where_clauses.push(format!("d.name IN ({})", placeholders.join(",")));
        }
        if let Some(after) = &filter.after {
            where_clauses.push(format!("e.recorded_at >= ${n}"));
            params.push(Param::Text(after.clone()));
            n += 1;
        }
        if let Some(types) = &filter.engram_types
            && !types.is_empty()
        {
            let placeholders: Vec<String> = types
                .iter()
                .map(|t| {
                    params.push(Param::Text(t.clone()));
                    let p = format!("${n}");
                    n += 1;
                    p
                })
                .collect();
            where_clauses.push(format!("e.engram_type IN ({})", placeholders.join(",")));
        }

        // The base predicate is the clause that is always present, so the
        // reader-chosen filters join it rather than standing alone.
        where_clauses.insert(0, "e.actor = ''".to_string());
        let where_sql = format!("WHERE {}", where_clauses.join(" AND "));
        let limit = if filter.limit == 0 { 20 } else { filter.limit };
        // Both sort keys are TEXT, and the `LIMIT` makes their order decide which
        // rows come back at all, so both are pinned to `COLLATE "C"` to match
        // Turso's byte order: engrams recorded on the same day are separated by
        // the permalink tie-break alone. `NULLS LAST` is pinned for the same
        // reason: Postgres puts a NULL first under `DESC` where SQLite puts it
        // last, so an undated engram led a recency answer here and ended one
        // on Turso.
        let sql = format!(
            "SELECT d.name, e.permalink, e.title, e.engram_type, e.status, e.recorded_at, \
             (SELECT string_agg(t.name, ',') FROM engram_tag et JOIN tag t ON t.id=et.tag_id WHERE et.engram_id=e.id) \
             FROM engram e JOIN domain d ON d.id=e.domain_id {where_sql} \
             ORDER BY e.recorded_at COLLATE \"C\" DESC NULLS LAST, \
             e.permalink COLLATE \"C\" ASC LIMIT {limit}"
        );
        let mut conn = self.acquire().await?;
        let rows = query_all(conn.as_mut(), &sql, params).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            out.push(EngramSummary {
                domain: cell_text(r, 0).unwrap_or_default(),
                permalink: cell_text(r, 1).unwrap_or_default(),
                title: cell_text(r, 2).unwrap_or_default(),
                engram_type: cell_text(r, 3).unwrap_or_default(),
                status: cell_text(r, 4).unwrap_or_default(),
                recorded_at: cell_text(r, 5),
                tags: cell_text(r, 6)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.split(',').map(str::to_string).collect())
                    .unwrap_or_default(),
            });
        }
        Ok(out)
    }

    async fn chunks_needing_embedding_in(
        &self,
        table: ChunkTable,
        model: &str,
        domains: Option<&[DomainId]>,
        limit: usize,
        after: Option<(i64, i64)>,
    ) -> Result<Vec<ChunkJob>> {
        // The base predicate is unchanged; an optional domain scope adds an
        // `engram_id IN (SELECT id FROM engram WHERE domain_id IN (...))` clause
        // so a non-host embeds only the chunks it owns. An empty scope matches
        // nothing (this instance hosts nothing embeddable). The keyset cursor
        // and the page limit ride on top of the same ordering the query always
        // had, so a paged pass sees the same jobs in the same order.
        //
        // This projection carries `text`, and the `ORDER BY` may sort. It stays
        // bounded because there is no `GROUP BY` and the `LIMIT` is always
        // present, so the plan is a top-N sort over one page of chunk texts,
        // each capped by the chunker's token budget. Never add a `GROUP BY`
        // here, and never drop the `LIMIT`.
        let chunk = chunk_sql(table);
        let mut sql = String::from(chunk.needing);
        let mut params = vec![Param::Text(model.to_string())];
        let mut n = 2;
        if let Some(ids) = domains {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            let placeholders: Vec<String> = ids
                .iter()
                .map(|id| {
                    params.push(Param::Int(id.0));
                    let p = format!("${n}");
                    n += 1;
                    p
                })
                .collect();
            // The scope clause's actor note sits on `CHUNK_SQL`.
            sql.push_str(chunk.needing_scope_head);
            sql.push_str(&placeholders.join(","));
            sql.push_str(chunk.needing_scope_tail);
        }
        let owner = chunk.owner_col;
        if let Some((owner_id, seq)) = after {
            sql.push_str(&format!(
                " AND ({owner} > ${n} OR ({owner} = ${} AND seq > ${}))",
                n + 1,
                n + 2
            ));
            params.push(Param::Int(owner_id));
            params.push(Param::Int(owner_id));
            params.push(Param::Int(seq));
            n += 3;
        }
        sql.push_str(&format!(" ORDER BY {owner}, seq LIMIT ${n}"));
        params.push(Param::Int(i64::try_from(limit).unwrap_or(i64::MAX)));
        let mut conn = self.acquire().await?;
        let rows = query_all(conn.as_mut(), &sql, params).await?;
        Ok(rows
            .iter()
            .map(|r| ChunkJob {
                chunk_id: cell_i64(r, 0).unwrap_or(0),
                engram_id: cell_i64(r, 1).unwrap_or(0),
                seq: cell_i64(r, 2).unwrap_or(0),
                text: cell_text(r, 3).unwrap_or_default(),
                text_hash: cell_text(r, 4).unwrap_or_default(),
            })
            .collect())
    }

    async fn embedding_coverage_in(
        &self,
        table: ChunkTable,
        domains: Option<&[DomainId]>,
    ) -> Result<EmbeddingCoverage> {
        if let Some(domains) = domains {
            return self.compute_coverage_in(table, domains).await;
        }
        if let Some(cov) = self.coverage.get(table) {
            return Ok(cov);
        }
        let cov = self.compute_coverage(table).await?;
        match &self.reader_generation {
            Some(seen) => {
                self.coverage
                    .fill_from_reader(table, cov.clone(), seen.load(Ordering::Acquire))
            }
            None => self.coverage.fill_from_writer(table, cov.clone()),
        }
        Ok(cov)
    }

    async fn lead_vectors(
        &self,
        domain: DomainId,
        model: &str,
        actor: Option<&str>,
    ) -> Result<Vec<LeadVector>> {
        let mut conn = self.acquire().await?;
        let mut params = vec![Param::Int(domain.0), Param::Text(model.to_string())];
        let mut n = 3usize;
        let actor_screen = search::actor_screen_on("e", actor, &mut params, &mut n);
        let sql = lead_vectors_sql(&actor_screen);
        // Never cached: the statement returns the raw embedding column, whose
        // type a width change alters (see `lead_vectors_sql`).
        let rows = bind_all(sqlx::query(AssertSqlSafe(sql)).persistent(false), params)
            .fetch_all(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let (Some(id), Some(dims)) = (cell_i64(r, 0), cell_i64(r, 1)) else {
                continue;
            };
            let Some(vector) = r.try_get::<Option<pgvector::Vector>, _>(2).ok().flatten() else {
                continue;
            };
            let vector = vector.to_vec();
            if vector.len() != dims as usize {
                tracing::warn!(
                    engram_id = id,
                    dims,
                    stored = vector.len(),
                    "skipping a lead vector whose stored width disagrees with its dims column"
                );
                continue;
            }
            out.push(LeadVector {
                engram_id: EngramId(id),
                dims: dims as usize,
                vector,
            });
        }
        Ok(out)
    }

    async fn contradiction_pairs_scored(
        &self,
        domain: DomainId,
        model: &str,
    ) -> Result<Vec<ScoredPair>> {
        let mut conn = self.acquire().await?;
        let rows = query_all(
            conn.as_mut(),
            CONTRADICTION_PAIRS_SCORED_SQL,
            vec![Param::Int(domain.0), Param::Text(model.to_string())],
        )
        .await?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some(ScoredPair {
                    a: EngramId(cell_i64(r, 0)?),
                    b: EngramId(cell_i64(r, 1)?),
                    checksum_a: cell_text(r, 2)?,
                    checksum_b: cell_text(r, 3)?,
                })
            })
            .collect())
    }

    async fn contradictions(
        &self,
        domain: DomainId,
        model: &str,
        min_score: f32,
    ) -> Result<Vec<ContradictionRow>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(CONTRADICTIONS_SQL)
            .bind(domain.0)
            .bind(model)
            .bind(f64::from(min_score))
            .fetch_all(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some(ContradictionRow {
                    a: EngramId(cell_i64(r, 0)?),
                    b: EngramId(cell_i64(r, 1)?),
                    line_a: cell_i64(r, 2)? as usize,
                    line_b: cell_i64(r, 3)? as usize,
                    hash_a: cell_text(r, 4)?,
                    hash_b: cell_text(r, 5)?,
                    score_ab: cell_real(r, 6)? as f32,
                    score_ba: cell_real(r, 7)? as f32,
                    similarity: cell_real(r, 8)? as f32,
                    period: cell_i64(r, 9)? != 0,
                })
            })
            .collect())
    }

    async fn scored_pair_count(&self, model: &str) -> Result<u64> {
        let mut conn = self.acquire().await?;
        let n = scalar_i64(
            conn.as_mut(),
            SCORED_PAIR_COUNT_SQL,
            vec![Param::Text(model.to_string())],
        )
        .await?;
        Ok(n.max(0) as u64)
    }

    async fn observation_vectors_present(
        &self,
        model: &str,
        hashes: &[String],
    ) -> Result<HashSet<String>> {
        let mut out = HashSet::with_capacity(hashes.len());
        if hashes.is_empty() {
            return Ok(out);
        }
        let mut conn = self.acquire().await?;
        for run in hashes.chunks(OBSERVATION_VECTOR_CHUNK) {
            let sql = observation_vectors_present_sql(run.len());
            let mut q = sqlx::query(AssertSqlSafe(sql.as_str())).bind(model);
            for h in run {
                q = q.bind(h);
            }
            for r in q.fetch_all(conn.as_mut()).await.map_err(IndexError::from)? {
                if let Some(h) = cell_text(&r, 0) {
                    out.insert(h);
                }
            }
        }
        Ok(out)
    }

    async fn observation_vectors(
        &self,
        model: &str,
        hashes: &[String],
    ) -> Result<HashMap<String, Vec<f32>>> {
        let mut out = HashMap::with_capacity(hashes.len());
        if hashes.is_empty() {
            return Ok(out);
        }
        let mut conn = self.acquire().await?;
        for run in hashes.chunks(OBSERVATION_VECTOR_CHUNK) {
            let sql = observation_vectors_sql(run.len());
            let mut q = sqlx::query(AssertSqlSafe(sql.as_str())).bind(model);
            for h in run {
                q = q.bind(h);
            }
            for r in q.fetch_all(conn.as_mut()).await.map_err(IndexError::from)? {
                let (Some(hash), Some(dims)) = (cell_text(&r, 0), cell_i64(&r, 1)) else {
                    continue;
                };
                let Ok(bytes) = r.try_get::<Vec<u8>, _>(2) else {
                    continue;
                };
                let vector = crate::store::unpack_f32_le(&bytes);
                if vector.len() as i64 != dims {
                    tracing::warn!(
                        hash = %hash,
                        dims,
                        stored = vector.len(),
                        "skipping a line vector whose stored width disagrees with its dims column"
                    );
                    continue;
                }
                out.insert(hash, vector);
            }
        }
        Ok(out)
    }

    async fn observation_vector_hashes(&self, model: &str) -> Result<Vec<String>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(OBSERVATION_VECTOR_HASHES_SQL)
            .bind(model)
            .fetch_all(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn parse_generation(&self, domain: DomainId) -> Result<u32> {
        let mut conn = self.acquire().await?;
        let row: Option<(i64,)> = sqlx::query_as("SELECT parse_generation FROM domain WHERE id=$1")
            .bind(domain.0)
            .fetch_optional(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(row.map(|(g,)| u32::try_from(g).unwrap_or(0)).unwrap_or(0))
    }

    async fn overlay_entry(
        &self,
        domain: DomainId,
        actor: &str,
        path: &str,
    ) -> Result<Option<StoredEngram>> {
        if actor.is_empty() {
            return Ok(None);
        }
        let mut conn = self.acquire().await?;
        let row = sqlx::query(
            "SELECT e.path, e.permalink, COALESCE(ec.content, ''), e.sha256, e.actor, \
             e.tombstone, e.id FROM engram e \
             LEFT JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.domain_id=$1 AND e.actor=$2 AND e.path=$3",
        )
        .bind(domain.0)
        .bind(actor)
        .bind(path)
        .fetch_optional(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(row.as_ref().map(stored_engram_from_row))
    }

    async fn overlay_entries(&self, domain: DomainId, actor: &str) -> Result<Vec<StoredEngram>> {
        if actor.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.acquire().await?;
        // Unordered in SQL and sorted by path in Rust, for the reason
        // `all_engram_contents` spells out: this projection carries bodies.
        let rows = sqlx::query(
            "SELECT e.path, e.permalink, COALESCE(ec.content, ''), e.sha256, e.actor, \
             e.tombstone, e.id FROM engram e \
             LEFT JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.domain_id=$1 AND e.actor=$2",
        )
        .bind(domain.0)
        .bind(actor)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        let mut out: Vec<StoredEngram> = rows.iter().map(stored_engram_from_row).collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    async fn folder_holds_other(
        &self,
        domain: DomainId,
        prefix: &str,
        except: &str,
    ) -> Result<bool> {
        let (low, high) = crate::store::folder_range(prefix);
        let mut conn = self.acquire().await?;
        let row = sqlx::query(FOLDER_HOLDS_OTHER_SQL)
            .bind(domain.0)
            .bind(low)
            .bind(high)
            .bind(except)
            .fetch_optional(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(row.is_some())
    }

    async fn overlay_paths(&self, domain: DomainId, actor: &str) -> Result<Vec<(String, bool)>> {
        if actor.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(
            "SELECT path, tombstone FROM engram WHERE domain_id=$1 AND actor=$2 \
             ORDER BY path COLLATE \"C\"",
        )
        .bind(domain.0)
        .bind(actor)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows
            .iter()
            .map(|row| {
                (
                    cell_text(row, 0).unwrap_or_default(),
                    row.try_get::<Option<bool>, _>(1)
                        .ok()
                        .flatten()
                        .unwrap_or(false),
                )
            })
            .collect())
    }

    async fn overlay_counts(&self, domain: DomainId) -> Result<Vec<(String, u64)>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(
            "SELECT actor, count(*) FROM engram WHERE domain_id=$1 AND actor <> '' \
             GROUP BY actor",
        )
        .bind(domain.0)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        let mut out: Vec<(String, u64)> = rows
            .iter()
            .filter_map(|r| {
                let actor = cell_text(r, 0)?;
                Some((actor, cell_i64(r, 1).unwrap_or(0).max(0) as u64))
            })
            .collect();
        // Sorted in Rust so both backends order actors by bytes without either
        // dialect's collation having a say.
        out.sort();
        Ok(out)
    }

    async fn store_info(&self) -> Result<StoreInfo> {
        // The active full-text path is the candidate scan on both backends, so
        // hybrid ranking and every search test match across them.
        Ok(StoreInfo {
            fts_mode: FtsMode::CandidateScan,
            schema_version: self.schema_version,
            db_path: self.db_path.clone(),
            db_key: self.db_key.clone(),
            db_size: None,
        })
    }

    async fn domain_stats(&self) -> Result<Vec<DomainStats>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(DOMAIN_STATS_SQL)
            .fetch_all(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(rows
            .iter()
            .map(|r| DomainStats {
                name: cell_text(r, 1).unwrap_or_default(),
                path: cell_text(r, 2).unwrap_or_default(),
                kind: DomainKind::from_stored(&cell_text(r, 3).unwrap_or_default()),
                last_sync: cell_text(r, 4),
                engrams: cell_i64(r, 5).unwrap_or(0),
                observations: cell_i64(r, 6).unwrap_or(0),
                relations: cell_i64(r, 7).unwrap_or(0),
                unresolved_relations: cell_i64(r, 8).unwrap_or(0),
                links: cell_i64(r, 9).unwrap_or(0),
                unresolved_links: cell_i64(r, 10).unwrap_or(0),
                host_instance_id: cell_text(r, 11),
                host_label: cell_text(r, 12),
                host_heartbeat_at: cell_text(r, 13),
                last_registered: cell_text(r, 14),
                rebuild_started: cell_text(r, 15),
                rebuild_kind: cell_text(r, 16),
                only_elsewhere: crate::store::reported_elsewhere(cell_text(r, 17).as_deref()),
            })
            .collect())
    }

    async fn domain_names(&self) -> Result<Vec<String>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query("SELECT name FROM domain ORDER BY name COLLATE \"C\"")
            .fetch_all(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn domains_with_manifest(&self) -> Result<Vec<String>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(crate::store::DOMAINS_WITH_MANIFEST_SQL)
            .fetch_all(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        let mut names: Vec<String> = rows.iter().filter_map(|r| cell_text(r, 0)).collect();
        names.sort();
        Ok(names)
    }

    async fn vocabulary(&self, domain: Option<&str>, actor: Option<&str>) -> Result<Vocabulary> {
        // Six grouped scans mirroring the Turso backend exactly: engram tags,
        // observation tags, observation categories, relation types and the
        // engram `type` and `status` columns. When a domain is named each
        // aggregate joins back to the owning engram's domain by name, so an
        // unknown name matches no rows and the vocabulary comes back empty. The
        // maps are merged and every vector sorted in Rust (see
        // `build_vocabulary`) so the order does not depend on SQL grouping.
        //
        // All six carry the same screen, and with no actor it is the base
        // predicate each of them always carried. The domain name binds first
        // when there is one, so the screen's own placeholder falls after it.
        let mut screen_params: Vec<Param> = Vec::new();
        let mut n = if domain.is_some() { 2usize } else { 1usize };
        let actor_screen = search::actor_screen_on("e", actor, &mut screen_params, &mut n);
        let dparam = || {
            let mut out = match domain {
                Some(d) => vec![Param::Text(d.to_string())],
                None => vec![],
            };
            out.extend(screen_params.iter().cloned());
            out
        };
        // The alias scan names no engram, so it takes the domain name alone:
        // handing it the screen's placeholder would bind a parameter its text
        // never mentions.
        let dname = || match domain {
            Some(d) => vec![Param::Text(d.to_string())],
            None => vec![],
        };
        let decode = |rows: &[PgRow]| -> Vec<(String, i64)> {
            rows.iter()
                .map(|r| {
                    (
                        cell_text(r, 0).unwrap_or_default(),
                        cell_i64(r, 1).unwrap_or(0),
                    )
                })
                .collect()
        };

        let engram_tag_sql = if domain.is_some() {
            format!(
                "SELECT t.name, COUNT(*) FROM engram_tag et \
             JOIN tag t ON t.id=et.tag_id \
             JOIN engram e ON e.id=et.engram_id \
             JOIN domain d ON d.id=e.domain_id \
             WHERE {actor_screen} AND d.name=$1 GROUP BY t.id"
            )
        } else {
            format!(
                "SELECT t.name, COUNT(*) FROM engram_tag et JOIN tag t ON t.id=et.tag_id \
             JOIN engram e ON e.id=et.engram_id \
             WHERE {actor_screen} GROUP BY t.id"
            )
        };
        let obs_tag_sql = if domain.is_some() {
            format!(
                "SELECT t.name, COUNT(*) FROM observation_tag ot \
             JOIN tag t ON t.id=ot.tag_id \
             JOIN observation o ON o.id=ot.observation_id \
             JOIN engram e ON e.id=o.engram_id \
             JOIN domain d ON d.id=e.domain_id \
             WHERE {actor_screen} AND d.name=$1 GROUP BY t.id"
            )
        } else {
            format!(
                "SELECT t.name, COUNT(*) FROM observation_tag ot JOIN tag t ON t.id=ot.tag_id \
             JOIN observation o ON o.id=ot.observation_id \
             JOIN engram e ON e.id=o.engram_id \
             WHERE {actor_screen} GROUP BY t.id"
            )
        };
        let category_sql = if domain.is_some() {
            format!(
                "SELECT o.category, COUNT(*) FROM observation o \
             JOIN engram e ON e.id=o.engram_id \
             JOIN domain d ON d.id=e.domain_id \
             WHERE {actor_screen} AND o.category <> '' AND d.name=$1 GROUP BY o.category"
            )
        } else {
            format!(
                "SELECT o.category, COUNT(*) FROM observation o \
             JOIN engram e ON e.id=o.engram_id \
             WHERE o.category <> '' AND {actor_screen} GROUP BY o.category"
            )
        };
        let rel_sql = if domain.is_some() {
            format!(
                "SELECT r.rel_type, COUNT(*) FROM relation r \
             JOIN domain d ON d.id=r.domain_id \
             JOIN engram e ON e.id=r.engram_id \
             WHERE d.name=$1 AND {actor_screen} GROUP BY r.rel_type"
            )
        } else {
            format!(
                "SELECT r.rel_type, COUNT(*) FROM relation r \
             JOIN engram e ON e.id=r.engram_id \
             WHERE {actor_screen} GROUP BY r.rel_type"
            )
        };
        // The engram `type` and `status` columns, counted as stored: no folding
        // of `stable` and `current` and no retirement filter, because this
        // surface reports what the engrams are literally written in. The empty
        // guard matches the category scan; both columns default to `''`, and a
        // nameless entry would say nothing.
        let type_sql = if domain.is_some() {
            format!(
                "SELECT e.engram_type, COUNT(*) FROM engram e \
             JOIN domain d ON d.id=e.domain_id \
             WHERE {actor_screen} AND e.engram_type <> '' AND d.name=$1 GROUP BY e.engram_type"
            )
        } else {
            format!(
                "SELECT e.engram_type, COUNT(*) FROM engram e \
             WHERE {actor_screen} AND e.engram_type <> '' GROUP BY e.engram_type"
            )
        };
        let status_sql = if domain.is_some() {
            format!(
                "SELECT e.status, COUNT(*) FROM engram e \
             JOIN domain d ON d.id=e.domain_id \
             WHERE {actor_screen} AND e.status <> '' AND d.name=$1 GROUP BY e.status"
            )
        } else {
            format!(
                "SELECT e.status, COUNT(*) FROM engram e \
             WHERE {actor_screen} AND e.status <> '' GROUP BY e.status"
            )
        };
        // The last scan surfaces the derived tag aliases in effect. Scoped by
        // domain name like the counts; `build_vocabulary` dedupes and sorts.
        let alias_sql = if domain.is_some() {
            "SELECT DISTINCT ta.alias, ta.canonical FROM tag_alias ta \
             JOIN domain d ON d.id=ta.domain_id WHERE d.name=$1"
        } else {
            "SELECT DISTINCT ta.alias, ta.canonical FROM tag_alias ta"
        };

        let mut conn = self.acquire().await?;
        let engram_tags = decode(&query_all(conn.as_mut(), &engram_tag_sql, dparam()).await?);
        let observation_tags = decode(&query_all(conn.as_mut(), &obs_tag_sql, dparam()).await?);
        let categories = decode(&query_all(conn.as_mut(), &category_sql, dparam()).await?);
        let relation_types = decode(&query_all(conn.as_mut(), &rel_sql, dparam()).await?);
        let types = decode(&query_all(conn.as_mut(), &type_sql, dparam()).await?);
        let statuses = decode(&query_all(conn.as_mut(), &status_sql, dparam()).await?);
        let aliases: Vec<(String, String)> = query_all(conn.as_mut(), alias_sql, dname())
            .await?
            .iter()
            .map(|r| {
                (
                    cell_text(r, 0).unwrap_or_default(),
                    cell_text(r, 1).unwrap_or_default(),
                )
            })
            .collect();

        Ok(build_vocabulary(
            engram_tags,
            observation_tags,
            categories,
            relation_types,
            types,
            statuses,
            aliases,
        ))
    }

    async fn live_label_holders(&self, label: &str, stale_before: &str) -> Result<Vec<String>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(
            "SELECT DISTINCT holder_instance_id FROM domain_lock WHERE holder_label=$1 AND heartbeat_at>=$2",
        )
        .bind(label)
        .bind(stale_before)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn own_labels(&self, instance_id: &str) -> Result<Vec<String>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(
            "SELECT holder_label FROM domain_lock WHERE holder_instance_id=$1 AND holder_label<>'' \
             UNION SELECT last_host_label FROM domain WHERE last_host_id=$1 AND last_host_label<>''",
        )
        .bind(instance_id)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn domain_host(&self, domain: DomainId) -> Result<Option<DomainHost>> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query(DOMAIN_HOST_SQL)
            .bind(domain.0)
            .fetch_optional(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(row.map(|r| domain_host_of(&r)))
    }

    async fn domain_host_held(&self, domain: DomainId) -> Result<Option<DomainHost>> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query(
            "SELECT holder_instance_id, COALESCE(NULLIF(holder_label,''), holder_instance_id), heartbeat_at, acquired_at FROM domain_lock WHERE domain_id=$1 FOR SHARE",
        )
        .bind(domain.0)
        .fetch_optional(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(row.map(|r| domain_host_of(&r)))
    }

    async fn automation_lease(
        &self,
        domain: DomainId,
        loop_kind: &str,
    ) -> Result<Option<AutomationLease>> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query(AUTOMATION_LEASE_SQL)
            .bind(domain.0)
            .bind(loop_kind)
            .fetch_optional(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        row.map(|r| automation_lease_of(&r)).transpose()
    }

    async fn reflection_reconcile(
        &self,
        domain: DomainId,
        path: &str,
    ) -> Result<Option<ReflectionReconcile>> {
        let mut conn = self.acquire().await?;
        let row: Option<ReconcileTuple> = sqlx::query_as(
            "SELECT path, last_reconciled, outcome, pact_hash, version \
             FROM reflection_reconcile WHERE domain_id=$1 AND path=$2",
        )
        .bind(domain.0)
        .bind(path)
        .fetch_optional(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(row.map(reconcile_of))
    }

    async fn reflection_reconciles(&self, domain: DomainId) -> Result<Vec<ReflectionReconcile>> {
        let mut conn = self.acquire().await?;
        let rows: Vec<ReconcileTuple> = sqlx::query_as(
            "SELECT path, last_reconciled, outcome, pact_hash, version \
             FROM reflection_reconcile WHERE domain_id=$1 ORDER BY path COLLATE \"C\"",
        )
        .bind(domain.0)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows.into_iter().map(reconcile_of).collect())
    }

    async fn reflection_covered(&self, domain: DomainId) -> Result<Vec<ReflectionCovered>> {
        let mut conn = self.acquire().await?;
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT path, permalink, checksum FROM reflection_covered WHERE domain_id=$1 \
             ORDER BY path COLLATE \"C\", permalink COLLATE \"C\"",
        )
        .bind(domain.0)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows
            .into_iter()
            .map(|(path, permalink, checksum)| ReflectionCovered {
                path,
                permalink,
                checksum,
            })
            .collect())
    }

    async fn reflection_dismissals(&self, domain: DomainId) -> Result<Vec<ReflectionDismissal>> {
        let mut conn = self.acquire().await?;
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT folder, version, dismissed_by, dismissed_at FROM reflection_dismissal \
             WHERE domain_id=$1 ORDER BY folder COLLATE \"C\"",
        )
        .bind(domain.0)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows
            .into_iter()
            .map(|(folder, version, by, at)| ReflectionDismissal {
                folder,
                version,
                by,
                at,
            })
            .collect())
    }

    async fn reflection_disclosures(&self, domain: DomainId) -> Result<Vec<(String, String)>> {
        let mut conn = self.acquire().await?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT path, records FROM reflection_disclosure WHERE domain_id=$1 \
             ORDER BY path COLLATE \"C\"",
        )
        .bind(domain.0)
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(rows)
    }

    async fn automation_runs(
        &self,
        domain: DomainId,
        loop_kind: &str,
        limit: usize,
    ) -> Result<Vec<AutomationRun>> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::query(
            "SELECT started_at, ended_at, runner, account, outcome, done, \"left\", \
             judgment_waiting, summary, pr_url, left_items, due_at_start, failure_kind, model_usage \
             FROM automation_run \
             WHERE domain_id=$1 AND loop_kind=$2 ORDER BY id DESC LIMIT $3",
        )
        .bind(domain.0)
        .bind(loop_kind)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        rows.iter().map(automation_run_of).collect()
    }

    async fn last_domain_host(&self, domain: DomainId) -> Result<Option<(String, String)>> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query("SELECT last_host_id, last_host_label FROM domain WHERE id=$1")
            .bind(domain.0)
            .fetch_optional(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(row.and_then(|r| {
            let id = cell_text(&r, 0)?;
            let label = cell_text(&r, 1)
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| id.clone());
            Some((id, label))
        }))
    }

    async fn label_taken(&self, label: &str, instance_id: &str) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query(
            "SELECT EXISTS(SELECT 1 FROM domain_lock WHERE holder_label=$1 AND holder_instance_id<>$2) \
             OR EXISTS(SELECT 1 FROM domain WHERE last_host_label=$1 AND last_host_id<>$2)",
        )
        .bind(label)
        .bind(instance_id)
        .fetch_one(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(row.try_get::<bool, _>(0).unwrap_or(false))
    }

    async fn host_move_text(&self, domain: DomainId) -> Result<Option<String>> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query(HOST_MOVE_SQL)
            .bind(domain.0)
            .fetch_optional(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(row.and_then(|r| cell_text(&r, 0)))
    }

    async fn get_asset(
        &self,
        table: AssetTable,
        domain: DomainId,
        path: &str,
    ) -> Result<Option<AttachmentRow>> {
        let mut conn = self.acquire().await?;
        let row = query_first(
            conn.as_mut(),
            asset_sql(table).get,
            vec![Param::Int(domain.0), Param::Text(path.to_string())],
        )
        .await?;
        Ok(row.as_ref().map(attachment_from_row))
    }

    async fn list_assets(&self, table: AssetTable, domain: DomainId) -> Result<Vec<AttachmentRow>> {
        let mut conn = self.acquire().await?;
        let rows = query_all(
            conn.as_mut(),
            asset_sql(table).list,
            vec![Param::Int(domain.0)],
        )
        .await?;
        Ok(rows.iter().map(attachment_from_row).collect())
    }

    async fn read_attachment_blob(&self, domain: DomainId, path: &str) -> Result<Option<Vec<u8>>> {
        let mut conn = self.acquire().await?;
        let row = query_first(
            conn.as_mut(),
            "SELECT b.content FROM attachment_blob b JOIN attachment a ON a.id=b.attachment_id \
             WHERE a.domain_id=$1 AND a.path=$2",
            vec![Param::Int(domain.0), Param::Text(path.to_string())],
        )
        .await?;
        Ok(row.and_then(|r| r.try_get::<Option<Vec<u8>>, _>(0).ok().flatten()))
    }

    async fn get_reflection(&self, domain: DomainId, path: &str) -> Result<Option<ReflectionRow>> {
        let mut conn = self.acquire().await?;
        let row = query_first(
            conn.as_mut(),
            "SELECT path, title, content, sha256, size, modified FROM reflection \
             WHERE domain_id=$1 AND path=$2",
            vec![Param::Int(domain.0), Param::Text(path.to_string())],
        )
        .await?;
        Ok(row.as_ref().map(reflection_from_row))
    }

    async fn list_reflections(&self, domain: DomainId) -> Result<Vec<ReflectionRow>> {
        let mut conn = self.acquire().await?;
        // `COLLATE "C"` pins byte order, the order Turso's TEXT sorts in.
        let rows = query_all(
            conn.as_mut(),
            "SELECT path, title, content, sha256, size, modified FROM reflection \
             WHERE domain_id=$1 ORDER BY path COLLATE \"C\"",
            vec![Param::Int(domain.0)],
        )
        .await?;
        Ok(rows.iter().map(reflection_from_row).collect())
    }

    async fn list_reflection_stamps(&self, domain: DomainId) -> Result<Vec<ReflectionStamp>> {
        let mut conn = self.acquire().await?;
        let rows = query_all(
            conn.as_mut(),
            REFLECTION_STAMPS_SQL,
            vec![Param::Int(domain.0)],
        )
        .await?;
        let mut stamps: Vec<ReflectionStamp> = rows
            .iter()
            .map(|r| ReflectionStamp {
                path: cell_text(r, 0).unwrap_or_default(),
                title: cell_text(r, 1).unwrap_or_default(),
                sha256: cell_text(r, 2).unwrap_or_default(),
                size: cell_i64(r, 3).unwrap_or(0).max(0) as u64,
                modified: cell_text(r, 4).unwrap_or_default(),
            })
            .collect();
        // Byte order, the order `list_reflections` pins with `COLLATE "C"`;
        // Rust compares strings byte by byte.
        stamps.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(stamps)
    }

    async fn reflection_vector_hits(
        &self,
        domain: DomainId,
        query: &[f32],
        model: &str,
    ) -> Result<Vec<SectionVector>> {
        // A width this domain's vectors do not have is caught here, before
        // the statement runs, as the engram semantic scan relies on too: a
        // read never resizes the column. A domain with no vectors passes,
        // and `rc.dims` keeps every row from the distance, so a query of
        // another width than the column answers no hits rather than an
        // error (`reflection_coverage_is_counted_per_domain`).
        let coverage = self.reflection_coverage(domain).await?;
        crate::rank::check_staleness(&coverage, model, query.len())?;
        let mut conn = self.acquire().await?;
        let rows = query_all(
            conn.as_mut(),
            REFLECTION_VECTOR_SQL,
            vec![
                Param::Vector(pgvector::Vector::from(query.to_vec())),
                Param::Int(domain.0),
                Param::Text(model.to_string()),
                Param::Int(query.len() as i64),
            ],
        )
        .await?;
        Ok(rows
            .iter()
            .map(|r| SectionVector {
                path: cell_text(r, 0).unwrap_or_default(),
                section_ord: cell_i64(r, 1).unwrap_or(0).max(0) as usize,
                similarity: 1.0 - cell_real(r, 2).unwrap_or(1.0),
            })
            .collect())
    }
}

#[async_trait]
impl Store for PostgresStore {
    async fn upsert_domain(
        &self,
        name: &str,
        path: Option<&str>,
        kind: DomainKind,
    ) -> Result<DomainId> {
        // A virtual domain stores `path = NULL`; `kind` discriminates on both
        // backends.
        let mut conn = self.acquire().await?;
        // Every sync of every domain comes through here, and almost every
        // time the row is already exactly this one. Read first and write
        // nothing then: the upsert below rewrites the row even when nothing
        // in it changes, and takes a value from the id sequence even when it
        // inserts nothing.
        // Two point reads, as on turso.
        let existing: Option<(i64, Option<String>, String)> =
            sqlx::query_as("SELECT id, path, kind FROM domain WHERE name=$1")
                .bind(name)
                .fetch_optional(conn.as_mut())
                .await
                .map_err(IndexError::from)?;
        if let Some((id, held_path, held_kind)) = existing
            && held_path.as_deref() == path
            && held_kind == kind_str(kind)
            && sqlx::query("SELECT 1 FROM domain_spelling WHERE spelling=$1")
                .bind(name)
                .fetch_optional(conn.as_mut())
                .await
                .map_err(IndexError::from)?
                .is_some()
        {
            return Ok(DomainId(id));
        }
        // A new row is stamped with the current parser generation, so a fresh
        // index never reparses what it has only just parsed; an existing row
        // keeps the generation it has.
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO domain(name, path, kind, parse_generation) VALUES($1,$2,$3,$4) \
             ON CONFLICT(name) DO UPDATE SET path=EXCLUDED.path, kind=EXCLUDED.kind RETURNING id",
        )
        .bind(name)
        .bind(path)
        .bind(kind_str(kind))
        .bind(i64::from(crystalline_core::PARSE_GENERATION))
        .fetch_one(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        // The row answers to its own name. A spelling another domain already
        // holds is left with it; the name table's refresh settles precedence.
        // No transaction of its own: a sync may already be inside one.
        sqlx::query(
            "INSERT INTO domain_spelling(spelling, domain_id) VALUES($1, $2) \
             ON CONFLICT(spelling) DO NOTHING",
        )
        .bind(name)
        .bind(row.0)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(DomainId(row.0))
    }

    async fn replace_domain_spellings(
        &self,
        spellings: &[(String, DomainId)],
    ) -> Result<Vec<String>> {
        // Every statement below runs on the pinned transaction connection, and
        // each block drops its guard before the next `domain_spellings` read
        // (which pins the same connection) and before the commit.
        let SpellingPlan { rows, scope } = spelling_plan(spellings)?;
        in_transaction(self, async {
            {
                let mut conn = self.acquire().await?;
                for id in &scope {
                    let known: Option<(i64,)> = sqlx::query_as("SELECT id FROM domain WHERE id=$1")
                        .bind(id.0)
                        .fetch_optional(conn.as_mut())
                        .await
                        .map_err(IndexError::from)?;
                    if known.is_none() {
                        return Err(IndexError::Invalid(format!(
                            "no domain row has id {}; sync the domain before recording its spellings",
                            id.0
                        )));
                    }
                }
            }
            let before = self.domain_spellings().await?;
            {
                let mut conn = self.acquire().await?;
                let c = conn.as_mut();
                // The listed domains' spellings go, all but each row's own name.
                for id in &scope {
                    sqlx::query(
                        "DELETE FROM domain_spelling WHERE domain_id=$1 \
                         AND spelling <> (SELECT name FROM domain WHERE id=$1)",
                    )
                    .bind(id.0)
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
                }
                // The list, each spelling taken for its domain from whoever held it.
                for (spelling, id) in &rows {
                    claim_own_spelling(&mut *c, spelling, *id).await?;
                }
                // Then every row's own name, last, so a local name wins over any
                // canonical name or alias on the same spelling - the list's or
                // one recorded earlier, by this instance or another.
                let displaced: Vec<(String, i64)> = sqlx::query_as(
                    "SELECT d.name, d.id FROM domain d WHERE NOT EXISTS \
                     (SELECT 1 FROM domain_spelling s WHERE s.spelling=d.name AND s.domain_id=d.id)",
                )
                .fetch_all(&mut *c)
                .await
                .map_err(IndexError::from)?;
                for (name, id) in displaced {
                    claim_own_spelling(&mut *c, &name, DomainId(id)).await?;
                }
            }
            let after = self.domain_spellings().await?;
            Ok(changed_spellings(&before, &after))
        })
        .await
    }

    async fn reset_references_to_spellings(&self, spellings: &[String]) -> Result<u64> {
        if spellings.is_empty() {
            return Ok(0);
        }
        let list = placeholders(1, spellings.len());
        // -- actor: all - a draft's reference named the spelling too, and binds
        // again through the actor's own resolve pass.
        in_transaction(self, async {
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            let mut reset = 0;
            for table in ["relation", "link"] {
                let params = spellings.iter().map(|s| Param::Text(s.clone())).collect();
                let sql = reset_spelled_references_sql(table, &list);
                reset += bind_all(sqlx::query(AssertSqlSafe(sql.as_str())), params)
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?
                    .rows_affected();
            }
            Ok(reset)
        })
        .await
    }

    async fn resolve_references_to_spellings(&self, spellings: &[String]) -> Result<u64> {
        if spellings.is_empty() {
            return Ok(0);
        }
        let list = placeholders(1, spellings.len());
        in_transaction(self, async {
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            let mut bound = 0;
            for table in ["relation", "link"] {
                let params = spellings.iter().map(|s| Param::Text(s.clone())).collect();
                let sql = resolve_spelled_references_sql(table, &list, REFERENCE_BASE_SCREEN);
                bound += bind_all(sqlx::query(AssertSqlSafe(sql.as_str())), params)
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?
                    .rows_affected();
            }
            Ok(bound)
        })
        .await
    }

    async fn resolve_references_to(
        &self,
        domain: DomainId,
        spellings: &[String],
        targets: &[String],
    ) -> Result<Vec<(DomainId, u64)>> {
        if spellings.is_empty() || targets.is_empty() {
            return Ok(Vec::new());
        }
        let spelled = placeholders(2, spellings.len());
        let first = 2 + spellings.len();
        let targeted = (first..first + targets.len())
            .map(|i| format!("lower(${i})"))
            .collect::<Vec<_>>()
            .join(",");
        let params = || {
            let mut out = vec![Param::Int(domain.0)];
            out.extend(spellings.iter().map(|s| Param::Text(s.clone())));
            out.extend(targets.iter().map(|t| Param::Text(t.clone())));
            out
        };
        in_transaction(self, async {
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            let mut counts: BTreeMap<i64, u64> = BTreeMap::new();
            for table in ["relation", "link"] {
                let sql = count_references_to_sql(
                    table,
                    "$1",
                    &spelled,
                    &targeted,
                    REFERENCE_BASE_SCREEN,
                );
                let rows = bind_all(sqlx::query(AssertSqlSafe(sql.as_str())), params())
                    .fetch_all(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
                for row in rows {
                    let id: i64 = row.try_get(0).map_err(IndexError::from)?;
                    let n: i64 = row.try_get(1).map_err(IndexError::from)?;
                    *counts.entry(id).or_default() += n as u64;
                }
                let sql = resolve_references_to_sql(
                    table,
                    "$1",
                    &spelled,
                    &targeted,
                    REFERENCE_BASE_SCREEN,
                );
                bind_all(sqlx::query(AssertSqlSafe(sql.as_str())), params())
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
            }
            Ok(counts
                .into_iter()
                .filter(|(_, n)| *n > 0)
                .map(|(id, n)| (DomainId(id), n))
                .collect())
        })
        .await
    }

    async fn rename_domain_row(&self, old: &str, new: &str) -> Result<()> {
        if old == new {
            return Ok(());
        }
        in_transaction(self, async {
            let old_id = self.domain_id(old).await?;
            let new_id = self.domain_id(new).await?;
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            match (old_id, new_id) {
                (Some(_), Some(_)) => return Err(rename_onto_taken_row(old, new)),
                (Some(id), None) => {
                    sqlx::query("UPDATE domain SET name=$2 WHERE id=$1")
                        .bind(id.0)
                        .bind(new)
                        .execute(&mut *c)
                        .await
                        .map_err(IndexError::from)?;
                    // The old name stays an alias of the row, so every
                    // reference spelled with it keeps resolving; one another
                    // domain holds is left with that domain.
                    sqlx::query(
                        "INSERT INTO domain_spelling(spelling, domain_id) VALUES($1, $2) \
                         ON CONFLICT(spelling) DO NOTHING",
                    )
                    .bind(old)
                    .bind(id.0)
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
                    take_spelling_for_rename(&mut *c, new, id).await?;
                }
                // Renamed already: make sure the own name is in place, and
                // leave `old` alone - by now it may be an alias on purpose, or
                // it was never this row's name and must not become one.
                (None, Some(id)) => take_spelling_for_rename(&mut *c, new, id).await?,
                (None, None) => {}
            }
            Ok(())
        })
        .await
    }

    async fn drop_empty_domain_row(&self, name: &str) -> Result<bool> {
        // May delete stray chunk rows, so the coverage snapshot may be stale.
        let _coverage = self.invalidate_coverage();
        in_transaction(self, async {
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            // -- actor: all - one actor's draft is content too, so any row of
            // any actor keeps the domain row. `FOR UPDATE` holds the row until
            // the commit, so a registration of the same name waits for it.
            let id: Option<(i64,)> = sqlx::query_as(
                "SELECT d.id FROM domain d WHERE d.name=$1 \
                 AND NOT EXISTS (SELECT 1 FROM engram e WHERE e.domain_id=d.id) \
                 AND NOT EXISTS (SELECT 1 FROM attachment a WHERE a.domain_id=d.id) \
                 AND NOT EXISTS (SELECT 1 FROM reflection r WHERE r.domain_id=d.id) \
                 AND NOT EXISTS (SELECT 1 FROM reflection_asset f WHERE f.domain_id=d.id) \
                 FOR UPDATE OF d",
            )
            .bind(name)
            .fetch_optional(&mut *c)
            .await
            .map_err(IndexError::from)?;
            let Some((id,)) = id else {
                return Ok(false);
            };
            // `domain_lock`, the two automation tables, `reflection_disclosure`,
            // `reflection_reconcile`, `reflection_covered`,
            // `reflection_dismissal` and `tag_alias` name the row without a
            // cascade, and `relation` and `link` carry its id with no key at
            // all, so each is cleared before the row itself.
            for sql in [
                "DELETE FROM domain_spelling WHERE domain_id=$1",
                // A chunk is not content, so it does not keep the row; it
                // goes with it (the funnel never leaves one without its page).
                "DELETE FROM reflection_chunk WHERE domain_id=$1",
                "DELETE FROM tag_alias WHERE domain_id=$1",
                "DELETE FROM domain_lock WHERE domain_id=$1",
                "DELETE FROM automation_lease WHERE domain_id=$1",
                "DELETE FROM automation_run WHERE domain_id=$1",
                "DELETE FROM reflection_disclosure WHERE domain_id=$1",
                "DELETE FROM reflection_reconcile WHERE domain_id=$1",
                "DELETE FROM reflection_covered WHERE domain_id=$1",
                "DELETE FROM reflection_dismissal WHERE domain_id=$1",
                "DELETE FROM relation WHERE domain_id=$1",
                "DELETE FROM link WHERE domain_id=$1",
                "DELETE FROM domain WHERE id=$1",
            ] {
                sqlx::query(sql)
                    .bind(id)
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
            }
            Ok(true)
        })
        .await
    }

    async fn upsert_engram(&self, domain: DomainId, record: &EngramRecord) -> Result<EngramId> {
        self.upsert_row(domain, "", record).await
    }

    async fn upsert_engram_checked(
        &self,
        domain: DomainId,
        record: &EngramRecord,
        expected_sha: Option<&str>,
    ) -> Result<EngramId> {
        // Compare-and-swap: if a row exists at this path and the caller's
        // expected sha no longer matches the stored one, refuse. The engine
        // holds the transaction open (the pinned connection), so the compare and
        // the write are one atomic unit.
        //
        // No row at all is an insert, which nothing guards.
        if let Some(expected) = expected_sha {
            self.guarded_compare(domain, &record.path, expected).await?;
        }
        self.upsert_engram(domain, record).await
    }

    async fn update_engram_checked(
        &self,
        domain: DomainId,
        record: &EngramRecord,
        expected_sha: &str,
    ) -> Result<Option<EngramId>> {
        if !self
            .guarded_compare(domain, &record.path, expected_sha)
            .await?
        {
            return Ok(None);
        }
        self.upsert_engram(domain, record).await.map(Some)
    }

    async fn clear_domain(&self, domain: DomainId) -> Result<()> {
        // Deletes this domain's chunks, so the coverage snapshot is now stale.
        let _coverage = self.invalidate_coverage();
        // Delete a single domain's engram, attachment and child rows, keeping
        // the domain row. Child rows first so the enforced foreign keys are
        // satisfied, attachment blobs before the attachment rows that own them
        // and the bodies in `engram_content` before the engram rows they hang
        // off.
        // `upsert_domain` reuses the id for a name it has seen, so anything left
        // here would resurface as the next registration's own.
        // -- actor: all - a domain's removal takes its drafts with it. Nothing
        // survives the domain they were drafts of, so these statements name
        // every actor's rows on purpose; the overlay journal is swept on the
        // same paths so the rows and their mirror go together.
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        for sql in [
            "DELETE FROM contradiction WHERE domain_id=$1",
            "DELETE FROM contradiction_pair WHERE domain_id=$1",
            "DELETE FROM observation_tag WHERE observation_id IN \
             (SELECT o.id FROM observation o JOIN engram e ON e.id=o.engram_id WHERE e.domain_id=$1)",
            "DELETE FROM engram_tag WHERE engram_id IN (SELECT id FROM engram WHERE domain_id=$1)",
            "DELETE FROM engram_meta_value WHERE engram_id IN (SELECT id FROM engram WHERE domain_id=$1)",
            "DELETE FROM chunk WHERE engram_id IN (SELECT id FROM engram WHERE domain_id=$1)",
            "DELETE FROM observation WHERE engram_id IN (SELECT id FROM engram WHERE domain_id=$1)",
            "DELETE FROM relation WHERE domain_id=$1",
            "DELETE FROM link WHERE domain_id=$1",
            // Every reference from another domain that named one of these
            // engrams goes back to pending before the rows go, in whatever
            // transaction the caller holds, as `delete_engram` does: a `to_id`
            // naming a row nobody holds would read as resolved forever. See the turso twin.
            CLEAR_DOMAIN_UNBIND_INBOUND_LINKS_SQL,
            CLEAR_DOMAIN_UNBIND_INBOUND_RELATIONS_SQL,
            // -- actor: all - the bodies of every row about to go, named
            // through them since `engram_content` has no domain of its own.
            "DELETE FROM engram_content WHERE engram_id IN \
             (SELECT id FROM engram WHERE domain_id=$1)",
            "DELETE FROM engram WHERE domain_id=$1",
            "DELETE FROM tag_alias WHERE domain_id=$1",
            "DELETE FROM attachment_blob WHERE attachment_id IN \
             (SELECT id FROM attachment WHERE domain_id=$1)",
            "DELETE FROM attachment WHERE domain_id=$1",
            "DELETE FROM reflection_chunk WHERE domain_id=$1",
            "DELETE FROM reflection WHERE domain_id=$1",
            "DELETE FROM reflection_asset WHERE domain_id=$1",
            // Every spelling but the row's own name, which stays with the row.
            // The declared cascade never fires: the row is kept.
            "DELETE FROM domain_spelling WHERE domain_id=$1 \
             AND spelling <> (SELECT name FROM domain WHERE id=$1)",
        ] {
            sqlx::query(sql)
                .bind(domain.0)
                .execute(&mut *c)
                .await
                .map_err(IndexError::from)?;
        }
        Ok(())
    }

    async fn delete_engram(&self, domain: DomainId, path: &str) -> Result<()> {
        // Deletes the engram's chunks, so the coverage snapshot is now stale.
        let _coverage = self.invalidate_coverage();
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        // The base row at this path. A draft is dropped by its own actor
        // through `clear_overlay_entry`, never by the sync driver noticing that
        // a file left disk - the draft was never on disk.
        let id = sqlx::query("SELECT id FROM engram WHERE domain_id=$1 AND path=$2 AND actor = ''")
            .bind(domain.0)
            .bind(path)
            .fetch_optional(&mut *c)
            .await
            .map_err(IndexError::from)?
            .and_then(|r| cell_i64(&r, 0));
        if let Some(id) = id {
            // The declared cascade would take these with the engram row; they
            // are written out for symmetry with Turso, which enforces nothing.
            for sql in [
                DELETE_ENGRAM_CONTRADICTIONS_SQL,
                DELETE_ENGRAM_CONTRADICTION_PAIRS_SQL,
            ] {
                sqlx::query(sql)
                    .bind(id)
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
            }
            delete_children(&mut *c, id).await?;
            // Every reference that named this engram goes back to pending in
            // the same transaction. See the turso twin.
            for sql in [UNBIND_INBOUND_LINKS_SQL, UNBIND_INBOUND_RELATIONS_SQL] {
                sqlx::query(sql)
                    .bind(id)
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
            }
            sqlx::query("DELETE FROM chunk WHERE engram_id=$1")
                .bind(id)
                .execute(&mut *c)
                .await
                .map_err(IndexError::from)?;
            sqlx::query("DELETE FROM engram_content WHERE engram_id=$1")
                .bind(id)
                .execute(&mut *c)
                .await
                .map_err(IndexError::from)?;
            // -- actor: all - the row is already named by its id, which the
            // base-scoped lookup above resolved.
            sqlx::query("DELETE FROM engram WHERE id=$1")
                .bind(id)
                .execute(&mut *c)
                .await
                .map_err(IndexError::from)?;
        }
        Ok(())
    }

    async fn rename_engram(&self, domain: DomainId, from: &str, to: &str) -> Result<()> {
        // The permalink follows the move only when it was path-derived, so an
        // explicit frontmatter permalink is preserved across a move.
        let old_slug = crystalline_core::slugify(from);
        let new_slug = crystalline_core::slugify(to);
        let mut conn = self.acquire().await?;
        sqlx::query(
            "UPDATE engram SET path=$1, \
             permalink = CASE WHEN permalink=$2 THEN $3 ELSE permalink END \
             WHERE domain_id=$4 AND path=$5 AND actor = ''",
        )
        .bind(to)
        .bind(&old_slug)
        .bind(&new_slug)
        .bind(domain.0)
        .bind(from)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    async fn readdress_engram(
        &self,
        domain: DomainId,
        from: &str,
        to: &str,
        permalink: &str,
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query(
            "UPDATE engram SET path=$1, permalink=$2 \
             WHERE domain_id=$3 AND path=$4 AND actor = ''",
        )
        .bind(to)
        .bind(permalink)
        .bind(domain.0)
        .bind(from)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    async fn resolve_pending_relations(&self, domain: DomainId) -> Result<u64> {
        // The statement lives in `crate::store`, one copy for both backends;
        // postgres binds the domain id as `$1`.
        let sql = crate::store::resolve_pending_sql("relation", "$1", REFERENCE_BASE_SCREEN);
        let mut conn = self.acquire().await?;
        let done = sqlx::query(AssertSqlSafe(sql))
            .bind(domain.0)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(done.rows_affected())
    }

    async fn resolve_pending_links(&self, domain: DomainId) -> Result<u64> {
        // The wikilink twin of resolve_pending_relations over the `link` table,
        // matching by the same rule. Links carry no rel_type.
        let sql = crate::store::resolve_pending_sql("link", "$1", REFERENCE_BASE_SCREEN);
        let mut conn = self.acquire().await?;
        let done = sqlx::query(AssertSqlSafe(sql))
            .bind(domain.0)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(done.rows_affected())
    }

    async fn reresolve_actor_references(&self, domain: DomainId, actor: &str) -> Result<u64> {
        if actor.is_empty() {
            return Err(IndexError::Constraint(
                "a reference pass over an actor's own rows must name that actor; the empty \
                 actor is the base row's own key"
                    .to_string(),
            ));
        }
        let mut conn = self.acquire().await?;
        let mut bound = 0u64;
        for table in ["relation", "link"] {
            // What dangles is unbound. A `to_id` naming a row nobody holds any
            // more is the trace of a draft that went away, and the existence
            // probe deliberately asks about every actor's rows: whose the
            // vanished row was does not change that this one now points at
            // nothing.
            let dangling = format!(
                "UPDATE {table} SET to_id = NULL WHERE domain_id = $1 AND to_id IS NOT NULL \
                 AND engram_id IN (SELECT id FROM engram WHERE domain_id = $1 AND actor = $2) \
                 AND NOT EXISTS (SELECT 1 FROM engram t WHERE t.id = {table}.to_id)"
            );
            exec(
                conn.as_mut(),
                &dangling,
                vec![Param::Int(domain.0), Param::Text(actor.to_string())],
            )
            .await?;
            // Then what is pending is bound, in this actor's own view.
            let mut params = vec![Param::Int(domain.0), Param::Text(actor.to_string())];
            let mut n = 3usize;
            let actor_screen = search::actor_screen_on("e", Some(actor), &mut params, &mut n);
            let view = reference_match(
                table,
                ReferenceCandidates::View {
                    screen: &actor_screen,
                },
            );
            let sql = format!(
                "UPDATE {table} SET to_id = {view} \
                 WHERE {table}.to_id IS NULL AND {table}.domain_id = $1 \
                 AND {table}.engram_id IN (SELECT id FROM engram WHERE domain_id = $1 AND actor = $2) \
                 AND {view} IS NOT NULL"
            );
            bound += exec(conn.as_mut(), &sql, params).await?;
        }
        Ok(bound)
    }

    async fn replace_tag_aliases(
        &self,
        domain: DomainId,
        pairs: &[(String, String)],
    ) -> Result<bool> {
        // Delete then re-insert: the map is fully derived from MANIFEST content,
        // so a change replaces the domain's rows wholesale and an empty slice
        // clears them. `ON CONFLICT DO NOTHING` drops a duplicate alias (the
        // caller already deduped first-wins, so this is belt and braces). Runs on
        // the acquired connection so it stays inside the sync transaction.
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        // A map that already holds exactly these pairs is left alone, so the
        // refresh every sync runs writes nothing while the MANIFEST is
        // unchanged.
        let held: Vec<(String, String)> =
            sqlx::query_as("SELECT alias, canonical FROM tag_alias WHERE domain_id=$1")
                .bind(domain.0)
                .fetch_all(&mut *c)
                .await
                .map_err(IndexError::from)?;
        let held: std::collections::BTreeMap<String, String> = held.into_iter().collect();
        if held == crate::store::wanted_tag_aliases(pairs) {
            return Ok(false);
        }
        sqlx::query("DELETE FROM tag_alias WHERE domain_id=$1")
            .bind(domain.0)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        for (alias, canonical) in pairs {
            sqlx::query(
                "INSERT INTO tag_alias(domain_id, alias, canonical) VALUES($1, $2, $3) ON CONFLICT DO NOTHING",
            )
            .bind(domain.0)
            .bind(alias)
            .bind(canonical)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        }
        Ok(true)
    }

    async fn replace_chunks(&self, engram_id: EngramId, chunks: &[NewChunk]) -> Result<()> {
        let eid = engram_id.0;
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        // The set the engram already holds is left alone, vectors and all: a
        // rewritten row costs the vector index an insert.
        let held = query_all(&mut *c, ENGRAM_CHUNKS_SQL, vec![Param::Int(eid)]).await?;
        if already_stored(
            held.iter().map(|r| {
                let chunk = NewChunk {
                    seq: cell_i64(r, 0).unwrap_or(0),
                    text: cell_text(r, 1).unwrap_or_default(),
                    text_hash: cell_text(r, 2).unwrap_or_default(),
                };
                (chunk, has_vector(r, 3))
            }),
            chunks,
            |chunk| &chunk.text_hash,
        ) {
            return Ok(());
        }
        // Deletes and reinserts this engram's chunks, so the coverage snapshot is
        // now stale.
        let _coverage = self.invalidate_coverage();
        // Carry over the embedding of any chunk whose fingerprint is unchanged so
        // an edit only re-embeds the paragraphs that changed. The fingerprint
        // folds in the model id, so a chunk embedded by a different model does
        // not match and is left for re-embedding.
        //
        // This selects the raw `embedding` column, whose type includes the
        // column's typmod, so it is the one statement in this module exposed to
        // `ensure_embedding_width`'s DDL-vs-cached-plan hazard (see the module
        // doc). `.persistent(false)` keeps it out of sqlx's statement cache, so
        // whichever connection runs it next plans it against the current
        // column shape. This runs inside `sync`'s explicit transaction (the
        // raw `BEGIN` in `begin()`), where a failed statement would abort the
        // whole transaction with no way to recover by retrying in place, which
        // is why prevention rather than retry is the fix here.
        let existing = sqlx::query(
            "SELECT text_hash, model, dims, embedding FROM chunk WHERE engram_id=$1 AND embedding IS NOT NULL",
        )
        .persistent(false)
            .bind(eid)
            .fetch_all(&mut *c)
            .await
            .map_err(IndexError::from)?;
        let mut carry: HashMap<String, (Option<String>, Option<i64>, pgvector::Vector)> =
            HashMap::new();
        for r in &existing {
            let Some(hash) = cell_text(r, 0) else {
                continue;
            };
            let model = r.try_get::<Option<String>, _>(1).ok().flatten();
            let dims = r.try_get::<Option<i64>, _>(2).ok().flatten();
            let Some(emb) = r.try_get::<Option<pgvector::Vector>, _>(3).ok().flatten() else {
                continue;
            };
            carry.insert(hash, (model, dims, emb));
        }

        sqlx::query("DELETE FROM chunk WHERE engram_id=$1")
            .bind(eid)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;

        // One 7-column multi-row insert for every chunk: a carry hit binds its
        // preserved model, dims and embedding, a miss binds NULL for all three
        // and leaves the chunk pending re-embedding.
        for batch in chunks.chunks(INSERT_CHUNK) {
            let mut params: Vec<Param> = Vec::with_capacity(batch.len() * 7);
            for chunk in batch {
                params.push(Param::Int(eid));
                params.push(Param::Int(chunk.seq));
                params.push(Param::Text(chunk.text.clone()));
                params.push(Param::Text(chunk.text_hash.clone()));
                match carry.get(&chunk.text_hash) {
                    Some((model, dims, emb)) => {
                        params.push(Param::TextOpt(model.clone()));
                        params.push(Param::IntOpt(*dims));
                        params.push(Param::VectorOpt(Some(emb.clone())));
                    }
                    None => {
                        params.push(Param::TextOpt(None));
                        params.push(Param::IntOpt(None));
                        params.push(Param::VectorOpt(None));
                    }
                }
            }
            let sql = format!(
                "INSERT INTO chunk(engram_id, seq, text, text_hash, model, dims, embedding) VALUES {}",
                value_rows(7, batch.len(), None)
            );
            exec(&mut *c, &sql, params).await?;
        }
        Ok(())
    }

    async fn store_embeddings_in(
        &self,
        table: ChunkTable,
        batch: &[EmbeddingRow],
        model: &str,
    ) -> Result<()> {
        // Writes embeddings, so the coverage snapshot is now stale.
        let _coverage = self.invalidate_coverage();
        // Validate the whole batch before any write so a bad row never leaves
        // earlier rows committed.
        for row in batch {
            if row.embedding.len() != row.dims {
                return Err(IndexError::Invalid(format!(
                    "embedding length {} does not match declared dims {}",
                    row.embedding.len(),
                    row.dims
                )));
            }
        }
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        // `dims` is per row, and a width change may DDL (resize the column, drop
        // and recreate the index), so make each distinct width current once and
        // before the transaction opens rather than once per row inside it.
        let mut widths: Vec<usize> = Vec::new();
        for row in batch {
            if !widths.contains(&row.dims) {
                widths.push(row.dims);
            }
        }
        for dims in widths {
            self.ensure_embedding_width(&mut *c, table, dims).await?;
        }
        // The per-row updates then commit together, mirroring `wipe`.
        sqlx::query("BEGIN")
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        for row in batch {
            let vector = pgvector::Vector::from(row.embedding.clone());
            if let Err(e) = sqlx::query(chunk_sql(table).store)
                .bind(vector)
                .bind(row.dims as i64)
                .bind(model)
                .bind(row.chunk_id)
                .execute(&mut *c)
                .await
            {
                let _ = sqlx::query("ROLLBACK").execute(&mut *c).await;
                return Err(e.into());
            }
        }
        sqlx::query("COMMIT")
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    async fn prune_embeddings_except_in(&self, table: ChunkTable, model: &str) -> Result<usize> {
        // Clears embeddings, so the coverage snapshot is now stale.
        let _coverage = self.invalidate_coverage();
        let mut conn = self.acquire().await?;
        let done = sqlx::query(chunk_sql(table).prune)
            .bind(model)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(done.rows_affected() as usize)
    }

    async fn replace_contradictions(
        &self,
        domain: DomainId,
        pair: &ScoredPair,
        cosine: f64,
        model: &str,
        scored_at: &str,
        rows: &[ContradictionRow],
    ) -> Result<()> {
        in_transaction(self, async {
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            for sql in [DELETE_PAIR_CONTRADICTIONS_SQL, DELETE_CONTRADICTION_PAIR_SQL] {
                sqlx::query(sql)
                    .bind(pair.a.0)
                    .bind(pair.b.0)
                    .bind(model)
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
            }
            let stored = sqlx::query(INSERT_CONTRADICTION_PAIR_SQL)
            .bind(domain.0)
            .bind(pair.a.0)
            .bind(pair.b.0)
            .bind(&pair.checksum_a)
            .bind(&pair.checksum_b)
            .bind(cosine)
            .bind(model)
            .bind(scored_at)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?
            .rows_affected();
            // Either engram went while the pair was scored: nothing to keep.
            if stored == 0 {
                return Ok(());
            }
            for row in rows {
                sqlx::query(
                    "INSERT INTO contradiction (domain_id, engram_a, engram_b, line_a, line_b, hash_a, hash_b, model, score_ab, score_ba, similarity, period) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
                )
                .bind(domain.0)
                .bind(row.a.0)
                .bind(row.b.0)
                .bind(row.line_a as i64)
                .bind(row.line_b as i64)
                .bind(&row.hash_a)
                .bind(&row.hash_b)
                .bind(model)
                .bind(f64::from(row.score_ab))
                .bind(f64::from(row.score_ba))
                .bind(f64::from(row.similarity))
                .bind(i64::from(row.period))
                .execute(&mut *c)
                .await
                .map_err(IndexError::from)?;
            }
            Ok(())
        })
        .await
    }

    async fn delete_contradiction_pair(&self, model: &str, a: EngramId, b: EngramId) -> Result<()> {
        in_transaction(self, async {
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            for sql in [
                DELETE_PAIR_CONTRADICTIONS_SQL,
                DELETE_CONTRADICTION_PAIR_SQL,
            ] {
                sqlx::query(sql)
                    .bind(a.0)
                    .bind(b.0)
                    .bind(model)
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
            }
            Ok(())
        })
        .await
    }

    async fn store_observation_vectors(
        &self,
        model: &str,
        rows: &[ObservationVector],
    ) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        in_transaction(self, async {
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            for row in rows {
                sqlx::query(
                    "INSERT INTO observation_vector (model, hash, dims, vector) \
                     VALUES ($1, $2, $3, $4) ON CONFLICT (model, hash) DO NOTHING",
                )
                .bind(model)
                .bind(&row.hash)
                .bind(row.vector.len() as i64)
                .bind(crate::store::pack_f32_le(&row.vector))
                .execute(&mut *c)
                .await
                .map_err(IndexError::from)?;
            }
            Ok(())
        })
        .await
    }

    async fn delete_observation_vectors(&self, model: &str, hashes: &[String]) -> Result<u64> {
        if hashes.is_empty() {
            return Ok(0);
        }
        in_transaction(self, async {
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            let mut gone = 0u64;
            for run in hashes.chunks(OBSERVATION_VECTOR_CHUNK) {
                let sql = delete_observation_vectors_sql(run.len());
                let mut q = sqlx::query(AssertSqlSafe(sql.as_str())).bind(model);
                for h in run {
                    q = q.bind(h);
                }
                gone += q
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?
                    .rows_affected();
            }
            Ok(gone)
        })
        .await
    }

    async fn delete_observation_vectors_except(&self, model: &str) -> Result<u64> {
        let mut conn = self.acquire().await?;
        Ok(sqlx::query(DELETE_OBSERVATION_VECTORS_EXCEPT_SQL)
            .bind(model)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?
            .rows_affected())
    }

    async fn clear_observation_vectors(&self) -> Result<u64> {
        let mut conn = self.acquire().await?;
        Ok(sqlx::query(CLEAR_OBSERVATION_VECTORS_SQL)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?
            .rows_affected())
    }

    async fn clear_contradictions(&self, domains: Option<&[DomainId]>) -> Result<()> {
        in_transaction(self, async {
            let mut conn = self.acquire().await?;
            let c = conn.as_mut();
            match domains {
                None => {
                    for sql in [
                        CLEAR_ALL_CONTRADICTIONS_SQL,
                        CLEAR_ALL_CONTRADICTION_PAIRS_SQL,
                    ] {
                        sqlx::query(sql)
                            .execute(&mut *c)
                            .await
                            .map_err(IndexError::from)?;
                    }
                }
                Some(ids) => {
                    for id in ids {
                        for sql in [
                            CLEAR_DOMAIN_CONTRADICTIONS_SQL,
                            CLEAR_DOMAIN_CONTRADICTION_PAIRS_SQL,
                        ] {
                            sqlx::query(sql)
                                .bind(id.0)
                                .execute(&mut *c)
                                .await
                                .map_err(IndexError::from)?;
                        }
                    }
                }
            }
            Ok(())
        })
        .await
    }

    /// A postgres database may be shared by several instances at once.
    fn shares_database(&self) -> bool {
        true
    }

    /// A session-level advisory lock on a connection of its own, taken out of
    /// the pool for as long as the claim lives. It never runs on the pinned
    /// transaction connection: that one goes back to the pool at commit.
    async fn try_work_claim(&self, key: &str) -> Result<Option<WorkClaim>> {
        let id = lock_key(self.schema.as_deref(), key);
        // Not a use: the claim keeps the connection for as long as the work
        // takes, which says nothing about the pool.
        let (mut conn, _) = self.take(true).await?;
        let taken: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(id)
            .fetch_one(&mut *conn)
            .await
            .map_err(IndexError::from)?;
        Ok(taken.then(|| WorkClaim::session(conn, id)))
    }

    async fn wipe(&self) -> Result<()> {
        // Deletes every chunk, so the coverage snapshot is now stale.
        let _coverage = self.invalidate_coverage();
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        sqlx::query("BEGIN")
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        for table in migrations::WIPE_TABLES {
            if let Err(e) = sqlx::query(AssertSqlSafe(format!("DELETE FROM {table}")))
                .execute(&mut *c)
                .await
            {
                let _ = sqlx::query("ROLLBACK").execute(&mut *c).await;
                return Err(e.into());
            }
        }
        sqlx::query("COMMIT")
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        self.tag_cache.lock().unwrap().clear();
        Ok(())
    }

    async fn record_sync(
        &self,
        domain: DomainId,
        when: &str,
        changed: bool,
        refresh_before: &str,
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query(RECORD_SYNC_SQL)
            .bind(when)
            .bind(domain.0)
            .bind(changed)
            .bind(refresh_before)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    /// Runs on `PostgresStore::acquire`'s connection, which is the pinned
    /// transaction connection when one is open - the same reason `record_sync`
    /// does, and the reason clearing the marker inside the apply's transaction
    /// is atomic with it here as it is on Turso.
    async fn begin_rebuild(&self, domain: DomainId, when: &str, kind: RebuildKind) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query("UPDATE domain SET rebuild_started=$1, rebuild_kind=$2 WHERE id=$3")
            .bind(when)
            .bind(kind.as_str())
            .bind(domain.0)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    async fn end_rebuild(&self, domain: DomainId) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query("UPDATE domain SET rebuild_started=NULL, rebuild_kind=NULL WHERE id=$1")
            .bind(domain.0)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    async fn set_parse_generation(&self, domain: DomainId, generation: u32) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query("UPDATE domain SET parse_generation=$2 WHERE id=$1")
            .bind(domain.0)
            .bind(i64::from(generation))
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    async fn stamp_registered(&self, names: &[&str], when: &str) -> Result<()> {
        // An empty configuration is a legitimate one; stamping nothing runs no
        // statement, matching the Turso backend, where `IN ()` is a syntax
        // error.
        if names.is_empty() {
            return Ok(());
        }
        let owned: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
        let mut conn = self.acquire().await?;
        sqlx::query("UPDATE domain SET last_registered=$1 WHERE name = ANY($2)")
            .bind(when)
            .bind(&owned)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    // --- the actor dimension -------------------------------------------------

    async fn upsert_overlay(
        &self,
        domain: DomainId,
        actor: &str,
        record: &EngramRecord,
    ) -> Result<EngramId> {
        if actor.is_empty() {
            return Err(IndexError::Constraint(
                "an overlay entry needs an actor; the empty actor is the base row".to_string(),
            ));
        }
        self.upsert_row(domain, actor, record).await
    }

    async fn clear_overlay_entry(&self, domain: DomainId, actor: &str, path: &str) -> Result<bool> {
        if actor.is_empty() {
            return Ok(false);
        }
        // Deletes the draft's chunks, so the coverage snapshot is now stale.
        // No contradiction rows to delete: drafts are never scored.
        let _coverage = self.invalidate_coverage();
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        let id = sqlx::query("SELECT id FROM engram WHERE domain_id=$1 AND actor=$2 AND path=$3")
            .bind(domain.0)
            .bind(actor)
            .bind(path)
            .fetch_optional(&mut *c)
            .await
            .map_err(IndexError::from)?
            .and_then(|r| cell_i64(&r, 0));
        let Some(id) = id else {
            return Ok(false);
        };
        delete_children(&mut *c, id).await?;
        // Every reference that named this draft goes back to pending in the
        // same transaction. See the turso twin.
        for sql in [UNBIND_INBOUND_LINKS_SQL, UNBIND_INBOUND_RELATIONS_SQL] {
            sqlx::query(sql)
                .bind(id)
                .execute(&mut *c)
                .await
                .map_err(IndexError::from)?;
        }
        sqlx::query("DELETE FROM chunk WHERE engram_id=$1")
            .bind(id)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        sqlx::query("DELETE FROM engram_content WHERE engram_id=$1")
            .bind(id)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        // -- actor: by id - the row is already named by its id, which the
        // actor-scoped lookup above resolved, so this statement is inside that
        // actor's dimension without screening for it again. The census reads
        // each statement alone, and alone this one names no actor, so it says
        // here which of the two waivers it holds.
        sqlx::query("DELETE FROM engram WHERE id=$1")
            .bind(id)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        Ok(true)
    }

    async fn claim_domain_host(
        &self,
        domain: DomainId,
        instance_id: &str,
        label: &str,
        now: &str,
        stale_before: &str,
        take_over: bool,
    ) -> Result<HostClaim> {
        // One atomic upsert (insert, or take over on a re-claim, an explicit
        // `take_over` or a stale heartbeat), then a re-read on the same
        // connection so we see our own write and never re-enter the tx mutex.
        // Every claim that lands writes a new token, a re-claim by the same
        // instance id too: a release names the token its own claim read back.
        let token = crate::store::claim_token(now);
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        sqlx::query(
            "INSERT INTO domain_lock(domain_id, holder_instance_id, holder_label, acquired_at, heartbeat_at) \
             VALUES($1,$2,$3,$7,$4) \
             ON CONFLICT(domain_id) DO UPDATE SET \
             holder_instance_id=EXCLUDED.holder_instance_id, holder_label=EXCLUDED.holder_label, \
             acquired_at=EXCLUDED.acquired_at, heartbeat_at=EXCLUDED.heartbeat_at \
             WHERE domain_lock.holder_instance_id=EXCLUDED.holder_instance_id \
                OR $5 \
                OR domain_lock.heartbeat_at < $6",
        )
        .bind(domain.0)
        .bind(instance_id)
        .bind(label)
        .bind(now)
        .bind(take_over)
        .bind(stale_before)
        .bind(&token)
        .execute(&mut *c)
        .await
        .map_err(IndexError::from)?;
        let row = sqlx::query(DOMAIN_HOST_SQL)
            .bind(domain.0)
            .fetch_optional(&mut *c)
            .await
            .map_err(IndexError::from)?;
        Ok(match row.map(|r| domain_host_of(&r)) {
            Some(host) if host.instance_id == instance_id => {
                HostClaim::Acquired { token: host.token }
            }
            Some(host) => HostClaim::HeldByOther(host),
            None => HostClaim::Acquired { token },
        })
    }

    async fn renew_domain_host(
        &self,
        domain: DomainId,
        instance_id: &str,
        label: &str,
        now: &str,
    ) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let done = sqlx::query(
            "UPDATE domain_lock SET heartbeat_at=$1, \
             holder_label=CASE WHEN $4='' THEN holder_label ELSE $4 END \
             WHERE domain_id=$2 AND holder_instance_id=$3",
        )
        .bind(now)
        .bind(domain.0)
        .bind(instance_id)
        .bind(label)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(done.rows_affected() > 0)
    }

    async fn release_domain_host(
        &self,
        domain: DomainId,
        instance_id: &str,
        token: &str,
    ) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let done = sqlx::query(
            "DELETE FROM domain_lock WHERE domain_id=$1 AND holder_instance_id=$2 AND acquired_at=$3",
        )
        .bind(domain.0)
        .bind(instance_id)
        .bind(token)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(done.rows_affected() > 0)
    }

    async fn hand_back_domain_host(
        &self,
        domain: DomainId,
        instance_id: &str,
        token: &str,
        previous: &str,
    ) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let done = sqlx::query(
            "UPDATE domain_lock SET acquired_at=$4 \
             WHERE domain_id=$1 AND holder_instance_id=$2 AND acquired_at=$3",
        )
        .bind(domain.0)
        .bind(instance_id)
        .bind(token)
        .bind(previous)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(done.rows_affected() > 0)
    }

    async fn take_automation_lease(
        &self,
        domain: DomainId,
        loop_kind: &str,
        holder: &LeaseHolder,
        now: &str,
        stale_before: &str,
    ) -> Result<LeaseClaim> {
        // The host lock's claim, in one transaction: lock and read the stale
        // row (`FOR UPDATE`), then one upsert that inserts when unheld or
        // replaces a row whose last renewal is older than `stale_before`. A
        // fresh row is left untouched, whoever asks; the re-read then tells
        // whose token the row carries. A second take waiting on the lock
        // re-reads the row the first one wrote, finds it fresh and locks
        // nothing, so one stale lease is reported replaced once.
        let token = crate::store::claim_token(now);
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        sqlx::query("BEGIN")
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        let claimed: Result<LeaseClaim> = async {
            let stale = sqlx::query(
                "SELECT instance_id, account, runner, token, taken_at, renewed_at, \
                 unshared_at_start, due_at_start, pr_url, written FROM automation_lease \
                 WHERE domain_id=$1 AND loop_kind=$2 AND renewed_at < $3 FOR UPDATE",
            )
            .bind(domain.0)
            .bind(loop_kind)
            .bind(stale_before)
            .fetch_optional(&mut *c)
            .await
            .map_err(IndexError::from)?
            .map(|r| automation_lease_of(&r))
            .transpose()?;
            sqlx::query(
                "INSERT INTO automation_lease(domain_id, loop_kind, instance_id, account, runner, \
                 token, taken_at, renewed_at, unshared_at_start, due_at_start) \
                 VALUES($1, $2, $3, $4, $5, $6, $7, $7, $8, $9) \
                 ON CONFLICT(domain_id, loop_kind) DO UPDATE SET \
                 instance_id=EXCLUDED.instance_id, account=EXCLUDED.account, runner=EXCLUDED.runner, \
                 token=EXCLUDED.token, taken_at=EXCLUDED.taken_at, renewed_at=EXCLUDED.renewed_at, \
                 unshared_at_start=EXCLUDED.unshared_at_start, due_at_start=EXCLUDED.due_at_start, \
                 pr_url=NULL, written='[]' \
                 WHERE automation_lease.renewed_at < $10",
            )
            .bind(domain.0)
            .bind(loop_kind)
            .bind(&holder.instance_id)
            .bind(holder.account.as_deref())
            .bind(&holder.runner)
            .bind(&token)
            .bind(now)
            .bind(serde_json::to_string(&holder.unshared_at_start)?)
            .bind(serde_json::to_string(&holder.due_at_start)?)
            .bind(stale_before)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
            let row = sqlx::query(AUTOMATION_LEASE_SQL)
                .bind(domain.0)
                .bind(loop_kind)
                .fetch_optional(&mut *c)
                .await
                .map_err(IndexError::from)?;
            Ok(match row.map(|r| automation_lease_of(&r)).transpose()? {
                Some(lease) if lease.token != token => LeaseClaim::Held(lease),
                _ => LeaseClaim::Acquired {
                    token: token.clone(),
                    replaced: stale,
                },
            })
        }
        .await;
        match claimed {
            Ok(claim) => {
                sqlx::query("COMMIT")
                    .execute(&mut *c)
                    .await
                    .map_err(IndexError::from)?;
                Ok(claim)
            }
            Err(e) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *c).await;
                Err(e)
            }
        }
    }

    async fn set_automation_pr_url(
        &self,
        domain: DomainId,
        loop_kind: &str,
        token: &str,
        pr_url: &str,
    ) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let done = sqlx::query(
            "UPDATE automation_lease SET pr_url=$4 \
             WHERE domain_id=$1 AND loop_kind=$2 AND token=$3",
        )
        .bind(domain.0)
        .bind(loop_kind)
        .bind(token)
        .bind(pr_url)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(done.rows_affected() > 0)
    }

    async fn note_automation_written(
        &self,
        domain: DomainId,
        account: &str,
        only: Option<&str>,
        paths: &[crate::store::WrittenPath],
    ) -> Result<u64> {
        // One statement: the union of what the row holds, less the checksums
        // this note replaces, and `paths`, so two instances noting at once
        // both land. A checksum's entry is `/sha256/<64 hex>/<path>`
        // (`crate::store::written_entries`), so its path starts at 74.
        let mut conn = self.acquire().await?;
        let done = sqlx::query(
            "UPDATE automation_lease SET written = ( \
             SELECT COALESCE(jsonb_agg(p ORDER BY p), '[]'::jsonb)::text FROM ( \
             SELECT o AS p FROM jsonb_array_elements_text(written::jsonb) AS o \
             WHERE NOT (o LIKE '/sha256/%' AND substr(o, 74) IN \
             (SELECT n FROM jsonb_array_elements_text($3::jsonb) AS n)) \
             UNION SELECT n AS p FROM jsonb_array_elements_text($3::jsonb) AS n) AS u) \
             WHERE domain_id=$1 AND account=$2 AND ($4::text IS NULL OR loop_kind=$4)",
        )
        .bind(domain.0)
        .bind(account)
        .bind(serde_json::to_string(&crate::store::written_entries(
            paths,
        ))?)
        .bind(only)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(done.rows_affected())
    }

    async fn renew_automation_lease(
        &self,
        domain: DomainId,
        loop_kind: &str,
        token: &str,
        now: &str,
    ) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let done = sqlx::query(
            "UPDATE automation_lease SET renewed_at=$4 \
             WHERE domain_id=$1 AND loop_kind=$2 AND token=$3",
        )
        .bind(domain.0)
        .bind(loop_kind)
        .bind(token)
        .bind(now)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(done.rows_affected() > 0)
    }

    async fn release_automation_lease(
        &self,
        domain: DomainId,
        loop_kind: &str,
        token: &str,
    ) -> Result<Option<AutomationLease>> {
        let mut conn = self.acquire().await?;
        let row = sqlx::query(AUTOMATION_LEASE_RELEASE_SQL)
            .bind(domain.0)
            .bind(loop_kind)
            .bind(token)
            .fetch_optional(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        row.map(|r| automation_lease_of(&r)).transpose()
    }

    async fn record_automation_run(
        &self,
        domain: DomainId,
        loop_kind: &str,
        run: &AutomationRun,
        keep: usize,
    ) -> Result<()> {
        let count = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        sqlx::query(
            "INSERT INTO automation_run(domain_id, loop_kind, started_at, ended_at, runner, \
             account, outcome, done, \"left\", judgment_waiting, summary, pr_url, left_items, \
                 due_at_start, failure_kind, model_usage) \
             VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        )
        .bind(domain.0)
        .bind(loop_kind)
        .bind(&run.started_at)
        .bind(&run.ended_at)
        .bind(&run.runner)
        .bind(run.account.as_deref())
        .bind(&run.outcome)
        .bind(count(run.done))
        .bind(count(run.left))
        .bind(count(run.judgment_waiting))
        .bind(&run.summary)
        .bind(run.pr_url.as_deref())
        .bind(serde_json::to_string(&run.left_items)?)
        .bind(serde_json::to_string(&run.due_at_start)?)
        .bind(run.failure_kind.as_deref())
        .bind(usage_to_cell(&run.usage)?)
        .execute(&mut *c)
        .await
        .map_err(IndexError::from)?;
        // The newest `keep` by id stay; the id grows with every insert. Not
        // one transaction: a prune that does not land is done by the next.
        sqlx::query(
            "DELETE FROM automation_run WHERE domain_id=$1 AND loop_kind=$2 AND id <= \
             COALESCE((SELECT id FROM automation_run WHERE domain_id=$1 AND loop_kind=$2 \
             ORDER BY id DESC LIMIT 1 OFFSET $3), -1)",
        )
        .bind(domain.0)
        .bind(loop_kind)
        .bind(i64::try_from(keep).unwrap_or(i64::MAX))
        .execute(&mut *c)
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    async fn set_reflection_reconcile(
        &self,
        domain: DomainId,
        state: &ReflectionReconcile,
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query(
            "INSERT INTO reflection_reconcile \
             (domain_id, path, last_reconciled, outcome, pact_hash, version) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (domain_id, path) DO UPDATE SET \
             last_reconciled=excluded.last_reconciled, outcome=excluded.outcome, \
             pact_hash=excluded.pact_hash, version=excluded.version",
        )
        .bind(domain.0)
        .bind(&state.path)
        .bind(&state.last_reconciled)
        .bind(&state.outcome)
        .bind(&state.pact_hash)
        .bind(&state.version)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    async fn set_reflection_dismissal(
        &self,
        domain: DomainId,
        dismissal: &ReflectionDismissal,
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query(
            "INSERT INTO reflection_dismissal \
             (domain_id, folder, version, dismissed_by, dismissed_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (domain_id, folder) DO UPDATE SET \
             version=excluded.version, dismissed_by=excluded.dismissed_by, \
             dismissed_at=excluded.dismissed_at",
        )
        .bind(domain.0)
        .bind(&dismissal.folder)
        .bind(&dismissal.version)
        .bind(&dismissal.by)
        .bind(&dismissal.at)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    async fn delete_reflection_dismissal(&self, domain: DomainId, folder: &str) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let gone = sqlx::query("DELETE FROM reflection_dismissal WHERE domain_id=$1 AND folder=$2")
            .bind(domain.0)
            .bind(folder)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?
            .rows_affected();
        Ok(gone > 0)
    }

    async fn swap_reflection_reconcile_hash(
        &self,
        domain: DomainId,
        path: &str,
        seen_hash: &str,
        seen_at: &str,
        hash: &str,
    ) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let done = sqlx::query(
            "UPDATE reflection_reconcile SET pact_hash=$5 \
             WHERE domain_id=$1 AND path=$2 AND pact_hash=$3 AND last_reconciled=$4",
        )
        .bind(domain.0)
        .bind(path)
        .bind(seen_hash)
        .bind(seen_at)
        .bind(hash)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(done.rows_affected() > 0)
    }

    async fn move_reflection_reconcile(
        &self,
        domain: DomainId,
        from: &str,
        to: &str,
    ) -> Result<()> {
        if from == to {
            return Ok(());
        }
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        // The target's state goes only when there is one to take its place.
        sqlx::query(
            "DELETE FROM reflection_reconcile WHERE domain_id=$1 AND path=$3 \
             AND EXISTS (SELECT 1 FROM reflection_reconcile \
             WHERE domain_id=$1 AND path=$2)",
        )
        .bind(domain.0)
        .bind(from)
        .bind(to)
        .execute(&mut *c)
        .await
        .map_err(IndexError::from)?;
        sqlx::query("UPDATE reflection_reconcile SET path=$3 WHERE domain_id=$1 AND path=$2")
            .bind(domain.0)
            .bind(from)
            .bind(to)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        sqlx::query("DELETE FROM reflection_covered WHERE domain_id=$1 AND path=$2")
            .bind(domain.0)
            .bind(to)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        sqlx::query("UPDATE reflection_covered SET path=$3 WHERE domain_id=$1 AND path=$2")
            .bind(domain.0)
            .bind(from)
            .bind(to)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    async fn update_reflection_covered(
        &self,
        domain: DomainId,
        path: &str,
        add: &[(String, String)],
        remove: &[String],
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        for (permalink, checksum) in add {
            sqlx::query(
                "INSERT INTO reflection_covered (domain_id, path, permalink, checksum) \
                 VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (domain_id, path, permalink) DO UPDATE SET \
                 checksum=excluded.checksum",
            )
            .bind(domain.0)
            .bind(path)
            .bind(permalink)
            .bind(checksum)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        }
        for permalink in remove {
            sqlx::query(
                "DELETE FROM reflection_covered WHERE domain_id=$1 AND path=$2 AND permalink=$3",
            )
            .bind(domain.0)
            .bind(path)
            .bind(permalink)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        }
        Ok(())
    }

    async fn set_reflection_disclosures(
        &self,
        domain: DomainId,
        path: &str,
        records: Option<&str>,
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        match records {
            Some(records) => sqlx::query(
                "INSERT INTO reflection_disclosure (domain_id, path, records) VALUES ($1, $2, $3) \
                 ON CONFLICT (domain_id, path) DO UPDATE SET records=excluded.records",
            )
            .bind(domain.0)
            .bind(path)
            .bind(records),
            None => sqlx::query("DELETE FROM reflection_disclosure WHERE domain_id=$1 AND path=$2")
                .bind(domain.0)
                .bind(path),
        }
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    async fn swap_host_move(
        &self,
        domain: DomainId,
        expected: Option<&str>,
        next: Option<&HostMove>,
    ) -> Result<bool> {
        let next = next.map(crate::store::host_move_text);
        let mut conn = self.acquire().await?;
        let done = sqlx::query(
            "UPDATE domain SET host_move=$1 WHERE id=$2 AND host_move IS NOT DISTINCT FROM $3",
        )
        .bind(next)
        .bind(domain.0)
        .bind(expected)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(done.rows_affected() > 0)
    }

    async fn set_last_domain_host(
        &self,
        domain: DomainId,
        instance_id: &str,
        label: &str,
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query("UPDATE domain SET last_host_id=$1, last_host_label=$2 WHERE id=$3")
            .bind(instance_id)
            .bind(label)
            .bind(domain.0)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    async fn end_rebuild_stamped(&self, domain: DomainId, started: &str) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query(
            "UPDATE domain SET rebuild_started=NULL, rebuild_kind=NULL WHERE id=$1 AND rebuild_started=$2",
        )
        .bind(domain.0)
        .bind(started)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    async fn set_host_move(&self, domain: DomainId, host_move: Option<&HostMove>) -> Result<()> {
        let text = host_move.map(crate::store::host_move_text);
        let mut conn = self.acquire().await?;
        sqlx::query("UPDATE domain SET host_move=$1 WHERE id=$2")
            .bind(text)
            .bind(domain.0)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    async fn upsert_asset(
        &self,
        table: AssetTable,
        domain: DomainId,
        row: &AttachmentRow,
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query(asset_sql(table).upsert)
            .bind(domain.0)
            .bind(&row.path)
            .bind(&row.sha256)
            .bind(&row.mime)
            .bind(row.size as i64)
            .bind(&row.modified)
            .execute(conn.as_mut())
            .await
            .map_err(IndexError::from)?;
        Ok(())
    }

    async fn delete_asset(&self, table: AssetTable, domain: DomainId, path: &str) -> Result<bool> {
        let sql = asset_sql(table);
        // The declared `ON DELETE CASCADE` would take the blob here, but it is
        // deleted explicitly so both backends behave alike: Turso's connection
        // does not enable foreign keys, so its cascade never fires.
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        if let Some(blobs) = sql.delete_blobs {
            sqlx::query(blobs)
                .bind(domain.0)
                .bind(path)
                .execute(&mut *c)
                .await
                .map_err(IndexError::from)?;
        }
        let n = sqlx::query(sql.delete)
            .bind(domain.0)
            .bind(path)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?
            .rows_affected();
        Ok(n > 0)
    }

    async fn write_attachment_blob(
        &self,
        domain: DomainId,
        path: &str,
        bytes: &[u8],
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        let id = query_first(
            &mut *c,
            "SELECT id FROM attachment WHERE domain_id=$1 AND path=$2",
            vec![Param::Int(domain.0), Param::Text(path.to_string())],
        )
        .await?
        .and_then(|r| cell_i64(&r, 0))
        .ok_or_else(|| IndexError::Constraint(format!("no attachment row at `{path}`")))?;
        sqlx::query(
            "INSERT INTO attachment_blob(attachment_id, content) VALUES($1, $2) \
             ON CONFLICT(attachment_id) DO UPDATE SET content=excluded.content",
        )
        .bind(id)
        .bind(bytes)
        .execute(&mut *c)
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    async fn upsert_reflection(&self, domain: DomainId, row: &ReflectionRow) -> Result<()> {
        let mut conn = self.acquire().await?;
        sqlx::query(
            "INSERT INTO reflection(domain_id, path, title, content, sha256, size, modified) \
             VALUES($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT(domain_id, path) DO UPDATE SET \
                 title=excluded.title, content=excluded.content, sha256=excluded.sha256, \
                 size=excluded.size, modified=excluded.modified",
        )
        .bind(domain.0)
        .bind(&row.path)
        .bind(&row.title)
        .bind(&row.content)
        .bind(&row.sha256)
        .bind(row.size as i64)
        .bind(&row.modified)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?;
        Ok(())
    }

    async fn delete_reflection(&self, domain: DomainId, path: &str) -> Result<bool> {
        // Takes the page's chunks too (R53), so the coverage snapshot is now
        // stale.
        let _coverage = self.invalidate_coverage();
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        sqlx::query("DELETE FROM reflection_chunk WHERE domain_id=$1 AND path=$2")
            .bind(domain.0)
            .bind(path)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        sqlx::query("DELETE FROM reflection_reconcile WHERE domain_id=$1 AND path=$2")
            .bind(domain.0)
            .bind(path)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        sqlx::query("DELETE FROM reflection_covered WHERE domain_id=$1 AND path=$2")
            .bind(domain.0)
            .bind(path)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        let n = sqlx::query("DELETE FROM reflection WHERE domain_id=$1 AND path=$2")
            .bind(domain.0)
            .bind(path)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?
            .rows_affected();
        Ok(n > 0)
    }

    async fn replace_reflection_chunks(
        &self,
        domain: DomainId,
        path: &str,
        chunks: &[NewReflectionChunk],
    ) -> Result<()> {
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();
        // The set the page already holds is left alone, vectors and all.
        let held = query_all(
            &mut *c,
            REFLECTION_CHUNKS_SQL,
            vec![Param::Int(domain.0), Param::Text(path.to_string())],
        )
        .await?;
        if already_stored(
            held.iter()
                .map(|r| (reflection_chunk_from_row(r), has_vector(r, 6))),
            chunks,
            |chunk| &chunk.chunk.text_hash,
        ) {
            return Ok(());
        }
        // Deletes and reinserts this page's chunks, so the coverage snapshot
        // is now stale.
        let _coverage = self.invalidate_coverage();
        // Carry over the vector of any chunk whose fingerprint is unchanged, as
        // `replace_chunks` does within an engram. This selects the raw
        // `embedding` column, so it runs with `.persistent(false)` for the
        // reason `replace_chunks`' carry SELECT does (see the module doc).
        let existing = sqlx::query(
            "SELECT text_hash, model, dims, embedding FROM reflection_chunk \
             WHERE domain_id=$1 AND path=$2 AND embedding IS NOT NULL",
        )
        .persistent(false)
        .bind(domain.0)
        .bind(path)
        .fetch_all(&mut *c)
        .await
        .map_err(IndexError::from)?;
        let mut carry: HashMap<String, (Option<String>, Option<i64>, pgvector::Vector)> =
            HashMap::new();
        for r in &existing {
            let Some(hash) = cell_text(r, 0) else {
                continue;
            };
            let model = r.try_get::<Option<String>, _>(1).ok().flatten();
            let dims = r.try_get::<Option<i64>, _>(2).ok().flatten();
            let Some(emb) = r.try_get::<Option<pgvector::Vector>, _>(3).ok().flatten() else {
                continue;
            };
            carry.insert(hash, (model, dims, emb));
        }

        sqlx::query("DELETE FROM reflection_chunk WHERE domain_id=$1 AND path=$2")
            .bind(domain.0)
            .bind(path)
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;

        // One 11-column multi-row insert per batch: a carry hit binds its
        // preserved model, dims and embedding, a miss binds NULL for all three
        // and leaves the chunk pending embedding.
        for batch in chunks.chunks(REFLECTION_INSERT_CHUNK) {
            let mut params: Vec<Param> = Vec::with_capacity(batch.len() * 11);
            for chunk in batch {
                params.push(Param::Int(domain.0));
                params.push(Param::Text(path.to_string()));
                params.push(Param::Int(chunk.chunk.seq));
                params.push(Param::Int(chunk.section_ord));
                params.push(Param::TextOpt(chunk.section.clone()));
                params.push(Param::Text(chunk.heading.clone()));
                params.push(Param::Text(chunk.chunk.text.clone()));
                params.push(Param::Text(chunk.chunk.text_hash.clone()));
                match carry.get(&chunk.chunk.text_hash) {
                    Some((model, dims, emb)) => {
                        params.push(Param::TextOpt(model.clone()));
                        params.push(Param::IntOpt(*dims));
                        params.push(Param::VectorOpt(Some(emb.clone())));
                    }
                    None => {
                        params.push(Param::TextOpt(None));
                        params.push(Param::IntOpt(None));
                        params.push(Param::VectorOpt(None));
                    }
                }
            }
            let sql = format!(
                "INSERT INTO reflection_chunk(domain_id, path, seq, section_ord, section, heading, \
                 text, text_hash, model, dims, embedding) VALUES {}",
                value_rows(11, batch.len(), None)
            );
            exec(&mut *c, &sql, params).await?;
        }
        Ok(())
    }

    async fn begin(&self) -> Result<Tx<'_>> {
        let mut guard = self.tx.lock().await;
        settle_abandoned(&self.abandoned, &mut guard).await;
        if guard.is_some() {
            return Err(IndexError::db("a transaction is already open"));
        }
        let (mut c, used) = self.take_for_use().await?;
        sqlx::query("BEGIN")
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        *guard = Some(c);
        self.coverage.began();
        crate::reader::txn::opened();
        Ok(Tx::new(self, used))
    }

    async fn commit_open(&self, _: TxKey) -> Result<()> {
        let mut guard = self.tx.lock().await;
        if let Some(mut c) = guard.take() {
            let committed = sqlx::query("COMMIT").execute(&mut *c).await;
            // The connection went back to the pool with the transaction over
            // either way: a failed COMMIT ends it on the server.
            self.coverage.ended(committed.is_err());
            crate::reader::txn::closed();
            committed.map_err(IndexError::from)?;
        }
        Ok(())
    }

    async fn rollback_open(&self, _: TxKey) -> Result<()> {
        let mut guard = self.tx.lock().await;
        if let Some(mut c) = guard.take() {
            let _ = sqlx::query("ROLLBACK").execute(&mut *c).await;
        }
        // A rolled-back tag insert leaves its cached id pointing at a row that no
        // longer exists, so drop the cache after a rollback.
        self.tag_cache.lock().unwrap().clear();
        // A rollback also reverts any chunk mutation made in the transaction, so a
        // snapshot recomputed mid-transaction must not survive it.
        self.coverage.ended(true);
        crate::reader::txn::closed();
        Ok(())
    }

    fn abandon(&self, _: TxKey) {
        // The transaction's connection, when no statement holds the slot
        // right now: rolled back on a task of its own, so its row locks go
        // at once and it returns to the pool clean. A slot a statement still
        // holds is marked instead, and the next `begin` or statement rolls it
        // back.
        match self.tx.try_lock() {
            Ok(mut guard) => {
                if let Some(c) = guard.take() {
                    roll_back_in_background(c);
                }
                self.abandoned.store(false, Ordering::Release);
            }
            // A statement holds the slot: only the mark can be set here, so
            // the dead connection and its row locks stay until the next
            // `begin` or `acquire` on this store settles them. Rare, because
            // a statement holds the slot only while it runs, and the future
            // that dropped this Tx is usually the one that ran it, so its
            // guard is gone before the Tx drops.
            Err(_) => self.abandoned.store(true, Ordering::Release),
        }
        // `unwrap_or_else`, not `unwrap`: this runs inside `Drop`, maybe
        // during a panic's unwind, where a second panic aborts the process.
        self.tag_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.coverage.ended(true);
        crate::reader::txn::closed();
    }

    fn read_pool(&self) -> Option<Arc<dyn ReadStore>> {
        self.readers
            .clone()
            .map(|readers| readers as Arc<dyn ReadStore>)
    }
}

/// Roll back the transaction a dropped `Tx` left on `c`, on a task of its own
/// (a `Drop` cannot await). sqlx does not track a `BEGIN` sent as plain SQL,
/// so a connection whose `ROLLBACK` failed, or that cannot get a task (no
/// runtime), is closed rather than given back: closing the session ends the
/// transaction on the server.
fn roll_back_in_background(c: PoolConnection<Postgres>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        drop(c.detach());
        return;
    };
    runtime.spawn(roll_back_abandoned(c));
}

/// Roll back an abandoned transaction's connection and give it back to the
/// pool, or close it when the rollback fails.
async fn roll_back_abandoned(mut c: PoolConnection<Postgres>) {
    if let Err(e) = sqlx::query("ROLLBACK").execute(&mut *c).await {
        tracing::warn!("an abandoned transaction did not roll back, closing its session: {e}");
        drop(c.detach());
    }
}

/// Roll back the transaction in `slot` when `abandoned` says a dropped `Tx`
/// left it there (see `PostgresStore::abandon`). Its bookkeeping already ran
/// at the drop.
async fn settle_abandoned(abandoned: &AtomicBool, slot: &mut Option<PoolConnection<Postgres>>) {
    if abandoned.swap(false, Ordering::AcqRel)
        && let Some(c) = slot.take()
    {
        roll_back_abandoned(c).await;
    }
}

impl PostgresStore {
    /// The compare of a compare-and-swap on the base row at `path`.
    ///
    /// A plain SELECT is not that under READ COMMITTED: it reads the last
    /// committed sha without waiting for a writer that holds the row, so a
    /// second instance's uncommitted write would pass the compare and then be
    /// overwritten when it commits. The compare is therefore a guarded no-op
    /// UPDATE: it takes the row lock (waiting for that writer), then re-reads
    /// the row as committed and matches only while it still carries the
    /// expected sha. `Ok(true)` when it matched (the row is the caller's,
    /// locked to the end of the transaction), `Ok(false)` when there is no row
    /// at all, and [`IndexError::StaleEdit`] when there is one that moved on.
    async fn guarded_compare(&self, domain: DomainId, path: &str, expected: &str) -> Result<bool> {
        let mut conn = self.acquire().await?;
        let matched = sqlx::query(
            "UPDATE engram SET sha256=sha256 \
             WHERE domain_id=$1 AND path=$2 AND actor = '' AND sha256=$3",
        )
        .bind(domain.0)
        .bind(path)
        .bind(expected)
        .execute(conn.as_mut())
        .await
        .map_err(IndexError::from)?
        .rows_affected();
        if matched > 0 {
            return Ok(true);
        }
        let stored =
            sqlx::query("SELECT sha256 FROM engram WHERE domain_id=$1 AND path=$2 AND actor = ''")
                .bind(domain.0)
                .bind(path)
                .fetch_optional(conn.as_mut())
                .await
                .map_err(IndexError::from)?
                .and_then(|r| cell_text(&r, 0));
        crate::store::compare_outcome(stored, expected)
    }

    /// Write one row of the `engram` table, in one actor's dimension.
    ///
    /// The single writer behind both [`Store::upsert_engram`] (the empty actor,
    /// the base row) and [`Store::upsert_overlay`] (an actor key), for the
    /// reason its Turso twin gives: a draft is a full engram row with the same
    /// children and the same id-stable upsert, not a second shape.
    ///
    /// Everything here is scoped to `actor`, the duplicate-permalink probe
    /// included: two actors may each hold `a` in their own dimension, and only
    /// a clash inside one actor's own is a conflict.
    async fn upsert_row(
        &self,
        domain: DomainId,
        actor: &str,
        record: &EngramRecord,
    ) -> Result<EngramId> {
        let mut conn = self.acquire().await?;
        let c = conn.as_mut();

        // One probe for both the existing-by-path row and a duplicate permalink
        // owned by a different path. Pre-checking the duplicate keeps a failing
        // unique-violation from aborting the surrounding batch transaction, so
        // the sync engine can collect it into `failed` instead.
        // Planned on every call, never from a cached generic plan: a generic
        // plan made while `engram` was empty (the first index of a new
        // database) walks the domain on every later probe. Planning costs a
        // few microseconds; the walk cost 9.9 ms per probe at 20,000 engrams.
        let probe = sqlx::query(UPSERT_PROBE_SQL)
            .persistent(false)
            .bind(domain.0)
            .bind(&record.path)
            .bind(&record.permalink)
            .bind(actor)
            .fetch_all(&mut *c)
            .await
            .map_err(IndexError::from)?;
        let mut existing_id: Option<i64> = None;
        for r in &probe {
            let row_path = cell_text(r, 1).unwrap_or_default();
            if row_path == record.path {
                existing_id = cell_i64(r, 0);
            } else {
                return Err(IndexError::Constraint(format!(
                    "permalink '{}' already used by '{}'",
                    record.permalink, row_path
                )));
            }
        }

        // `RETURNING id` yields the id on both insert and conflict-update, so no
        // separate id lookup is needed.
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO engram(domain_id, path, permalink, title, engram_type, status, \
             recorded_at, valid_from, valid_to, timestamp, description, metadata, \
             mtime, size, sha256, actor, tombstone) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12::jsonb,$13,$14,$15,$16,$17) \
             ON CONFLICT(domain_id, path, actor) DO UPDATE SET \
             permalink=EXCLUDED.permalink, title=EXCLUDED.title, engram_type=EXCLUDED.engram_type, \
             status=EXCLUDED.status, recorded_at=EXCLUDED.recorded_at, valid_from=EXCLUDED.valid_from, \
             valid_to=EXCLUDED.valid_to, timestamp=EXCLUDED.timestamp, description=EXCLUDED.description, \
             metadata=EXCLUDED.metadata, mtime=EXCLUDED.mtime, \
             size=EXCLUDED.size, sha256=EXCLUDED.sha256, tombstone=EXCLUDED.tombstone \
             RETURNING id",
        )
        .bind(domain.0)
        .bind(&record.path)
        .bind(&record.permalink)
        .bind(&record.title)
        .bind(&record.engram_type)
        .bind(&record.status)
        .bind(record.recorded_at.as_deref())
        .bind(record.valid_from.as_deref())
        .bind(record.valid_to.as_deref())
        .bind(record.timestamp.as_deref())
        .bind(record.description.as_deref())
        .bind(record.metadata.to_string())
        .bind(record.stamp.mtime)
        .bind(record.stamp.size as i64)
        .bind(&record.stamp.sha256)
        .bind(actor)
        .bind(record.tombstone)
        .fetch_one(&mut *c)
        .await
        .map_err(IndexError::from)?;
        let engram_id = row.0;

        // The body, in the same write: its own row keyed by the engram's id, so
        // every seek into `engram` reads a narrow row instead of the whole
        // payload. Mirrored from the Turso backend, which is where the cost was.
        sqlx::query(
            "INSERT INTO engram_content(engram_id, content) VALUES($1, $2) \
             ON CONFLICT(engram_id) DO UPDATE SET content=EXCLUDED.content",
        )
        .bind(engram_id)
        .bind(&record.content)
        .execute(&mut *c)
        .await
        .map_err(IndexError::from)?;

        // Only an update needs its stale child rows cleared first.
        if existing_id.is_some() {
            delete_children(&mut *c, engram_id).await?;
        }

        // A base row whose title holds a `#`: references that name it whole
        // and were bound through their split target before it existed are
        // unbound, so the resolve pass after this write binds them here.
        if actor.is_empty() && record.title.contains('#') {
            for table in ["relation", "link"] {
                exec(
                    &mut *c,
                    &crate::store::unbind_shadowed_by_title_sql(table, "$1", "$2"),
                    vec![Param::Int(domain.0), Param::Text(record.title.clone())],
                )
                .await?;
            }
        }

        // Observations: insert in chunks and read each new row's id back joined
        // on its source line (unique within one engram), so observation tags map
        // to the right observation without relying on RETURNING row order.
        let mut obs_id_by_line: HashMap<i64, i64> = HashMap::new();
        for batch in record.observations.chunks(INSERT_CHUNK) {
            let mut params: Vec<Param> = Vec::with_capacity(batch.len() * 5);
            for obs in batch {
                params.push(Param::Int(engram_id));
                params.push(Param::Int(obs.line as i64));
                params.push(Param::Text(obs.category.clone()));
                params.push(Param::Text(obs.content.clone()));
                params.push(Param::TextOpt(obs.context.clone()));
            }
            let rows = query_all(&mut *c, &observation_insert_sql(batch.len()), params).await?;
            for r in &rows {
                if let (Some(id), Some(line)) = (cell_i64(r, 0), cell_i64(r, 1)) {
                    obs_id_by_line.insert(line, id);
                }
            }
        }

        // Observation tags: intern each tag through the cache, then insert the
        // (observation, tag) pairs in multi-row statements.
        let mut obs_tag_pairs: Vec<(i64, i64)> = Vec::new();
        for obs in &record.observations {
            let Some(&oid) = obs_id_by_line.get(&(obs.line as i64)) else {
                continue;
            };
            for tag in &obs.tags {
                let tid = self.tag_id(&mut *c, tag).await?;
                obs_tag_pairs.push((oid, tid));
            }
        }
        for batch in obs_tag_pairs.chunks(INSERT_CHUNK) {
            let mut params: Vec<Param> = Vec::with_capacity(batch.len() * 2);
            for (oid, tid) in batch {
                params.push(Param::Int(*oid));
                params.push(Param::Int(*tid));
            }
            let sql = format!(
                "INSERT INTO observation_tag(observation_id, tag_id) VALUES {} ON CONFLICT DO NOTHING",
                value_rows(2, batch.len(), None)
            );
            exec(&mut *c, &sql, params).await?;
        }

        for batch in record.relations.chunks(INSERT_CHUNK) {
            let mut params: Vec<Param> = Vec::with_capacity(batch.len() * 9);
            for rel in batch {
                params.push(Param::Int(engram_id));
                params.push(Param::Int(domain.0));
                params.push(Param::Int(rel.line as i64));
                params.push(Param::Text(rel.rel_type.clone()));
                params.push(Param::Text(rel.to_target.clone()));
                params.push(Param::TextOpt(rel.to_domain.clone()));
                params.push(Param::Text(rel.to_raw.clone()));
                params.push(Param::TextOpt(rel.to_alias.clone()));
                params.push(Param::TextOpt(rel.to_whole.clone()));
            }
            let sql = format!(
                "INSERT INTO relation(engram_id, domain_id, line, rel_type, to_target, to_domain, to_raw, to_alias, to_whole, to_id) VALUES {}",
                value_rows(9, batch.len(), Some("NULL"))
            );
            exec(&mut *c, &sql, params).await?;
        }

        for batch in record.links.chunks(INSERT_CHUNK) {
            let mut params: Vec<Param> = Vec::with_capacity(batch.len() * 8);
            for link in batch {
                params.push(Param::Int(engram_id));
                params.push(Param::Int(domain.0));
                params.push(Param::Int(link.line as i64));
                params.push(Param::Text(link.to_target.clone()));
                params.push(Param::TextOpt(link.to_domain.clone()));
                params.push(Param::Text(link.to_raw.clone()));
                params.push(Param::TextOpt(link.to_alias.clone()));
                params.push(Param::TextOpt(link.to_whole.clone()));
            }
            let sql = format!(
                "INSERT INTO link(engram_id, domain_id, line, to_target, to_domain, to_raw, to_alias, to_whole, to_id) VALUES {}",
                value_rows(8, batch.len(), Some("NULL"))
            );
            exec(&mut *c, &sql, params).await?;
        }

        // Engram tags: intern each tag, then insert the pairs in multi-row
        // statements.
        let mut tag_ids: Vec<i64> = Vec::with_capacity(record.tags.len());
        for tag in &record.tags {
            tag_ids.push(self.tag_id(&mut *c, tag).await?);
        }
        for batch in tag_ids.chunks(INSERT_CHUNK) {
            let mut params: Vec<Param> = Vec::with_capacity(batch.len() * 2);
            for tid in batch {
                params.push(Param::Int(engram_id));
                params.push(Param::Int(*tid));
            }
            let sql = format!(
                "INSERT INTO engram_tag(engram_id, tag_id) VALUES {} ON CONFLICT DO NOTHING",
                value_rows(2, batch.len(), None)
            );
            exec(&mut *c, &sql, params).await?;
        }

        // Frontmatter values, exactly where the tag rows are written.
        insert_meta_values(&mut *c, engram_id, &record.metadata).await?;

        Ok(EngramId(engram_id))
    }
}

/// `pool` with an `after_connect` that runs `first` (if any), then
/// [`session::prepare_session`], so every new connection of the pool, a
/// transparent reconnect included, is routed to `schema` and runs the fence
/// check.
fn with_session_setup(
    pool: PgPoolOptions,
    schema: Option<String>,
    role: PgRole,
    fence: Option<OwnerFence>,
    first: Option<&'static str>,
) -> PgPoolOptions {
    pool.after_connect(move |conn, _meta| {
        let schema = schema.clone();
        Box::pin(async move {
            if let Some(first) = first {
                sqlx::raw_sql(first).execute(&mut *conn).await?;
            }
            session::prepare_session(conn, schema.as_deref(), role, fence).await
        })
    })
}

/// How many read connections a store opens by default: [`READ_POOL_SIZE`],
/// or none with `CRYSTALLINE_READ_CONNECTIONS=0`.
pub(crate) fn default_readers() -> usize {
    if read_connections_enabled() {
        READ_POOL_SIZE
    } else {
        0
    }
}

/// A read connection: each call runs in one read-only repeatable-read
/// transaction on a connection of the reader pool, pinned in this store's
/// `tx` for the call, so every statement of a method sees one snapshot and
/// none ever runs on the writer's open transaction.
#[async_trait]
impl ReaderBackend for PostgresStore {
    fn system(&self) -> DbSystem {
        DbSystem::Postgres
    }

    async fn open_read(&self) -> Result<()> {
        if let Some(seen) = &self.reader_generation {
            seen.store(self.coverage.generation(), Ordering::Release);
        }
        // A connection an earlier call left behind is never reused: it may
        // still be inside that call's read transaction.
        self.abandon_read();
        // The wait and the use are measured where the read got its permit
        // (`ReadPool`).
        let (mut c, _) = self.take(false).await?;
        sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *c)
            .await
            .map_err(IndexError::from)?;
        *self.tx.lock().await = Some(c);
        Ok(())
    }

    async fn close_read(&self, ok: bool) {
        let Some(mut c) = self.tx.lock().await.take() else {
            return;
        };
        let end = if ok { "COMMIT" } else { "ROLLBACK" };
        if let Err(e) = sqlx::query(end).execute(&mut *c).await {
            tracing::debug!("a read transaction did not end cleanly ({end}): {e}");
            // A session that may still be in a transaction never serves
            // another call.
            drop(c.detach());
        }
    }

    /// Close the session a cut-off call left in `tx` instead of giving it
    /// back to the pool: sqlx would hand it out again with the read
    /// transaction still open (it does not track a `BEGIN` sent as plain
    /// SQL), and its next caller would read an old snapshot.
    fn abandon_read(&self) {
        if let Ok(mut tx) = self.tx.try_lock()
            && let Some(c) = tx.take()
        {
            tracing::debug!("a read was cut off inside its transaction; closing its session");
            drop(c.detach());
        }
    }
}

#[cfg(test)]
mod tests {
    /// A first connect at start that got no connection names the host and
    /// port, never the credentials, and never calls the database busy.
    #[test]
    fn a_start_connect_timeout_names_the_host_and_no_secret() {
        let text = super::start_connect_timeout("postgres://app:s3cret@db.example:6543/x", 5);
        assert_eq!(
            text,
            "could not connect to the database at db.example:6543 within 5 s"
        );
        assert!(!text.contains("s3cret"));
    }

    /// A pool whose database refuses every connect runs out of time while
    /// connecting, with room for more connections: that reads as a database
    /// that did not answer, not as a busy one. Needs no Postgres: the port
    /// is one nothing listens on.
    #[tokio::test]
    async fn a_pool_that_cannot_connect_is_not_called_busy() {
        use super::*;
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let connect: sqlx::postgres::PgConnectOptions =
            format!("postgres://nobody@127.0.0.1:{port}/none")
                .parse()
                .unwrap();
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(std::time::Duration::from_millis(500))
            .connect_lazy_with(connect);
        let Err(err) = pool.acquire().await else {
            panic!("a connection to a closed port");
        };
        assert!(matches!(err, sqlx::Error::PoolTimedOut), "{err}");
        let e = IndexError::pool_timeout(
            pool.size(),
            u32::try_from(pool.num_idle()).unwrap(),
            pool.options().get_max_connections(),
            0,
        );
        assert!(matches!(e, IndexError::Unreachable { .. }), "{e:?}");
    }

    /// A read connection's session is read-only and uses the writer's
    /// schema, and its transaction never is the writer's pinned one.
    #[tokio::test]
    async fn a_read_connection_refuses_a_write_and_sees_the_writers_schema() {
        use super::*;
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let scratch = ScratchSchema::new(&url, "rdo");
        let store = PostgresStore::open_in_schema_with_readers(&url, scratch.name(), 1)
            .await
            .unwrap();
        store
            .upsert_domain("one", None, DomainKind::Virtual)
            .await
            .unwrap();
        let readers = store.readers.clone().unwrap();
        let lease = readers.lease().await.unwrap();
        let reader = lease.store();
        reader.open_read().await.unwrap();
        assert_eq!(
            reader.domain_names().await.unwrap(),
            vec!["one".to_string()]
        );
        let refused = {
            let mut conn = reader.acquire().await.unwrap();
            sqlx::query("INSERT INTO domain(name, kind) VALUES('two', 'virtual')")
                .execute(conn.as_mut())
                .await
        };
        assert!(
            refused.is_err(),
            "a read-only transaction refuses an insert"
        );
        reader.close_read(false).await;
        drop(lease);
        assert!(store.domain_id("two").await.unwrap().is_none());
    }

    /// A read that gets no connection of the read pool in time is a timeout
    /// of that pool. It waited for its permit only, and it was one use.
    #[tokio::test]
    async fn a_read_that_gets_no_connection_is_a_timeout_of_the_read_pool() {
        use super::*;
        let url = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL").unwrap_or_default();
        if url.is_empty() {
            return;
        }
        let options = crystalline_core::metrics::Options { domains: false };
        let recording = crystalline_core::metrics::testing::record_all(options);
        let scratch = ScratchSchema::new(&url, "rto");
        let store = PostgresStore::open_in_schema_with_readers(&url, scratch.name(), 1)
            .await
            .unwrap();
        let readers = store.readers.clone().unwrap();
        let pool = readers.lease().await.unwrap().store().pool.clone();
        let taken = pool.acquire().await.unwrap();
        let measured = || {
            ["wait_time", "use_time", "timeouts"].map(|metric| {
                recording
                    .points(&format!("db.client.connection.{metric}"))
                    .iter()
                    .map(|point| point.tags[0].1.clone())
                    .collect::<Vec<_>>()
            })
        };
        // The lease above.
        assert_eq!(measured(), [vec!["read"], vec!["read"], vec![]]);
        assert!(readers.domain_names().await.is_err());
        assert_eq!(measured(), [vec!["read"; 2], vec!["read"; 2], vec!["read"]]);
        drop(taken);
    }

    /// The thread that sends the metrics may look at a pool right when its
    /// store closes. What it holds then is no handle on the pool.
    #[tokio::test]
    async fn a_closed_store_takes_its_pool_from_the_metrics() {
        use super::*;
        let options = metrics::Options { domains: false };
        let _recording = metrics::testing::record_all(options);
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://nobody@127.0.0.1:1/none")
            .unwrap();
        let counted = CountedPool::new(Pool::Write, &pool).expect("metrics are on");
        let looked_at = counted.slot.clone();
        assert!(looked_at.lock().unwrap().is_some());
        drop(counted);
        assert!(looked_at.lock().unwrap().is_none());
        assert_eq!(idle_and_used(&looked_at), (0, 0));
    }

    /// A line vector whose stored blob disagrees with its `dims` column is
    /// skipped, not returned: a blob of one float under `dims` 4, and a blob
    /// that is not a whole number of floats, beside one good row. Runs when
    /// `CRYSTALLINE_TEST_POSTGRES_URL` is set, like the parity legs.
    #[tokio::test]
    async fn a_line_vector_whose_width_disagrees_with_its_dims_is_skipped() {
        use super::*;
        let url = match std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") {
            Ok(u) if !u.is_empty() => u,
            _ => {
                eprintln!(
                    "note: skipping the postgres width test (CRYSTALLINE_TEST_POSTGRES_URL is unset)"
                );
                return;
            }
        };
        let schema = format!("ovw_{}", std::process::id());
        let store = PostgresStore::open_in_schema(&url, &schema).await.unwrap();
        store
            .store_observation_vectors(
                "m",
                &[ObservationVector {
                    hash: "good".to_string(),
                    vector: vec![0.1, 0.2, 0.3, 0.4],
                }],
            )
            .await
            .unwrap();
        for (hash, blob) in [("narrow", vec![0u8; 4]), ("ragged", vec![0u8; 17])] {
            sqlx::query(
                "INSERT INTO observation_vector (model, hash, dims, vector) VALUES ($1, $2, 4, $3)",
            )
            .bind("m")
            .bind(hash)
            .bind(blob)
            .execute(&store.pool)
            .await
            .unwrap();
        }
        let asked: Vec<String> = ["good", "narrow", "ragged"]
            .iter()
            .map(|h| h.to_string())
            .collect();
        let got = store.observation_vectors("m", &asked).await.unwrap();
        assert_eq!(got.len(), 1, "only the good row comes back: {got:?}");
        assert_eq!(got["good"], vec![0.1, 0.2, 0.3, 0.4]);
        assert_eq!(
            store
                .observation_vectors_present("m", &asked)
                .await
                .unwrap()
                .len(),
            3
        );
        store.drop_schema().await.unwrap();
    }

    /// The text columns this backend can sort on. A sort key that names one of
    /// these has to carry an explicit collation, because a Postgres database
    /// created under a locale collation orders text differently from Turso's
    /// byte order. Numeric and expression keys are unaffected and are not listed.
    const TEXT_COLUMNS: &[&str] = &[
        "acquired_at",
        "alias",
        "canonical",
        "category",
        "content",
        "context",
        "description",
        "engram_type",
        "heartbeat_at",
        "holder_instance_id",
        "holder_label",
        "last_sync",
        "mime",
        "model",
        "modified",
        "name",
        "path",
        "permalink",
        "recorded_at",
        "rel_type",
        "sha256",
        "status",
        "text_hash",
        "timestamp",
        "title",
        "to_domain",
        "to_target",
        "valid_from",
        "valid_to",
    ];

    /// One `ORDER BY` clause's sort keys, taken from the rest of the source line
    /// (every clause in this backend is written as the tail of its line). The
    /// trailing `LIMIT`/`OFFSET`, the closing string literal and the line
    /// continuation are cut off first, then the keys are split on commas.
    ///
    /// The trailing trim also nibbles the escaped quotes off a final
    /// `COLLATE \"C\"`, leaving `COLLATE \"C`. That is deliberate slack: the
    /// caller only asks whether a key is collated, never for the collation's
    /// name, and unpicking escaped from literal-terminating quotes here would
    /// buy nothing.
    fn sort_keys(tail: &str) -> Vec<String> {
        let mut tail = tail.trim();
        for cut in [" LIMIT ", " OFFSET "] {
            if let Some(i) = tail.find(cut) {
                tail = &tail[..i];
            }
        }
        tail.trim_end_matches(['\\', ' ', ',', ')', ';', '"'])
            .split(',')
            .map(|k| {
                k.trim()
                    .trim_end_matches(" ASC")
                    .trim_end_matches(" DESC")
                    .trim()
                    .to_string()
            })
            .filter(|k| !k.is_empty())
            .collect()
    }

    /// Every `ORDER BY` in this backend names its sort keys, and every key that
    /// is a text column carries `COLLATE "C"`.
    ///
    /// This is the convention the module doc states, checked against the source
    /// rather than left to review: an unpinned text key silently returns the
    /// same rows in a different order than Turso, and because `read_engram`,
    /// `recent` and the filter-only search page all cap their results, a
    /// different order is a different answer rather than a cosmetic difference.
    /// A positional key is rejected outright because it cannot carry a collation
    /// at all, so a compound select or a `SELECT DISTINCT` has to be wrapped in a
    /// subselect and its keys named.
    ///
    /// Only bare column keys are classified; an expression key (a `CASE`, a
    /// `count(*)`, a distance) is left alone, which is what every expression key
    /// here needs. Comment lines are skipped so the prose about these queries can
    /// quote them.
    #[test]
    fn every_text_order_by_is_collation_pinned() {
        let sources = [
            ("postgres/mod.rs", include_str!("mod.rs")),
            ("postgres/search.rs", include_str!("search.rs")),
        ];
        for (file, src) in sources {
            for (n, line) in src.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                let Some(pos) = line.find("ORDER BY ") else {
                    continue;
                };
                for key in sort_keys(&line[pos + "ORDER BY ".len()..]) {
                    assert!(
                        !key.chars().all(|c| c.is_ascii_digit()),
                        "{file}:{} orders by the positional key `{key}`, which cannot carry a \
                         collation. Wrap the select and name the key instead.",
                        n + 1
                    );
                    let column = key.rsplit('.').next().unwrap_or(&key);
                    if TEXT_COLUMNS.contains(&column) {
                        assert!(
                            key.contains("COLLATE"),
                            "{file}:{} orders by the text column `{key}` without a collation. \
                             Pin it with COLLATE \"C\" so it matches Turso's byte order.",
                            n + 1
                        );
                    }
                }
            }
        }
    }

    /// `reference_match`'s tie-break (`crates/index/src/store.rs`) is
    /// interpolated into an `id_order` variable rather than written out as
    /// literal text in this file, so `every_text_order_by_is_collation_pinned`'s
    /// static scan of `postgres/mod.rs` and `postgres/search.rs` can never see
    /// it: the source line only ever carries the placeholder token, which is
    /// not a column `TEXT_COLUMNS` knows about. Adding `store.rs` to that
    /// scan's `sources` would pass vacuously and leave the statement covered by
    /// nothing at all while looking covered, so this closes the gap by scanning
    /// the RENDERED output instead, for all three candidate sets
    /// `reference_match` takes.
    ///
    /// What it pins is that the tie-break needs no collation, which is the
    /// stronger form of pinning one: the key is the primary key on both
    /// backends, so the two dialects agree on the row without either of them
    /// spelling a collation. A text key here would have to carry `COLLATE "C"`
    /// on Postgres and must not carry it on Turso - and, as the wave measured,
    /// a path key also costs the title arm its index on Turso, so this guard
    /// stands beside `the_reference_resolve_pass_seeks_the_title_index` in
    /// `turso/mod.rs` rather than alone.
    ///
    /// One rendering is a single long line carrying four `ORDER BY`
    /// occurrences, one per `COALESCE` arm, so every occurrence is walked
    /// with `match_indices` rather than stopping at the first `find`, and
    /// each occurrence's tail is fed through the same `sort_keys` the static
    /// scan uses.
    #[test]
    fn reference_match_ties_break_on_a_collation_free_key() {
        for (label, candidates) in [
            (
                "Base",
                crate::store::ReferenceCandidates::Base {
                    screen: crate::postgres::REFERENCE_BASE_SCREEN,
                },
            ),
            (
                "View",
                crate::store::ReferenceCandidates::View {
                    screen: "e.actor = 'a'",
                },
            ),
            (
                "DraftsOnly",
                crate::store::ReferenceCandidates::DraftsOnly {
                    screen: "e.actor = 'a'",
                },
            ),
        ] {
            let rendered = crate::store::reference_match("relation", candidates);
            let mut id_keys = 0usize;
            for (pos, _) in rendered.match_indices("ORDER BY ") {
                for key in sort_keys(&rendered[pos + "ORDER BY ".len()..]) {
                    assert!(
                        !key.chars().all(|c| c.is_ascii_digit()),
                        "reference_match({label}) orders by the positional key `{key}`, \
                         which names no column at all."
                    );
                    if key == "e.id" {
                        id_keys += 1;
                        continue;
                    }
                    // The only other key either form carries is the leading
                    // `CASE`, which sorts two integers.
                    assert!(
                        key.starts_with("CASE WHEN") && key.ends_with("END"),
                        "reference_match({label}) orders by `{key}`: the tie-break is \
                         `e.id` so that neither dialect has to spell a collation, and a \
                         text key here would also cost the title arm its index on Turso."
                    );
                    assert!(
                        !key.contains("COLLATE"),
                        "reference_match({label}) collates `{key}`, which sorts integers."
                    );
                }
            }
            assert_eq!(
                id_keys, 6,
                "reference_match({label}) should carry the id tie-break on every one of \
                 its six COALESCE arms: {rendered}"
            );
        }
    }

    #[test]
    fn sort_keys_splits_a_clause_into_its_keys() {
        assert_eq!(
            sort_keys("e.recorded_at DESC, e.permalink ASC LIMIT {limit} OFFSET {offset}\""),
            vec!["e.recorded_at".to_string(), "e.permalink".to_string()]
        );
        assert_eq!(
            sort_keys(
                "CASE WHEN e.permalink=$2 THEN 0 ELSE 1 END, e.path COLLATE \\\"C\\\" LIMIT 1\","
            ),
            vec![
                "CASE WHEN e.permalink=$2 THEN 0 ELSE 1 END".to_string(),
                "e.path COLLATE \\\"C".to_string(),
            ]
        );
        assert_eq!(sort_keys("1, 2\""), vec!["1".to_string(), "2".to_string()]);
    }
}
