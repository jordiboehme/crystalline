//! The Turso-backed [`Store`] implementation.
//!
//! Turso 0.6.1 is SQLite-compatible but young. The design choices forced by its
//! current surface are recorded in `research/turso.md`; the load-bearing ones:
//! native FTS5 is unavailable so search uses a LIKE-candidate scan behind the
//! same `search()` signature; foreign-key cascade is not trusted so child rows
//! are deleted explicitly; `RETURNING` only works through the query path.
//!
//! TEXT sorts byte-wise here, which is what the whole store's ordering contract
//! is defined as, so an `ORDER BY` on a text column needs nothing and may be
//! positional. That is exactly what the [`crate::postgres`] twin has to pin with
//! an explicit `COLLATE "C"` on every text sort key, because a Postgres database
//! created under a locale collation orders text differently; the queries there
//! are otherwise column for column the ones here.
//!
//! A single [`Connection`] is used from a single task, through `Conn`, which
//! runs a statement again when the engine could not create the temp directory
//! for one of its ephemeral tables (see the `conn` module). The M5 daemon will own
//! this store; other processes never open the database concurrently, so Turso's
//! young multi-process path is never exercised. The socket dispatch that the
//! daemon adds will wrap calls to this store, not replace them.

mod conn;
mod migrations;
mod search;

/// The search statements the plan registry (`tests/it/plans.rs`) reads, reachable
/// from outside the crate and from nowhere else in it. `search` is a private
/// submodule, so without this the registry would hold a second copy of each
/// statement, and a copy is a thing that can be right about SQL nobody runs.
/// [`DEFAULT_MIN_SIMILARITY`] is re-exported the same way, for the same
/// reason: the cross-backend parity test in `tests/it/store.rs` reads it rather
/// than holding a second copy of the number.
#[doc(hidden)]
pub use search::{
    DEFAULT_MIN_SIMILARITY, domain_scope_sql, filter_only_count_sql, filter_only_sql,
    lexical_candidate_sql, node_hydrate_sql, semantic_hydrate_sql, semantic_phase1_sql,
};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use crystalline_core::metrics::{self, DbSystem, Pool, PoolWatch};
use turso::{Builder, Connection, Database, Row, Value};

use crate::reader::{
    CoverageCache, CoverageGuard, READ_POOL_SIZE, ReadPool, ReaderBackend, read_connections_enabled,
};
use crate::store::ReadStore;
use conn::Conn;

use crate::alias::{AliasMap, query_uses_tags};
use crate::error::{IndexError, Result};
use crate::store::WorkClaim;
use crate::store::{
    AssetTable, AttachmentRow, BrowseLevel, ChunkJob, ChunkTable, CitedEngram, ContentMention,
    ContradictionRow, CoverageGroup, DerivedRow, DerivedRows, DomainHost, DomainId, DomainKind,
    DomainStats, EdgeKind, EmbeddingCoverage, EmbeddingRow, EngramDescriptor, EngramId,
    EngramRecord, EngramSummary, FileStamp, FtsMode, GraphSlice, HostClaim, HostMove, InboundHit,
    InboundPage, InboundQuery, InboundRef, LINKS_TO, LeadVector, LinkRecord, NamedCount, NewChunk,
    NewReflectionChunk, ObservationRecord, ObservationVector, OutboundRef, Page, RebuildKind,
    RecentFilter, ReferenceCandidates, ReflectionCovered, ReflectionDismissal, ReflectionReconcile,
    ReflectionRow, ReflectionStamp, RelationRecord, ScoredPair, SearchHit, SearchMode, SearchQuery,
    SectionVector, SpellingPlan, Store, StoreInfo, StoredEngram, Tx, TxKey, Vocabulary,
    already_stored, build_vocabulary, changed_spellings, count_references_to_sql,
    domain_url_needles, folder_slash, in_transaction, names_a_domain_url, page_window,
    reference_match, referencing_domains_sql, rename_onto_taken_row, reset_spelled_references_sql,
    resolve_references_to_sql, resolve_spelled_references_sql, spelled_references_sql,
    spelling_plan,
};
use crate::store::{
    AutomationLease, AutomationRun, LeaseClaim, LeaseHolder, usage_from_cell, usage_to_cell,
};
use crate::sweep::{SpelledRef, UnresolvedRef};
use crystalline_core::time;

/// `?from` through `?(from + count - 1)`, comma separated: an `IN` list's
/// placeholders.
fn placeholders(from: usize, count: usize) -> String {
    (from..from + count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// How many pages a read connection caches, against turso's default of
/// 2000. Searches scan the whole chunk table, far past any cache; what a
/// cache helps is the b-tree interior pages of a point read, and 256 pages
/// hold those. So four readers keep about 4 MiB of pages instead of 32 MiB.
const READER_CACHE_PAGES: usize = 256;

/// A Turso-backed store. Open one with [`TursoStore::open`].
pub struct TursoStore {
    // The database handle is retained so the connection stays valid.
    _db: Database,
    conn: Conn,
    db_path: Option<String>,
    schema_version: i64,
    fts_native: bool,
    // Tag name to id, to avoid re-interning tags during a sync.
    tag_cache: Mutex<HashMap<String, i64>>,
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
    // read transaction began, which decides whether its coverage fill is
    // kept. `None` on the writer.
    reader_generation: Option<AtomicU64>,
    // The read connections beside this writer, `None` on a reader, on an
    // in-memory store and with read connections turned off.
    readers: Option<Arc<ReadPool<TursoStore>>>,
    // Counts the read connections for the metrics while this store lives.
    // `None` without readers and with metrics off.
    _counted: Option<PoolWatch>,
    // The unreadable database this store was opened beside, when
    // `open_resilient` found one and moved it out of the way. `None` for every
    // ordinary open, which is every open but that one.
    set_aside: Option<PathBuf>,
}

/// `path` with `suffix` appended to its file name, for the `-wal` / `-shm`
/// sidecars a turso database keeps beside itself. Appending to the OS string
/// rather than to the extension is what keeps `index.db-wal` from becoming
/// `index-wal.db`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    if suffix.is_empty() {
        return path.to_path_buf();
    }
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

impl TursoStore {
    /// Give `spelling` to domain `id` as its own name, taking it from any
    /// domain that held it as a canonical name or alias: local names win.
    async fn claim_own_spelling(&self, spelling: &str, id: DomainId) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO domain_spelling(spelling, domain_id) VALUES(?1, ?2) \
                 ON CONFLICT(spelling) DO UPDATE SET domain_id=excluded.domain_id",
                vec![Value::Text(spelling.to_string()), Value::Integer(id.0)],
            )
            .await?;
        Ok(())
    }

    /// [`Self::claim_own_spelling`] for a renamed row. When another domain held
    /// the spelling, the references bound through it pointed at that domain,
    /// so they are unbound here for the next resolve pass: the spelling table
    /// changes under them in this call, and no later diff would see it.
    async fn take_spelling_for_rename(&self, spelling: &str, id: DomainId) -> Result<()> {
        let holder = query_first(
            &self.conn,
            "SELECT domain_id FROM domain_spelling WHERE spelling=?1",
            vec![Value::Text(spelling.to_string())],
        )
        .await?
        .and_then(|r| cell_i64(&r, 0));
        if holder.is_some_and(|h| h != id.0) {
            let list = placeholders(1, 1);
            for table in ["relation", "link"] {
                self.conn
                    .execute(
                        &reset_spelled_references_sql(table, &list),
                        vec![Value::Text(spelling.to_string())],
                    )
                    .await?;
            }
        }
        self.claim_own_spelling(spelling, id).await
    }

    /// Open (creating if needed) a store at a filesystem path and migrate it,
    /// with [`READ_POOL_SIZE`] read connections beside the writer unless
    /// `CRYSTALLINE_READ_CONNECTIONS=0` turns them off.
    pub async fn open(path: &Path) -> Result<TursoStore> {
        let readers = if read_connections_enabled() {
            READ_POOL_SIZE
        } else {
            0
        };
        Self::open_with_readers(path, readers).await
    }

    /// [`TursoStore::open`] with `readers` read connections, whatever the
    /// environment says; `0` opens none, and every read then runs on the
    /// writer.
    pub async fn open_with_readers(path: &Path, readers: usize) -> Result<TursoStore> {
        let path_str = path.to_string_lossy().to_string();
        let mut store = Self::build(&path_str, Some(path_str.clone())).await?;
        // Engram text, private domains included: owner-only on Unix, including
        // a database that was just created at the umask's mode. Best effort,
        // like the state folder itself.
        if let Err(e) = crystalline_core::owner_only::tighten_database(path) {
            tracing::warn!("could not make {} owner-only: {e}", path.display());
        }
        if readers > 0 {
            let mut slots = Vec::with_capacity(readers);
            for _ in 0..readers {
                slots.push(store.reader().await?);
            }
            let pool = ReadPool::new(slots).map_err(|e| {
                IndexError::db(format!("could not start the read connections: {e}"))
            })?;
            store._counted = pool.watch();
            store.readers = Some(Arc::new(pool));
        }
        Ok(store)
    }

    /// One read connection beside this writer: a connection of the same
    /// database (so it shares the WAL and the page store), refusing writes
    /// (`query_only`), and sharing the coverage cache.
    ///
    /// Its page cache is held to [`READER_CACHE_PAGES`].
    async fn reader(&self) -> Result<TursoStore> {
        let conn = self._db.connect().map_err(IndexError::from)?;
        conn.execute("PRAGMA busy_timeout = 5000", ()).await?;
        conn.execute("PRAGMA query_only = 1", ()).await?;
        conn.execute(&format!("PRAGMA cache_size = {READER_CACHE_PAGES}"), ())
            .await?;
        Ok(TursoStore {
            _db: self._db.clone(),
            conn: Conn::reader(conn),
            db_path: self.db_path.clone(),
            schema_version: self.schema_version,
            fts_native: self.fts_native,
            tag_cache: Mutex::new(HashMap::new()),
            coverage: self.coverage.clone(),
            reader_generation: Some(AtomicU64::new(0)),
            readers: None,
            _counted: None,
            set_aside: None,
        })
    }

    /// Open an in-memory store, for tests. Nothing is persisted.
    pub async fn open_in_memory() -> Result<TursoStore> {
        Self::build(":memory:", None).await
    }

    /// Open a store, recovering from a corrupt database file by setting it
    /// aside and starting fresh. Files on disk are the source of truth, so the
    /// index is always rebuildable; this is the `reindex --wipe` recovery path
    /// when the database will not open or fails a sanity check.
    ///
    /// Nothing here deletes. A database that will not open is also the state in
    /// which nothing can ask it what it holds, and what it holds may be the only
    /// copy of a virtual domain's engrams - so the file and its sidecars are
    /// renamed to timestamped siblings (`index.db.unreadable-<instant>`, and the
    /// same name plus `-wal` / `-shm`) and a fresh database is opened in their
    /// place. A recovery attempt, or an external sqlite tool, then has a file to
    /// work with rather than free space, and [`TursoStore::set_aside_database`]
    /// names it so a caller can say where it went. A rename that fails is
    /// returned as the error it is and never falls back to a delete.
    ///
    /// Two failures must not be treated as damage (see `must_not_be_set_aside`).
    /// A file another process holds: `reindex --wipe` is daemonless by
    /// construction, so it meets a running daemon's index as an open that
    /// fails, and moving the files aside then would take a healthy index out
    /// from under a process still serving it, which is the opposite of
    /// recovery. And a schema a newer Crystalline already raised past what
    /// this binary knows ([`IndexError::SchemaTooNew`]): the file is not
    /// broken, this binary is merely behind, and setting it aside would
    /// discard a virtual domain's only copy of its engrams over nothing worse
    /// than needing an upgrade. Both errors are returned untouched, and the
    /// caller turns them into the usual sentence naming the holder or the
    /// remedy.
    pub async fn open_resilient(path: &Path) -> Result<TursoStore> {
        // Why the file would not open, for the line that says it was set
        // aside: an operator must be able to tell damage from anything else.
        let cause = match TursoStore::open(path).await {
            Ok(store) => match store.store_info().await {
                Ok(_) => return Ok(store),
                Err(e) if must_not_be_set_aside(&e) => return Err(e),
                Err(e) => e,
            },
            Err(e) if must_not_be_set_aside(&e) => return Err(e),
            Err(e) => e,
        };
        // Subsecond precision, so a second attempt inside the same second
        // cannot land on a name that is already taken - and if one somehow
        // does, the open fails rather than renaming over the earlier copy.
        let stamp = time::now().compact_millis_z();
        let mut aside_base = path.as_os_str().to_os_string();
        aside_base.push(format!(".unreadable-{stamp}"));
        let aside_base = PathBuf::from(aside_base);
        let mut set_aside = None;
        for suffix in ["", "-wal", "-shm"] {
            let from = with_suffix(path, suffix);
            if !from.exists() {
                continue;
            }
            let to = with_suffix(&aside_base, suffix);
            if to.exists() {
                return Err(IndexError::Io {
                    path: to.display().to_string(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "a database was already set aside under this name",
                    ),
                });
            }
            std::fs::rename(&from, &to).map_err(|source| IndexError::Io {
                path: from.display().to_string(),
                source,
            })?;
            if suffix.is_empty() {
                set_aside = Some(to);
            }
        }
        if let Some(aside) = &set_aside {
            tracing::warn!(
                set_aside = %aside.display(),
                error = %cause,
                "the index would not open; it was set aside and a fresh one opened in its place"
            );
        }
        let mut store = TursoStore::open(path).await?;
        store.set_aside = set_aside;
        Ok(store)
    }

    async fn build(open_path: &str, db_path: Option<String>) -> Result<TursoStore> {
        let db = Builder::new_local(open_path)
            .build()
            .await
            .map_err(IndexError::from)?;
        let conn = db.connect().map_err(IndexError::from)?;

        // PRAGMA probe against turso 0.7.0, verified two ways: reading
        // turso_core's translate/pragma.rs (the PRAGMA setter dispatch) and a
        // throwaway runtime test exercising each PRAGMA against a real
        // connection. Findings:
        // - busy_timeout: honored. `PRAGMA busy_timeout=5000` round-trips
        //   through `PRAGMA busy_timeout` and drives a real retrying busy
        //   handler (`Connection::set_busy_timeout`). Set below.
        // - wal_checkpoint(TRUNCATE): honored. In the probe it shrank a
        //   populated WAL file from over 1 MiB to 0 bytes. Used in `wipe()`
        //   and by every sync and reindex (see
        //   `Store::checkpoint_wal`), covering the same need the downstream
        //   Docker image build met by shelling out to `sqlite3`.
        // - synchronous: honored (round-tripped OFF and FULL in the probe)
        //   but deliberately left at whatever `migrations::apply` and turso's
        //   own default leave it at - not changed here, per plan.
        // - wal_autocheckpoint: NOT honored. `turso_parser`'s `PragmaName`
        //   enum has no `WalAutocheckpoint` variant, and turso_core's
        //   `translate_pragma` silently ignores any unrecognized PRAGMA name
        //   (SQLite's documented behavior for unknown pragmas): setting it
        //   neither errors nor takes effect. The probe confirmed this -
        //   `PRAGMA wal_autocheckpoint = 1000` returned `Ok`, but a
        //   subsequent `PRAGMA wal_autocheckpoint` query returned no rows.
        //   Not set here, and not needed: a source read of vendored
        //   turso_core 0.7.0 (storage/wal.rs, storage/pager.rs) confirms the
        //   engine passive-checkpoints on every commit once un-backfilled
        //   frames pass a hardcoded threshold of 1000, and separately
        //   restarts the WAL file from the start once fully backfilled, both
        //   default-on for the plain local-database path this store uses. So
        //   the WAL never grows unbounded on its own; it is bounded near
        //   whatever burst set its high-water mark. What the engine does not
        //   do is zero the file: passive checkpoints backfill without
        //   truncating, and its own last-connection shutdown truncate never
        //   fires here because these bindings' `Connection` has no
        //   Drop-close and this store never calls `close()`. wal_checkpoint
        //   (TRUNCATE) above is reclamation of that high-water mark, not a
        //   substitute for growth control the engine already provides.
        // - Re-read at turso 0.8.0: PRAGMA names are now matched
        //   case-insensitively, and `wal_autocheckpoint` is still not a
        //   recognised PRAGMA, so the two findings above stand unchanged.
        conn.execute("PRAGMA busy_timeout = 5000", ()).await?;

        let schema_version = migrations::apply(&conn).await?;
        let fts_native = probe_fts(&conn).await;
        Ok(TursoStore {
            _db: db,
            conn: Conn::new(conn),
            db_path,
            schema_version,
            fts_native,
            tag_cache: Mutex::new(HashMap::new()),
            coverage: Arc::new(CoverageCache::default()),
            reader_generation: None,
            readers: None,
            _counted: None,
            set_aside: None,
        })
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
        let rows = query_all(&self.conn, chunk_sql(table).coverage_all, vec![]).await?;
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
        let mut groups = Vec::new();
        for id in ids {
            let rows = query_all(
                &self.conn,
                chunk_sql(table).coverage_domain,
                vec![Value::Integer(id)],
            )
            .await?;
            groups.extend(rows.iter().map(coverage_group));
        }
        Ok(EmbeddingCoverage::from_groups(groups))
    }

    /// Intern a tag name, returning its id, using the in-process cache. Tag
    /// identity is case-folded: the interned row and every cache key are the
    /// lowercase form, so `Foo` and `foo` collapse onto one id. Files keep their
    /// verbatim tag text; only the derived index folds.
    async fn tag_id(&self, name: &str) -> Result<i64> {
        let folded = name.to_lowercase();
        if let Some(id) = self.tag_cache.lock().unwrap().get(&folded).copied() {
            return Ok(id);
        }
        // ON CONFLICT DO UPDATE (a no-op self-set) so RETURNING yields the id on
        // both insert and conflict. RETURNING must run through the query path.
        let row = query_first(
            &self.conn,
            "INSERT INTO tag(name) VALUES(?1) ON CONFLICT(name) DO UPDATE SET name=excluded.name RETURNING id",
            vec![Value::Text(folded.clone())],
        )
        .await?
        .ok_or_else(|| IndexError::db("tag upsert returned no id"))?;
        let id = cell_i64(&row, 0).ok_or_else(|| IndexError::db("tag id not an integer"))?;
        self.tag_cache.lock().unwrap().insert(folded, id);
        Ok(id)
    }

    /// Return the `EXPLAIN QUERY PLAN` detail lines for a query. Diagnostic; used
    /// by the temporal-index test to assert the current filter is an index seek.
    pub async fn explain_query_plan(&self, sql: &str) -> Result<Vec<String>> {
        let rows = query_all(&self.conn, &format!("EXPLAIN QUERY PLAN {sql}"), vec![]).await?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 3)).collect())
    }

    /// Drop one index by name. Test scaffolding for the plan registry's
    /// red-first leg (`tests/it/plans.rs`), which proves the guard has teeth by
    /// taking an index away and watching the plan turn into a scan. Nothing
    /// ships calling this: the schema is the migrations' business.
    #[doc(hidden)]
    pub async fn drop_index(&self, name: &str) -> Result<()> {
        self.conn.execute(&format!("DROP INDEX {name}"), ()).await?;
        Ok(())
    }

    /// Run `PRAGMA wal_checkpoint(TRUNCATE)`, shrinking the on-disk WAL file
    /// back to (ideally) zero bytes. Confirmed to work by the runtime probe
    /// documented on `build()`. The pragma returns one row (`busy`, `log`,
    /// `checkpointed`) so it goes through the query path, not `execute`.
    ///
    /// Since turso 0.8.0 (#8032) this fails with Busy, "cannot checkpoint while
    /// another statement is active", when any other statement on the same
    /// connection is mid-flight; 0.7.2 ran it anyway. Every read helper drains
    /// its rows before returning, so a live `Rows` here is a bug in a caller.
    /// `a_checkpoint_after_every_read_helper_is_never_busy` pins that.
    async fn truncate_wal(&self) -> Result<()> {
        query_all(&self.conn, "PRAGMA wal_checkpoint(TRUNCATE)", vec![]).await?;
        Ok(())
    }

    /// Whether the resolve pass over `table` would bind a row of `domain`
    /// ([`crate::store::resolve_pending_probe_sql`]): a read first, so a pass
    /// with nothing to bind opens no ephemeral table and creates no temporary
    /// directory.
    async fn resolve_pending_due(&self, table: &str, domain: DomainId) -> Result<bool> {
        Ok(query_first(
            &self.conn,
            &crate::store::resolve_pending_probe_sql(table, "?1", REFERENCE_BASE_SCREEN),
            vec![Value::Integer(domain.0)],
        )
        .await?
        .is_some())
    }

    /// The compare of a compare-and-swap on the base row at `path`, as a
    /// guarded write: the same statement the Postgres twin needs to be safe
    /// against a second writer, a no-op UPDATE that only matches the row while
    /// it still carries the expected sha. `Ok(true)` when it matched (the row
    /// is the caller's to rewrite), `Ok(false)` when there is no row at all,
    /// and [`IndexError::StaleEdit`] when there is one that moved on.
    async fn guarded_compare(&self, domain: DomainId, path: &str, expected: &str) -> Result<bool> {
        let matched = self
            .conn
            .execute(
                "UPDATE engram SET sha256=sha256 \
                 WHERE domain_id=?1 AND path=?2 AND actor = '' AND sha256=?3",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(path.to_string()),
                    Value::Text(expected.to_string()),
                ],
            )
            .await?;
        if matched > 0 {
            return Ok(true);
        }
        let stored = query_first(
            &self.conn,
            "SELECT sha256 FROM engram WHERE domain_id=?1 AND path=?2 AND actor = ''",
            vec![Value::Integer(domain.0), Value::Text(path.to_string())],
        )
        .await?
        .and_then(|r| cell_text(&r, 0));
        crate::store::compare_outcome(stored, expected)
    }

    /// Write one row of the `engram` table, in one actor's dimension.
    ///
    /// The single writer behind both [`Store::upsert_engram`] (which passes the
    /// empty actor, the base row) and [`Store::upsert_overlay`] (which passes
    /// an actor key). Keeping them one body is what makes a draft a full engram
    /// row rather than a second shape: the same children, the same tags, the
    /// same id-stable upsert, and no read downstream has to know which of the
    /// two wrote it.
    ///
    /// Everything this statement touches is scoped to `actor`, including the
    /// duplicate-permalink probe: two actors may each hold `a` at their own
    /// path, and only a clash inside one actor's own dimension is a conflict.
    async fn upsert_row(
        &self,
        domain: DomainId,
        actor: &str,
        record: &EngramRecord,
    ) -> Result<EngramId> {
        // One probe for both the existing-by-path row (insert vs update) and a
        // duplicate-permalink owned by a different path. Pre-checking the
        // duplicate means no failing statement aborts the batch transaction.
        let probe = query_all(
            &self.conn,
            UPSERT_PROBE_SQL,
            vec![
                Value::Integer(domain.0),
                Value::Text(record.path.clone()),
                Value::Text(record.permalink.clone()),
                Value::Text(actor.to_string()),
            ],
        )
        .await?;
        let mut existing_id: Option<i64> = None;
        for r in &probe {
            let row_path = cell_text(r, 1).unwrap_or_default();
            if row_path == record.path {
                existing_id = cell_i64(r, 0);
            } else {
                // The permalink is owned by a different path.
                return Err(IndexError::Constraint(format!(
                    "permalink '{}' already used by '{}'",
                    record.permalink, row_path
                )));
            }
        }

        let params = vec![
            Value::Integer(domain.0),
            Value::Text(record.path.clone()),
            Value::Text(record.permalink.clone()),
            Value::Text(record.title.clone()),
            Value::Text(record.engram_type.clone()),
            Value::Text(record.status.clone()),
            opt_text(&record.recorded_at),
            opt_text(&record.valid_from),
            opt_text(&record.valid_to),
            opt_text(&record.timestamp),
            opt_text(&record.description),
            Value::Text(record.metadata.to_string()),
            Value::Integer(record.stamp.mtime),
            Value::Integer(record.stamp.size as i64),
            Value::Text(record.stamp.sha256.clone()),
            Value::Text(actor.to_string()),
            Value::Integer(record.tombstone as i64),
        ];
        self.conn
            .execute(
                "INSERT INTO engram(domain_id, path, permalink, title, engram_type, status, \
                 recorded_at, valid_from, valid_to, timestamp, description, metadata, \
                 mtime, size, sha256, actor, tombstone) \
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17) \
                 ON CONFLICT(domain_id, path, actor) DO UPDATE SET \
                 permalink=excluded.permalink, title=excluded.title, engram_type=excluded.engram_type, \
                 status=excluded.status, recorded_at=excluded.recorded_at, valid_from=excluded.valid_from, \
                 valid_to=excluded.valid_to, timestamp=excluded.timestamp, description=excluded.description, \
                 metadata=excluded.metadata, mtime=excluded.mtime, \
                 size=excluded.size, sha256=excluded.sha256, tombstone=excluded.tombstone",
                params,
            )
            .await?;

        // A new row's id is the last insert; an updated row keeps its id. Only
        // an update needs its stale child rows cleared first.
        let engram_id = match existing_id {
            Some(id) => {
                self.delete_children(id).await?;
                id
            }
            None => self.conn.last_insert_rowid(),
        };

        // A base row whose title holds a `#`: references that name it whole
        // and were bound through their split target before it existed are
        // unbound, so the resolve pass after this write binds them here.
        if actor.is_empty() && record.title.contains('#') {
            for table in ["relation", "link"] {
                self.conn
                    .execute(
                        &crate::store::unbind_shadowed_by_title_sql(table, "?1", "?2"),
                        vec![Value::Integer(domain.0), Value::Text(record.title.clone())],
                    )
                    .await?;
            }
        }

        // The body, in the same write: its own row keyed by the engram's id, so
        // every seek into `engram` reads about a kilobyte instead of dragging a
        // multi-megabyte payload through the row cache.
        self.conn
            .execute(
                "INSERT INTO engram_content(engram_id, content) VALUES(?1, ?2) \
                 ON CONFLICT(engram_id) DO UPDATE SET content=excluded.content",
                vec![
                    Value::Integer(engram_id),
                    Value::Text(record.content.clone()),
                ],
            )
            .await?;

        // Observations: insert in chunks and read each new row's id back joined
        // on its source line (unique within one engram), so observation tags map
        // to the right observation without relying on RETURNING row order.
        let mut obs_id_by_line: HashMap<i64, i64> = HashMap::new();
        for batch in record.observations.chunks(INSERT_CHUNK) {
            let mut params: Vec<Value> = Vec::with_capacity(batch.len() * 5);
            for obs in batch {
                params.push(Value::Integer(engram_id));
                params.push(Value::Integer(obs.line as i64));
                params.push(Value::Text(obs.category.clone()));
                params.push(Value::Text(obs.content.clone()));
                params.push(opt_text(&obs.context));
            }
            let rows = query_all(&self.conn, &observation_insert_sql(batch.len()), params).await?;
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
                let tid = self.tag_id(tag).await?;
                obs_tag_pairs.push((oid, tid));
            }
        }
        for batch in obs_tag_pairs.chunks(INSERT_CHUNK) {
            let mut params: Vec<Value> = Vec::with_capacity(batch.len() * 2);
            for (oid, tid) in batch {
                params.push(Value::Integer(*oid));
                params.push(Value::Integer(*tid));
            }
            let sql = format!(
                "INSERT OR IGNORE INTO observation_tag(observation_id, tag_id) VALUES {}",
                value_rows(2, batch.len(), None)
            );
            self.conn.execute(&sql, params).await?;
        }

        for batch in record.relations.chunks(INSERT_CHUNK) {
            let mut params: Vec<Value> = Vec::with_capacity(batch.len() * 9);
            for rel in batch {
                params.push(Value::Integer(engram_id));
                params.push(Value::Integer(domain.0));
                params.push(Value::Integer(rel.line as i64));
                params.push(Value::Text(rel.rel_type.clone()));
                params.push(Value::Text(rel.to_target.clone()));
                params.push(opt_text(&rel.to_domain));
                params.push(Value::Text(rel.to_raw.clone()));
                params.push(opt_text(&rel.to_alias));
                params.push(opt_text(&rel.to_whole));
            }
            let sql = format!(
                "INSERT INTO relation(engram_id, domain_id, line, rel_type, to_target, to_domain, to_raw, to_alias, to_whole, to_id) VALUES {}",
                value_rows(9, batch.len(), Some("NULL"))
            );
            self.conn.execute(&sql, params).await?;
        }

        for batch in record.links.chunks(INSERT_CHUNK) {
            let mut params: Vec<Value> = Vec::with_capacity(batch.len() * 8);
            for link in batch {
                params.push(Value::Integer(engram_id));
                params.push(Value::Integer(domain.0));
                params.push(Value::Integer(link.line as i64));
                params.push(Value::Text(link.to_target.clone()));
                params.push(opt_text(&link.to_domain));
                params.push(Value::Text(link.to_raw.clone()));
                params.push(opt_text(&link.to_alias));
                params.push(opt_text(&link.to_whole));
            }
            let sql = format!(
                "INSERT INTO link(engram_id, domain_id, line, to_target, to_domain, to_raw, to_alias, to_whole, to_id) VALUES {}",
                value_rows(8, batch.len(), Some("NULL"))
            );
            self.conn.execute(&sql, params).await?;
        }

        // Engram tags: intern each tag, then insert the pairs in multi-row
        // statements.
        let mut tag_ids: Vec<i64> = Vec::with_capacity(record.tags.len());
        for tag in &record.tags {
            tag_ids.push(self.tag_id(tag).await?);
        }
        for batch in tag_ids.chunks(INSERT_CHUNK) {
            let mut params: Vec<Value> = Vec::with_capacity(batch.len() * 2);
            for tid in batch {
                params.push(Value::Integer(engram_id));
                params.push(Value::Integer(*tid));
            }
            let sql = format!(
                "INSERT OR IGNORE INTO engram_tag(engram_id, tag_id) VALUES {}",
                value_rows(2, batch.len(), None)
            );
            self.conn.execute(&sql, params).await?;
        }

        // Frontmatter values, exactly where the tag rows are written: one row
        // per list element and per scalar of every non-promoted key, so
        // `$contains` seeks instead of reading every row's `metadata`.
        insert_meta_values(&self.conn, engram_id, &record.metadata).await?;

        Ok(EngramId(engram_id))
    }

    /// Delete the child rows recreated on every upsert. Chunk rows are NOT
    /// cleared here: an upsert preserves them so [`Store::replace_chunks`] can
    /// carry over embeddings whose fingerprint is unchanged. Deleting an engram
    /// clears its chunks explicitly in [`Store::delete_engram`].
    async fn delete_children(&self, engram_id: i64) -> Result<()> {
        let eid = vec![Value::Integer(engram_id)];
        // The observation tags first, while their observations still name
        // them; none at all for an engram without observations.
        let observations = query_all(&self.conn, OBSERVATION_IDS_SQL, eid.clone()).await?;
        for row in &observations {
            if let Some(observation) = cell_i64(row, 0) {
                self.conn
                    .execute(
                        DELETE_OBSERVATION_TAGS_SQL,
                        vec![Value::Integer(observation)],
                    )
                    .await?;
            }
        }
        for sql in CHILD_ROWS_DELETE_SQL {
            self.conn.execute(sql, eid.clone()).await?;
        }
        Ok(())
    }
}

// --- query helpers -----------------------------------------------------------

async fn query_all(conn: &Conn, sql: &str, params: Vec<Value>) -> Result<Vec<Row>> {
    Ok(conn.query_all(sql, params).await?)
}

/// The first row of a query. The query is still drained to the end, so the
/// statement runs to completion and does not roll back on drop, and every row
/// is held until then: this is for queries that return one row.
async fn query_first(conn: &Conn, sql: &str, params: Vec<Value>) -> Result<Option<Row>> {
    Ok(conn.query_all(sql, params).await?.into_iter().next())
}

async fn scalar_i64(conn: &Conn, sql: &str, params: Vec<Value>) -> Result<i64> {
    Ok(query_first(conn, sql, params)
        .await?
        .and_then(|r| cell_i64(&r, 0))
        .unwrap_or(0))
}

fn cited_engram_from_row(r: &Row) -> CitedEngram {
    CitedEngram {
        permalink: cell_text(r, 0).unwrap_or_default(),
        title: cell_text(r, 1).unwrap_or_default(),
        status: cell_text(r, 2).unwrap_or_default(),
        sha256: cell_text(r, 3).unwrap_or_default(),
        mtime: cell_i64(r, 4).unwrap_or(0),
    }
}

fn descriptor_from_row(r: &Row) -> EngramDescriptor {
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

/// Decode one attachment row: path, sha256, mime, size, modified. The column
/// layout is identical across both backends.
fn attachment_from_row(r: &Row) -> AttachmentRow {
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
/// One row of [`DERIVED_ROWS_SQL`]'s first statement: the id and the record
/// without its child rows.
fn derived_record(r: &Row) -> (i64, EngramRecord) {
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
fn derived_child(rows: &mut DerivedRows, n: usize, r: &Row) {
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
fn reflection_chunk_from_row(r: &Row) -> NewReflectionChunk {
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
     embedding IS NOT NULL FROM reflection_chunk WHERE domain_id=?1 AND path=?2 ORDER BY seq";

/// The stored chunks of one engram, by `seq`, and whether each has a vector.
const ENGRAM_CHUNKS_SQL: &str = "SELECT seq, text, text_hash, embedding IS NOT NULL \
     FROM chunk WHERE engram_id=?1 ORDER BY seq";

fn reflection_from_row(r: &Row) -> ReflectionRow {
    ReflectionRow {
        path: cell_text(r, 0).unwrap_or_default(),
        title: cell_text(r, 1).unwrap_or_default(),
        content: cell_text(r, 2).unwrap_or_default(),
        sha256: cell_text(r, 3).unwrap_or_default(),
        size: cell_i64(r, 4).unwrap_or(0).max(0) as u64,
        modified: cell_text(r, 5).unwrap_or_default(),
    }
}

/// The statements of one asset table. Picked by `match`, never built with
/// `format!`, so each statement stays a literal a grep reads. The query-plan
/// guard (`tests/it/plans.rs`) does not register them: each one seeks the
/// table's unique `(domain_id, path)` index.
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
             VALUES(?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(domain_id, path) DO UPDATE SET \
                 sha256=excluded.sha256, mime=excluded.mime, \
                 size=excluded.size, modified=excluded.modified",
    delete_blobs: Some(
        "DELETE FROM attachment_blob WHERE attachment_id IN \
         (SELECT id FROM attachment WHERE domain_id=?1 AND path=?2)",
    ),
    delete: "DELETE FROM attachment WHERE domain_id=?1 AND path=?2",
    get: "SELECT path, sha256, mime, size, modified FROM attachment \
          WHERE domain_id=?1 AND path=?2",
    // TEXT sorts byte-wise here, the order the Postgres twin pins itself to
    // with an explicit `COLLATE "C"`.
    list: "SELECT path, sha256, mime, size, modified FROM attachment \
           WHERE domain_id=?1 ORDER BY path",
};

const REFLECTION_ASSET_SQL: AssetSql = AssetSql {
    upsert: "INSERT INTO reflection_asset(domain_id, path, sha256, mime, size, modified) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(domain_id, path) DO UPDATE SET \
                 sha256=excluded.sha256, mime=excluded.mime, \
                 size=excluded.size, modified=excluded.modified",
    // No blob table: a Reflection's bytes are always files.
    delete_blobs: None,
    delete: "DELETE FROM reflection_asset WHERE domain_id=?1 AND path=?2",
    get: "SELECT path, sha256, mime, size, modified FROM reflection_asset \
          WHERE domain_id=?1 AND path=?2",
    list: "SELECT path, sha256, mime, size, modified FROM reflection_asset \
           WHERE domain_id=?1 ORDER BY path",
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
    /// `SELECT id, <owner>, seq, text, text_hash FROM <table> WHERE (embedding IS NULL OR model IS NULL OR model != ?1)`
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
fn coverage_group(r: &Row) -> CoverageGroup {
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
              WHERE (embedding IS NULL OR model IS NULL OR model != ?1)",
    // -- actor: all - a draft's chunks reach the same embedding backlog a base
    // row's do, which is what makes an overlay entry a full engram row rather
    // than a second shape.
    needing_scope_head: " AND engram_id IN (SELECT id FROM engram WHERE domain_id IN (",
    needing_scope_tail: "))",
    owner_col: "engram_id",
    store: "UPDATE chunk SET embedding=?1, dims=?2, model=?3 WHERE id=?4",
    prune: "UPDATE chunk SET embedding=NULL, dims=NULL, model=NULL \
            WHERE embedding IS NOT NULL AND (model IS NULL OR model <> ?1)",
    coverage_all: ENGRAM_COVERAGE_ALL_SQL,
    coverage_domain: ENGRAM_COVERAGE_SQL,
};

fn chunk_sql(table: ChunkTable) -> &'static ChunkSql {
    match table {
        ChunkTable::Engram => &CHUNK_SQL,
        ChunkTable::Reflection => &REFLECTION_CHUNK_SQL,
    }
}

/// The Reflection's chunk table. A reflection has no actor, so nothing here
/// names one, and nothing here reads the `engram` table. A chunk has no owning
/// row id (R51), so the backlog projects and orders by the chunk's own `id`.
const REFLECTION_CHUNK_SQL: ChunkSql = ChunkSql {
    needing: "SELECT id, id, seq, text, text_hash FROM reflection_chunk \
              WHERE (embedding IS NULL OR model IS NULL OR model != ?1)",
    needing_scope_head: " AND domain_id IN (",
    needing_scope_tail: ")",
    owner_col: "id",
    store: "UPDATE reflection_chunk SET embedding=?1, dims=?2, model=?3 WHERE id=?4",
    prune: "UPDATE reflection_chunk SET embedding=NULL, dims=NULL, model=NULL \
            WHERE embedding IS NOT NULL AND (model IS NULL OR model <> ?1)",
    coverage_all: REFLECTION_COVERAGE_ALL_SQL,
    coverage_domain: REFLECTION_COVERAGE_SQL,
};

/// The primary key of one attachment, or a [`IndexError::Constraint`] when the
/// path has no row. Writing a blob without a metadata row would leave bytes
/// nothing can serve, so the missing row is refused rather than created blank.
async fn attachment_id(conn: &Conn, domain: DomainId, path: &str) -> Result<i64> {
    query_first(
        conn,
        "SELECT id FROM attachment WHERE domain_id=?1 AND path=?2",
        vec![Value::Integer(domain.0), Value::Text(path.to_string())],
    )
    .await?
    .and_then(|r| cell_i64(&r, 0))
    .ok_or_else(|| IndexError::Constraint(format!("no attachment row at `{path}`")))
}

/// Whether one reference row resolves, read in one actor's view, as one SQL
/// expression per reference table. `None` when nobody is named, which is what
/// keeps every statement below byte for byte the one that was there.
///
/// Two readings in one `CASE`, and they are the two halves of the spec's
/// read-time shadowing. A BOUND reference resolves when this reader still
/// holds something at the target's address - their own draft over it, or the
/// base row where they hold nothing - and does not when they have deleted that
/// path. An UNBOUND one resolves when one of their own live drafts answers the
/// text, which is how a dangling team link is answered by the page only its
/// reader has written. The stored `to_id` is never touched by either.
fn view_verdicts(
    actor: Option<&str>,
    params: &mut Vec<Value>,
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
/// table. The wrapping `CASE` is what keeps the column an integer in both
/// dialects, where a bare `EXISTS` would be a boolean in one of them.
fn actor_verdicts(actor: Option<&str>, params: &mut Vec<Value>, n: &mut usize) -> (String, String) {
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
    params: &mut Vec<Value>,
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
fn outbound_ref_from_row(r: &Row) -> OutboundRef {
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

/// Decode one row of the unresolved-reference query. Column 6 is the source
/// path, selected only to order by, so it is not read back; column 7 is the
/// bracket text as written, which the repair scores against, and column 9 the
/// whole target text with its `#heading`, which a quote rebuilds it from.
fn unresolved_ref_from_row(r: &Row) -> UnresolvedRef {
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
fn like_escape(s: &str) -> String {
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
/// in SQL: `lower(e.path) LIKE lower(?n) ESCAPE '\'`, negated for a depth cut.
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
///    only the column. That loses rows on a C or POSIX collated Postgres:
///    `lower()` there follows the argument's collation and returns `Ünter/a.md`
///    unchanged, while Rust's `to_lowercase()` has already folded the pattern to
///    `ünter/`, so a row that matches today stops matching. Measured on a
///    `--lc-collate=C` database, not assumed.
/// 3. **That `q` filter's own instance of the Rust-side shape is a known
///    follow-up, not the house convention.** Do not harmonize these sites toward
///    it; harmonize it toward these.
///
/// The fold is ASCII-exact and Unicode-approximate: Turso's `lower()` is
/// `to_ascii_lowercase` while Postgres follows the database collation, so
/// `Notes/` and `notes/` fold alike on both backends while a non-ASCII case pair
/// may fold on one and not the other. Being ASCII-only, this side can only ever
/// widen the match set and always preserves length; the Postgres twin of this
/// helper carries the collation caveats that do not apply here.
fn path_prefix_like(n: usize, negated: bool) -> String {
    let not = if negated { " NOT" } else { "" };
    format!("lower(e.path){not} LIKE lower(?{n}) ESCAPE '\\'")
}

/// The `path, permalink, content, sha256, actor, tombstone, id` projection as a
/// [`StoredEngram`], in that column order. The body is the third column
/// wherever it is read from, which since v15 is `engram_content`.
fn stored_engram_from_row(row: &Row) -> StoredEngram {
    StoredEngram {
        path: cell_text(row, 0).unwrap_or_default(),
        permalink: cell_text(row, 1).unwrap_or_default(),
        content: cell_text(row, 2).unwrap_or_default(),
        sha256: cell_text(row, 3).unwrap_or_default(),
        actor: cell_text(row, 4).unwrap_or_default(),
        tombstone: cell_i64(row, 5).unwrap_or(0) != 0,
        id: EngramId(cell_i64(row, 6).unwrap_or_default()),
    }
}

fn cell_text(row: &Row, idx: usize) -> Option<String> {
    match row.get_value(idx) {
        Ok(Value::Text(s)) => Some(s),
        _ => None,
    }
}

/// The read of a domain's host lock row, in [`domain_host_of`]'s column
/// order.
const DOMAIN_HOST_SQL: &str = "SELECT holder_instance_id, COALESCE(NULLIF(holder_label,''), holder_instance_id), heartbeat_at, acquired_at FROM domain_lock WHERE domain_id=?1";

/// A [`DomainHost`] from a row read by [`DOMAIN_HOST_SQL`]'s columns.
fn domain_host_of(r: &Row) -> DomainHost {
    DomainHost {
        instance_id: cell_text(r, 0).unwrap_or_default(),
        label: cell_text(r, 1).unwrap_or_default(),
        heartbeat_at: cell_text(r, 2).unwrap_or_default(),
        token: cell_text(r, 3).unwrap_or_default(),
    }
}

/// The columns [`reconcile_of`] reads, in its order.
const RECONCILE_SELECT: &str = "SELECT path, last_reconciled, outcome, pact_hash, version \
     FROM reflection_reconcile";

/// A [`RECONCILE_SELECT`] row.
fn reconcile_of(row: &Row) -> Option<ReflectionReconcile> {
    Some(ReflectionReconcile {
        path: cell_text(row, 0)?,
        last_reconciled: cell_text(row, 1)?,
        outcome: cell_text(row, 2)?,
        pact_hash: cell_text(row, 3)?,
        version: cell_text(row, 4)?,
    })
}

/// The read of one automation lease row, in [`automation_lease_of`]'s column
/// order.
const AUTOMATION_LEASE_SQL: &str = "SELECT instance_id, account, runner, token, taken_at, renewed_at, unshared_at_start, due_at_start, pr_url, written FROM automation_lease WHERE domain_id=?1 AND loop_kind=?2";

/// An [`AutomationLease`] from a row read by [`AUTOMATION_LEASE_SQL`]'s
/// columns.
fn automation_lease_of(r: &Row) -> Result<AutomationLease> {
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
fn automation_run_of(r: &Row) -> Result<AutomationRun> {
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

fn cell_i64(row: &Row, idx: usize) -> Option<i64> {
    match row.get_value(idx) {
        Ok(Value::Integer(i)) => Some(i),
        _ => None,
    }
}

fn cell_real(row: &Row, idx: usize) -> Option<f64> {
    match row.get_value(idx) {
        Ok(Value::Real(f)) => Some(f),
        Ok(Value::Integer(i)) => Some(i as f64),
        _ => None,
    }
}

fn cell_blob(row: &Row, idx: usize) -> Option<Vec<u8>> {
    match row.get_value(idx) {
        Ok(Value::Blob(b)) => Some(b),
        _ => None,
    }
}

/// The inverse of the little-endian f32 packing `store_embeddings` writes (and
/// of `search::pack_vector`, which packs a query the same way). Turso scores
/// vectors in SQL through `vector_distance_cos`, so this is the only place a
/// stored embedding is read back into Rust.
///
/// A blob whose length is not a whole number of floats cannot come from that
/// packing, so it is not one of ours and decodes to nothing at all rather than
/// to its leading whole floats. Dropping just the trailing bytes would not be
/// safe to hand back: `4 * dims + r` bytes with `0 < r < 4` yields exactly
/// `dims` floats, which passes the caller's width check and returns a row built
/// from a blob that is demonstrably not the vector that was written. An empty
/// vector can never match a positive `dims`, so the caller skips and warns.
fn unpack_vector(bytes: &[u8]) -> Vec<f32> {
    crate::store::unpack_f32_le(bytes)
}

fn opt_text(o: &Option<String>) -> Value {
    match o {
        Some(s) => Value::Text(s.clone()),
        None => Value::Null,
    }
}

/// The maximum number of value tuples in one multi-row INSERT. Chunking keeps the
/// bind-parameter count under SQLite's 999-parameter ceiling for every child
/// table (the widest is relation at 9 params per row; `reflection_chunk` binds
/// 11 and has its own size below).
const INSERT_CHUNK: usize = 100;

/// [`INSERT_CHUNK`] for `reflection_chunk`, whose rows bind 11 parameters
/// each: 90 rows stay under the same 999-parameter ceiling.
const REFLECTION_INSERT_CHUNK: usize = 90;

/// Build the parenthesized value tuples for a multi-row INSERT: `count` tuples of
/// `width` sequential `?n` placeholders each, plus an optional fixed trailing
/// column (a literal `NULL` `to_id` for relations and links). `count` must be
/// non-zero; an empty VALUES list is not valid SQL, so callers iterate chunks of
/// a possibly-empty slice and skip the statement entirely when there is nothing.
fn value_rows(width: usize, count: usize, trailing: Option<&str>) -> String {
    let mut n = 1;
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let mut cells = Vec::with_capacity(width + usize::from(trailing.is_some()));
        for _ in 0..width {
            cells.push(format!("?{n}"));
            n += 1;
        }
        if let Some(t) = trailing {
            cells.push(t.to_string());
        }
        rows.push(format!("({})", cells.join(",")));
    }
    rows.join(",")
}

/// How many engrams one page of the `engram_meta_value` backfill reads, so
/// the migration's memory stays bounded on a large index.
const BACKFILL_PAGE: i64 = 1000;

/// Write one engram's `engram_meta_value` rows from its `metadata`, in the
/// caller's transaction (see [`crate::store::meta_value_rows`]). The caller
/// has cleared the old rows: [`TursoStore::delete_children`] on an update.
async fn insert_meta_values(
    conn: &Conn,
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
/// of engrams' rows per statement, [`INSERT_CHUNK`] rows at a time (three
/// binds a row, under the 999-parameter ceiling).
async fn insert_meta_rows(conn: &impl conn::Execute, rows: &[(i64, String, String)]) -> Result<()> {
    for batch in rows.chunks(INSERT_CHUNK) {
        let mut params: Vec<Value> = Vec::with_capacity(batch.len() * 3);
        for (engram_id, key, value) in batch {
            params.push(Value::Integer(*engram_id));
            params.push(Value::Text(key.clone()));
            params.push(Value::Text(value.clone()));
        }
        let sql = format!(
            "INSERT OR IGNORE INTO engram_meta_value(engram_id, key, value) VALUES {}",
            value_rows(3, batch.len(), None)
        );
        conn.execute(&sql, params).await?;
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

/// The base screen of every statement that resolves a base reference
/// ([`crate::store::reference_match`]).
#[doc(hidden)]
pub const REFERENCE_BASE_SCREEN: &str = "e.actor = ''";

/// This store's spelling of the shared resolve-pass statement: turso binds the
/// domain id as `?1`. The statement itself lives in [`crate::store`], one copy
/// for both backends.
fn resolve_pending_sql(table: &str) -> String {
    crate::store::resolve_pending_sql(table, "?1", REFERENCE_BASE_SCREEN)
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
pub const HOST_MOVE_SQL: &str = "SELECT host_move FROM domain WHERE id=?1";

/// What [`ReadStore::domain_stats`] reads: every domain with its counts.
#[doc(hidden)]
pub const DOMAIN_STATS_SQL: &str = "SELECT d.id, d.name, d.path, d.kind, d.last_sync, \
     (SELECT count(*) FROM engram e WHERE e.domain_id=d.id AND e.actor = ''), \
     (SELECT count(*) FROM observation o JOIN engram e ON e.id=o.engram_id \
      WHERE e.domain_id=d.id AND e.actor = ''), \
     (SELECT count(*) FROM relation r JOIN engram e ON e.id=r.engram_id \
      WHERE r.domain_id=d.id AND e.actor = ''), \
     (SELECT count(*) FROM relation r JOIN engram e ON e.id=r.engram_id \
      WHERE r.domain_id=d.id AND r.to_id IS NULL AND e.actor = ''), \
     (SELECT count(*) FROM link l JOIN engram e ON e.id=l.engram_id \
      WHERE l.domain_id=d.id AND e.actor = ''), \
     (SELECT count(*) FROM link l JOIN engram e ON e.id=l.engram_id \
      WHERE l.domain_id=d.id AND l.to_id IS NULL AND e.actor = ''), \
     dl.holder_instance_id, COALESCE(NULLIF(dl.holder_label,''), dl.holder_instance_id), dl.heartbeat_at, \
     d.last_registered, d.rebuild_started, d.rebuild_kind, d.host_move \
     FROM domain d LEFT JOIN domain_lock dl ON dl.domain_id=d.id ORDER BY d.id";

/// The sync stamp an apply writes when it changed the index, when the domain
/// has none yet, or when the one it has is older than `?4`: one primary-key
/// seek. `?3` is whether it changed.
#[doc(hidden)]
pub const RECORD_SYNC_SQL: &str = "UPDATE domain SET last_sync=?1 WHERE id=?2 \
     AND (?3 = 1 OR last_sync IS NULL OR last_sync < ?4)";

/// The on-disk snapshot behind [`ReadStore::file_stamps`].
///
/// The snapshot names what is on disk, so it is the base rows and only the base
/// rows. The sync driver derives its deletes by subtracting the walk from this
/// map, so a draft here - a row that is on nobody's disk - would be proposed as
/// a deletion on every single sync, and a draft at a base path would corrupt
/// change detection outright. Same phantom-deletion class the generated indexes
/// already document in `crystalline_remote::changes`.
#[doc(hidden)]
pub const FILE_STAMPS_SQL: &str =
    "SELECT path, mtime, size, sha256 FROM engram WHERE domain_id=?1 AND actor = ''";

/// The rows behind [`ReadStore::engram_paths`]: the base rows alone.
#[doc(hidden)]
pub const ENGRAM_PATHS_SQL: &str = "SELECT id, path FROM engram WHERE domain_id=?1 AND actor = ''";

/// The gate's fast path: base engram rows whose first path segment is the
/// Reflection folder in any ASCII letter case (R82). A seek on the full key of
/// `idx_engram_reflection_head` (v24), whose expression is this one byte for
/// byte; a rewrite of either side turns every gate into a walk of the
/// domain's rows, which `tests/it/plans.rs` catches.
#[doc(hidden)]
pub const ENGRAM_ROWS_UNDER_REFLECTIONS_SQL: &str = "SELECT path FROM engram WHERE domain_id=?1 AND actor = '' AND lower(substr(path, 1, 12)) = 'reflections/' LIMIT ?2";

/// Whether one path holds a base engram row, behind [`ReadStore::base_paths`]:
/// a full-key seek of the unique `idx_engram_path_actor`, run once per path,
/// reading no body.
#[doc(hidden)]
pub const BASE_PATH_SQL: &str =
    "SELECT 1 FROM engram WHERE domain_id=?1 AND path=?2 AND actor = '' LIMIT 1";

/// One cited engram by permalink, behind [`ReadStore::cited_engrams`]: a
/// full-key seek of the unique `idx_engram_permalink_actor`, run once per
/// permalink. A plain equality rather than an `IN` list, which turso would
/// back with an ephemeral table.
#[doc(hidden)]
pub const CITED_ENGRAM_SQL: &str = "SELECT permalink, title, status, sha256, mtime FROM engram WHERE domain_id=?1 AND permalink=?2 AND actor = ''";

/// Whether the domain has any base engram row: an empty one takes the disk walk.
#[doc(hidden)]
pub const HAS_ENGRAM_ROWS_SQL: &str =
    "SELECT 1 FROM engram WHERE domain_id=?1 AND actor = '' LIMIT 1";

/// Whether a domain holds a base engram of one type, behind
/// [`ReadStore::has_engram_of_type`]: stopped at the first row.
#[doc(hidden)]
pub const HAS_ENGRAM_OF_TYPE_SQL: &str = "SELECT 1 FROM engram e JOIN domain d ON d.id=e.domain_id \
     WHERE d.name=?1 AND e.actor = '' AND e.engram_type=?2 LIMIT 1";

/// The reflection rows without their text, behind
/// [`ReadStore::list_reflection_stamps`]; the method sorts them by path.
#[doc(hidden)]
pub const REFLECTION_STAMPS_SQL: &str =
    "SELECT path, title, sha256, size, modified FROM reflection WHERE domain_id=?1";

/// Whether the domain has any reflection row, half of
/// [`ReadStore::has_reflection_rows`].
#[doc(hidden)]
pub const HAS_REFLECTION_PAGE_SQL: &str = "SELECT 1 FROM reflection WHERE domain_id=?1 LIMIT 1";

/// Whether the domain has any Reflection file row, the other half of
/// [`ReadStore::has_reflection_rows`].
#[doc(hidden)]
pub const HAS_REFLECTION_ASSET_SQL: &str =
    "SELECT 1 FROM reflection_asset WHERE domain_id=?1 LIMIT 1";

/// The probe behind every upsert: the row of this actor at this path (an
/// update), and any row of this actor that already holds this permalink
/// under another path (a duplicate the batch reports instead of failing on).
///
/// Two arms, each a full-key seek of its own unique index. One `OR` over the
/// two is planned as a walk of `idx_engram_domain`, which every upsert then
/// paid in full: quadratic over a first index, twice that over a full
/// reindex. A row that matches both arms comes back twice, which the caller
/// reads as the same id.
#[doc(hidden)]
pub const UPSERT_PROBE_SQL: &str = "SELECT id, path FROM engram WHERE domain_id=?1 AND path=?2 AND actor=?4 \
     UNION ALL SELECT id, path FROM engram WHERE domain_id=?1 AND permalink=?3 AND actor=?4";

/// The probe behind [`ReadStore::folder_holds_other`]: one base row under a folder
/// other than the write's own path, at any depth, never a reserved name. A
/// byte range over `path`, which SQLite compares bytewise by default, so
/// `idx_engram_path_actor` seeks it (pinned in `tests/it/plans.rs`).
#[doc(hidden)]
pub const FOLDER_HOLDS_OTHER_SQL: &str = "SELECT 1 FROM engram e WHERE e.domain_id=?1 AND e.actor = '' \
     AND e.path >= ?2 AND e.path < ?3 AND e.path <> ?4 \
     AND substr(e.path, -9) <> '/index.md' AND substr(e.path, -7) <> '/log.md' \
     LIMIT 1";

/// The reads behind [`ReadStore::derived_rows`]: the engram rows with their
/// text, then each table a write derives rows in, in the order the method
/// takes them. One seek per path or id through a prepared statement: an
/// `IN` list would cost an ephemeral table, a temp directory each.
#[doc(hidden)]
pub const DERIVED_ROWS_SQL: [&str; 7] = [
    "SELECT e.id, e.path, e.permalink, e.title, e.engram_type, e.status, e.recorded_at, \
     e.valid_from, e.valid_to, e.timestamp, e.description, e.metadata, e.mtime, e.size, \
     e.sha256, COALESCE(ec.content, '') FROM engram e \
     LEFT JOIN engram_content ec ON ec.engram_id=e.id \
     WHERE e.domain_id=?1 AND e.path=?2 AND e.actor = ''",
    "SELECT engram_id, id, line, category, content, context FROM observation WHERE engram_id=?1",
    "SELECT o.id, t.name FROM observation o \
     JOIN observation_tag ot ON ot.observation_id=o.id JOIN tag t ON t.id=ot.tag_id \
     WHERE o.engram_id=?1",
    "SELECT engram_id, line, rel_type, to_target, to_domain, to_raw, to_alias, to_whole \
     FROM relation WHERE engram_id=?1",
    "SELECT engram_id, line, to_target, to_domain, to_raw, to_alias, to_whole \
     FROM link WHERE engram_id=?1",
    "SELECT et.engram_id, t.name FROM engram_tag et JOIN tag t ON t.id=et.tag_id \
     WHERE et.engram_id=?1",
    "SELECT engram_id, key, value FROM engram_meta_value WHERE engram_id=?1",
];

/// The ids of one engram's observations, read before their tags are deleted.
#[doc(hidden)]
pub const OBSERVATION_IDS_SQL: &str = "SELECT id FROM observation WHERE engram_id=?1";

/// The tags of one observation. One statement per observation rather than one
/// `IN (SELECT ...)` or `IN (?, ?, ...)` for the engram: turso builds either
/// list in an ephemeral table, which is a temp directory and a temp file per
/// statement, and an engram without observations then pays nothing at all.
#[doc(hidden)]
pub const DELETE_OBSERVATION_TAGS_SQL: &str = "DELETE FROM observation_tag WHERE observation_id=?1";

/// The other child rows of one engram, each through its `engram_id` index.
/// One statement per observation for its tags, then one per child table:
/// measured at 7.5 s for a 50k reindex (0.25.0), so not batched.
#[doc(hidden)]
pub const CHILD_ROWS_DELETE_SQL: [&str; 5] = [
    "DELETE FROM observation WHERE engram_id=?1",
    "DELETE FROM engram_tag WHERE engram_id=?1",
    "DELETE FROM engram_meta_value WHERE engram_id=?1",
    "DELETE FROM relation WHERE engram_id=?1",
    "DELETE FROM link WHERE engram_id=?1",
];

/// Every statement `delete_children` can run, with the engram id
/// (or, for the tag delete, an observation id) as `?1`. Named so
/// `tests/it/turso_only.rs` can explain each one.
#[doc(hidden)]
pub fn child_delete_statements() -> Vec<&'static str> {
    let mut all = vec![OBSERVATION_IDS_SQL, DELETE_OBSERVATION_TAGS_SQL];
    all.extend(CHILD_ROWS_DELETE_SQL);
    all
}

/// The read behind [`ReadStore::contradiction_pairs_scored`], one domain's pair
/// rows for one model through `idx_contradiction_pair_domain`.
#[doc(hidden)]
pub const CONTRADICTION_PAIRS_SCORED_SQL: &str = "SELECT cp.engram_a, cp.engram_b, cp.checksum_a, cp.checksum_b FROM contradiction_pair cp \
     WHERE cp.domain_id=?1 AND cp.model=?2 ORDER BY cp.engram_a, cp.engram_b";

/// The sweep's read behind [`ReadStore::contradictions`], through
/// `idx_contradiction_domain`. The floor applies to the higher reading order.
#[doc(hidden)]
pub const CONTRADICTIONS_SQL: &str = "SELECT cn.engram_a, cn.engram_b, cn.line_a, cn.line_b, cn.hash_a, cn.hash_b, \
     cn.score_ab, cn.score_ba, cn.similarity, cn.period FROM contradiction cn \
     WHERE cn.domain_id=?1 AND cn.model=?2 AND (cn.score_ab >= ?3 OR cn.score_ba >= ?3) \
     ORDER BY cn.engram_a, cn.engram_b, cn.line_a, cn.line_b";

/// The pair row [`Store::replace_contradictions`] writes, stored only while
/// both engrams still exist: a delete that lands while a batch scores the
/// pair leaves nothing behind (turso enforces no foreign key that would
/// refuse the orphan). Each `EXISTS` seeks the engram primary key.
///
/// -- actor: by id - both engrams are named by their ids, which are base
/// rows: drafts are never scored.
#[doc(hidden)]
pub const INSERT_CONTRADICTION_PAIR_SQL: &str = "INSERT INTO contradiction_pair (domain_id, engram_a, engram_b, checksum_a, checksum_b, cosine, model, scored_at) \
     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 \
     WHERE EXISTS (SELECT 1 FROM engram e WHERE e.id=?2) AND EXISTS (SELECT 1 FROM engram e WHERE e.id=?3)";

/// One pair's line rows for one model, deleted by
/// [`Store::replace_contradictions`] before a rescore and by
/// [`Store::delete_contradiction_pair`]: the primary key serves all three
/// columns.
#[doc(hidden)]
pub const DELETE_PAIR_CONTRADICTIONS_SQL: &str =
    "DELETE FROM contradiction WHERE engram_a=?1 AND engram_b=?2 AND model=?3";

/// One pair row for one model, deleted like [`DELETE_PAIR_CONTRADICTIONS_SQL`]
/// through the primary key `(engram_a, engram_b, model)`.
#[doc(hidden)]
pub const DELETE_CONTRADICTION_PAIR_SQL: &str =
    "DELETE FROM contradiction_pair WHERE engram_a=?1 AND engram_b=?2 AND model=?3";

/// One engram's line rows, deleted by [`Store::delete_engram`]: the primary
/// key serves `engram_a`, `idx_contradiction_engram_b` serves `engram_b`.
#[doc(hidden)]
pub const DELETE_ENGRAM_CONTRADICTIONS_SQL: &str =
    "DELETE FROM contradiction WHERE engram_a=?1 OR engram_b=?1";

/// One engram's pair rows, deleted by [`Store::delete_engram`]: the primary
/// key serves `engram_a`, `idx_contradiction_pair_engram_b` serves `engram_b`.
#[doc(hidden)]
pub const DELETE_ENGRAM_CONTRADICTION_PAIRS_SQL: &str =
    "DELETE FROM contradiction_pair WHERE engram_a=?1 OR engram_b=?1";

/// The wikilinks that name one engram, unbound by [`Store::delete_engram`]
/// and [`Store::clear_overlay_entry`] through `idx_link_to`: a row in any
/// domain that pointed at the deleted engram reads as pending again, and the
/// next write at that address binds it once more through the ordinary resolve
/// passes.
#[doc(hidden)]
pub const UNBIND_INBOUND_LINKS_SQL: &str = "UPDATE link SET to_id = NULL WHERE to_id = ?1";

/// The relation twin of [`UNBIND_INBOUND_LINKS_SQL`], through `idx_relation_to`.
#[doc(hidden)]
pub const UNBIND_INBOUND_RELATIONS_SQL: &str = "UPDATE relation SET to_id = NULL WHERE to_id = ?1";

/// The wikilinks from other domains that name an engram of a domain being
/// cleared, unbound by [`Store::clear_domain`] before the engram rows go: the
/// subquery seeks `idx_engram_domain`, each match seeks `idx_link_to`. The
/// domain's own links are already deleted by then, so only inbound rows from
/// elsewhere are touched, and they read as pending again.
// -- actor: all - the clear takes every actor's engram rows in the domain,
// so every reference that named one of them is unbound, a draft's too.
#[doc(hidden)]
pub const CLEAR_DOMAIN_UNBIND_INBOUND_LINKS_SQL: &str =
    "UPDATE link SET to_id = NULL WHERE to_id IN (SELECT id FROM engram WHERE domain_id = ?1)";

/// The relation twin of [`CLEAR_DOMAIN_UNBIND_INBOUND_LINKS_SQL`], through
/// `idx_relation_to`.
// -- actor: all - the clear takes every actor's engram rows in the domain,
// so every reference that named one of them is unbound, a draft's too.
#[doc(hidden)]
pub const CLEAR_DOMAIN_UNBIND_INBOUND_RELATIONS_SQL: &str =
    "UPDATE relation SET to_id = NULL WHERE to_id IN (SELECT id FROM engram WHERE domain_id = ?1)";

/// The read behind [`ReadStore::scored_pair_count`], through
/// `idx_contradiction_pair_model`: unlike [`CONTRADICTION_PAIRS_SCORED_SQL`],
/// this names no domain, so it cannot seek `idx_contradiction_pair_domain`,
/// which leads with `domain_id`. Called on every `ctl status` and every
/// daemon-mode `doctor` run.
#[doc(hidden)]
pub const SCORED_PAIR_COUNT_SQL: &str = "SELECT COUNT(*) FROM contradiction_pair WHERE model=?1";

/// One domain's line rows, deleted by [`Store::clear_contradictions`] through
/// `idx_contradiction_domain`.
#[doc(hidden)]
pub const CLEAR_DOMAIN_CONTRADICTIONS_SQL: &str = "DELETE FROM contradiction WHERE domain_id=?1";

/// One domain's pair rows, deleted by [`Store::clear_contradictions`] through
/// `idx_contradiction_pair_domain`.
#[doc(hidden)]
pub const CLEAR_DOMAIN_CONTRADICTION_PAIRS_SQL: &str =
    "DELETE FROM contradiction_pair WHERE domain_id=?1";

/// Every line row, deleted by [`Store::clear_contradictions`] with no domain
/// named: the contradiction check's off switch, a full pass by design.
#[doc(hidden)]
pub const CLEAR_ALL_CONTRADICTIONS_SQL: &str = "DELETE FROM contradiction";

/// Every pair row, deleted by [`Store::clear_contradictions`] with no domain
/// named: the contradiction check's off switch, a full pass by design.
#[doc(hidden)]
pub const CLEAR_ALL_CONTRADICTION_PAIRS_SQL: &str = "DELETE FROM contradiction_pair";

/// The pruning read behind [`ReadStore::observation_vector_hashes`]: the primary
/// key `(model, hash)` serves `model=?1` as its leading column.
#[doc(hidden)]
pub const OBSERVATION_VECTOR_HASHES_SQL: &str =
    "SELECT ov.hash FROM observation_vector ov WHERE ov.model=?1";

/// The presence check behind [`ReadStore::observation_vectors_present`], one
/// hash at a time. A point statement on purpose: turso seeks `model=? AND
/// hash IN (...)` on `model` alone and filters the list inside that range, so
/// with one embedding model every run would walk every stored vector. One
/// prepared statement per hash seeks the full `(model, hash)` key.
#[doc(hidden)]
pub const OBSERVATION_VECTOR_PRESENT_SQL: &str =
    "SELECT ov.hash FROM observation_vector ov WHERE ov.model=?1 AND ov.hash=?2";

/// The read behind [`ReadStore::observation_vectors`], one hash at a time on the
/// full key, for the reason [`OBSERVATION_VECTOR_PRESENT_SQL`] gives.
#[doc(hidden)]
pub const OBSERVATION_VECTOR_SQL: &str = "SELECT ov.hash, ov.dims, ov.vector FROM observation_vector ov \
     WHERE ov.model=?1 AND ov.hash=?2";

/// The prune behind [`Store::delete_observation_vectors`], one hash at a time
/// on the full key, for the reason [`OBSERVATION_VECTOR_PRESENT_SQL`] gives.
#[doc(hidden)]
pub const DELETE_OBSERVATION_VECTOR_SQL: &str =
    "DELETE FROM observation_vector WHERE model=?1 AND hash=?2";

/// The delete behind [`Store::delete_observation_vectors_except`]: every
/// other model's line vectors, a full pass by design, once per process.
#[doc(hidden)]
pub const DELETE_OBSERVATION_VECTORS_EXCEPT_SQL: &str =
    "DELETE FROM observation_vector WHERE model <> ?1";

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
#[doc(hidden)]
pub const REFLECTION_VECTOR_SQL: &str = "SELECT rc.path, rc.section_ord, min(vector_distance_cos(rc.embedding, ?1)) AS dist \
     FROM reflection_chunk rc \
     WHERE rc.domain_id=?2 AND rc.embedding IS NOT NULL AND rc.model=?3 AND rc.dims=?4 \
     GROUP BY rc.path, rc.section_ord ORDER BY dist ASC, rc.path ASC, rc.section_ord ASC LIMIT 100";

/// The aggregate behind [`ReadStore::embedding_coverage_in`] on the engram chunks:
/// one domain's chunks grouped by model and width, each group with its row
/// count and its embedded count. A chunk has no domain of its own, so the
/// engram row carries it; every actor's rows count, as the embedding backlog
/// does.
// -- actor: all - a draft's chunks reach the same embedding backlog a base
// row's do, so the coverage counts every actor's rows, as the table-wide count does.
#[doc(hidden)]
pub const ENGRAM_COVERAGE_SQL: &str = "SELECT c.model, c.dims, count(*), count(c.embedding) \
     FROM chunk c JOIN engram e ON e.id=c.engram_id WHERE e.domain_id=?1 \
     GROUP BY c.model, c.dims";

/// The aggregate behind [`ReadStore::embedding_coverage_in`] on the reflection chunks: one domain's reflection
/// chunks grouped by model and width, each group with its row count and its
/// embedded count. A chunk not embedded yet has no model and no width, so it
/// lands in the one group whose embedded count is 0. The domain index serves
/// the domain and hands the groups over in order.
#[doc(hidden)]
pub const REFLECTION_COVERAGE_SQL: &str = "SELECT rc.model, rc.dims, count(*), count(rc.embedding) \
     FROM reflection_chunk rc WHERE rc.domain_id=?1 GROUP BY rc.model, rc.dims";

/// The address lookup behind [`ReadStore::find_engram`].
///
/// A permalink hit wins over a title hit; among title hits the byte-lower path
/// wins, and `LIMIT 1` makes that tie-break the whole answer. The postgres twin
/// pins the same key to `COLLATE "C"` to match turso's byte order, which is why
/// the two texts are two constants rather than one.
///
/// That tie-break is deliberately NOT the one `reference_match` uses - it ties
/// by `e.id` - so where two engrams in one domain share a title, the oldest of
/// them answers a reference and the byte-first of them answers a lookup. Both
/// are deterministic and locale-free; unifying them would cost this lookup the
/// index the path ordering is served from.
#[doc(hidden)]
pub const FIND_ENGRAM_SQL: &str = "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
     FROM engram e JOIN domain d ON d.id=e.domain_id \
     WHERE e.actor = '' AND d.name=?1 AND (e.permalink=?2 OR lower(e.title)=lower(?2)) \
     ORDER BY CASE WHEN e.permalink=?2 THEN 0 ELSE 1 END, e.path LIMIT 1";

/// The listing behind [`ReadStore::list_engrams`], for the filters the caller built.
#[doc(hidden)]
pub fn list_engrams_sql(clauses: &str) -> String {
    format!(
        "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
         FROM engram e JOIN domain d ON d.id=e.domain_id WHERE e.actor = '' AND {clauses} \
         ORDER BY e.path"
    )
}

/// The folder derivation inside [`ReadStore::browse_level`]: each first segment
/// below the prefix with how many rows sit under it at any depth, read out of
/// the path column alone.
///
/// `rel` is the relative-path expression and `under` the under-prefix filter,
/// both built by the method. The claim on `browse_level` - that no body is read
/// to learn a folder exists - holds exactly while `idx_engram_path_actor`
/// covers this on its `(domain_id, path)` prefix, which the registry pins by
/// that index's full name: a substring test would pass on either of the two
/// engram path indexes, and the distinction is the whole point.
#[doc(hidden)]
pub fn folder_level_sql(rel: &str, under: &str) -> String {
    format!(
        "SELECT substr({rel}, 1, instr({rel}, '/') - 1) AS folder, count(*) \
         FROM engram e JOIN domain d ON d.id=e.domain_id \
         WHERE e.actor = '' AND {under} AND instr({rel}, '/') > 0 \
         GROUP BY folder"
    )
}

/// The sweep's dangling-reference read behind [`ReadStore::unresolved_refs`].
///
/// Relation rows then link rows, both filtered on `to_id IS NULL` and the
/// source domain so the pair of partial unresolved indexes carries the scan. A
/// prose link reports `links_to`, the same relation type the graph gives a
/// wikilink edge. The source path is selected as column 7 purely to order by,
/// with `to_raw` appended after it so the positional sort keeps meaning what it
/// means: the sort is (path, line, kind, target), positional because a compound
/// select cannot name a column of a later arm. TEXT sorts byte-wise here, which
/// is the order the postgres implementation pins itself to with an explicit
/// `COLLATE "C"`.
///
/// With an actor the source join carries their screen - the base rows their
/// drafts do not shadow, plus their own live drafts - and "is this dangling" is
/// asked in their view rather than off the stored column, so the queue is about
/// what they are reading. The partial indexes carry the base arm; the actor arm
/// is bounded by that actor's own row count, which is what an overlay is.
#[doc(hidden)]
pub fn unresolved_refs_sql(src_screen: &str, rel_pending: &str, link_pending: &str) -> String {
    format!(
        "SELECT r.engram_id, 0 AS kind, r.rel_type, r.to_domain, r.to_target, r.line, e.path, r.to_raw, r.to_alias, r.to_whole \
         FROM relation r JOIN engram e ON e.id=r.engram_id \
         WHERE {src_screen} AND {rel_pending} AND r.domain_id=?1 \
         UNION ALL \
         SELECT l.engram_id, 1, 'links_to', l.to_domain, l.to_target, l.line, e.path, l.to_raw, l.to_alias, l.to_whole \
         FROM link l JOIN engram e ON e.id=l.engram_id \
         WHERE {src_screen} AND {link_pending} AND l.domain_id=?1 \
         ORDER BY 7, 6, 2, 5"
    )
}

/// The per-domain twin read behind [`ReadStore::lead_vectors`]: one row per engram
/// whose first chunk carries an embedding for the model asked about.
///
/// A builder rather than a constant because the actor screen is composed by the
/// caller, with its own placeholders.
#[doc(hidden)]
pub fn lead_vectors_sql(actor_screen: &str) -> String {
    format!(
        "SELECT c.engram_id, c.dims, c.embedding FROM chunk c \
         JOIN engram e ON e.id=c.engram_id \
         WHERE {actor_screen} AND e.domain_id=?1 AND c.seq=0 AND c.model=?2 \
           AND c.embedding IS NOT NULL \
         ORDER BY c.engram_id ASC"
    )
}

/// Whether [`TursoStore::open_resilient`] must return a failure untouched
/// rather than treat it as damage and set the file aside.
///
/// Two failures qualify, for the same underlying reason: the file is not
/// broken, so moving it aside would destroy a healthy index rather than
/// recover a damaged one.
///
/// - Another process holding the database file (see
///   [`IndexError::is_locked_by_another_process`]: a message it does not
///   recognize is treated as damage, which is the existing behaviour for
///   everything else this function does not name).
/// - [`IndexError::SchemaTooNew`]: a newer Crystalline already raised the
///   schema past what this binary knows. `reindex --wipe` is daemonless, so
///   an out-of-date binary meets that index exactly the way it meets one a
///   live daemon holds - an open that fails - and the fix is upgrading this
///   binary, never discarding a virtual domain's only copy of its engrams by
///   renaming a schema this binary simply cannot read yet.
fn must_not_be_set_aside(err: &IndexError) -> bool {
    err.is_locked_by_another_process() || matches!(err, IndexError::SchemaTooNew { .. })
}

/// The stored discriminator string for a domain kind.
fn kind_str(kind: DomainKind) -> &'static str {
    match kind {
        DomainKind::File => "file",
        DomainKind::Virtual => "virtual",
    }
}

async fn probe_fts(conn: &Connection) -> bool {
    // Attempt a native FTS5 virtual table. Turso 0.6.1 rejects it, so this is
    // expected to fail and the candidate-scan fallback stays active. When a
    // future Turso passes the probe, the native search path slots in here.
    let ok = conn
        .execute(
            "CREATE VIRTUAL TABLE IF NOT EXISTS _crystalline_fts_probe USING fts5(x)",
            (),
        )
        .await
        .is_ok();
    if ok {
        let _ = conn
            .execute("DROP TABLE IF EXISTS _crystalline_fts_probe", ())
            .await;
    }
    ok
}

#[async_trait]
impl ReadStore for TursoStore {
    async fn domain_spellings(&self) -> Result<Vec<(String, DomainId)>> {
        // TEXT sorts byte-wise here, the order the Postgres twin pins itself to
        // with an explicit `COLLATE "C"`.
        let rows = query_all(
            &self.conn,
            "SELECT spelling, domain_id FROM domain_spelling ORDER BY spelling",
            Vec::new(),
        )
        .await?;
        Ok(rows
            .iter()
            .filter_map(|r| Some((cell_text(r, 0)?, DomainId(cell_i64(r, 1)?))))
            .collect())
    }

    async fn meta_values(&self) -> Result<Vec<(EngramId, String, String)>> {
        // TEXT sorts byte-wise here, as in `domain_spellings`.
        let rows = query_all(
            &self.conn,
            "SELECT engram_id, key, value FROM engram_meta_value ORDER BY engram_id, key, value",
            Vec::new(),
        )
        .await?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some((
                    EngramId(cell_i64(r, 0)?),
                    cell_text(r, 1)?,
                    cell_text(r, 2)?,
                ))
            })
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
        let params: Vec<Value> = spellings.iter().map(|s| Value::Text(s.clone())).collect();
        let mut found: std::collections::BTreeSet<(String, String)> =
            query_all(&self.conn, &referencing_domains_sql(&list), params)
                .await?
                .iter()
                .map(|r| {
                    (
                        cell_text(r, 0).unwrap_or_default(),
                        cell_text(r, 1).unwrap_or_default(),
                    )
                })
                .collect();
        // The URL half. `instr` for the reason `engrams_mentioning` gives, and
        // the body is read back only for the rows whose text holds a needle, so
        // the scan can rule out a longer name that starts with a spelling.
        let needles = domain_url_needles(spellings);
        let predicate = (1..=needles.len())
            .map(|i| format!("instr(ec.content, ?{i}) > 0"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let rows = query_all(
            &self.conn,
            &format!(
                "SELECT d.name, e.path, ec.content \
                 FROM engram e JOIN engram_content ec ON ec.engram_id=e.id \
                      JOIN domain d ON d.id=e.domain_id \
                 WHERE e.actor = '' AND ({predicate})"
            ),
            needles.into_iter().map(Value::Text).collect(),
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
        let mut params = vec![Value::Integer(domain.0)];
        params.extend(spellings.iter().map(|s| Value::Text(s.clone())));
        let rows = query_all(&self.conn, &spelled_references_sql("?1", &list), params).await?;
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
        // `scalar_i64` above works only because the upsert beside it has just
        // guaranteed a row. This one has no such guarantee - an unregistered
        // name is an ordinary answer here - so the rows are taken as they come
        // and an empty result is `None` rather than an error.
        let rows = query_all(
            &self.conn,
            "SELECT id FROM domain WHERE name=?1",
            vec![Value::Text(name.to_string())],
        )
        .await?;
        Ok(rows.first().and_then(|r| cell_i64(r, 0)).map(DomainId))
    }

    async fn file_stamps(&self, domain: DomainId) -> Result<HashMap<String, FileStamp>> {
        let rows = query_all(&self.conn, FILE_STAMPS_SQL, vec![Value::Integer(domain.0)]).await?;
        let mut out = HashMap::with_capacity(rows.len());
        for r in &rows {
            let Some(path) = cell_text(r, 0) else {
                continue;
            };
            let mtime = cell_i64(r, 1).unwrap_or(0);
            let size = cell_i64(r, 2).unwrap_or(0).max(0) as u64;
            let sha256 = cell_text(r, 3).unwrap_or_default();
            out.insert(
                path,
                FileStamp {
                    mtime,
                    size,
                    sha256,
                },
            );
        }
        Ok(out)
    }

    async fn engram_paths(&self, domain: DomainId) -> Result<Vec<(EngramId, String)>> {
        let rows = query_all(&self.conn, ENGRAM_PATHS_SQL, vec![Value::Integer(domain.0)]).await?;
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
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = query_all(
            &self.conn,
            ENGRAM_ROWS_UNDER_REFLECTIONS_SQL,
            vec![Value::Integer(domain.0), Value::Integer(limit)],
        )
        .await?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn has_engram_rows(&self, domain: DomainId) -> Result<bool> {
        Ok(query_first(
            &self.conn,
            HAS_ENGRAM_ROWS_SQL,
            vec![Value::Integer(domain.0)],
        )
        .await?
        .is_some())
    }

    async fn has_engram_of_type(&self, domain: &str, engram_type: &str) -> Result<bool> {
        Ok(query_first(
            &self.conn,
            HAS_ENGRAM_OF_TYPE_SQL,
            vec![
                Value::Text(domain.to_string()),
                Value::Text(engram_type.to_string()),
            ],
        )
        .await?
        .is_some())
    }

    async fn has_reflection_rows(&self, domain: DomainId) -> Result<bool> {
        for sql in [HAS_REFLECTION_PAGE_SQL, HAS_REFLECTION_ASSET_SQL] {
            if query_first(&self.conn, sql, vec![Value::Integer(domain.0)])
                .await?
                .is_some()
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
        for path in wanted {
            if query_first(
                &self.conn,
                BASE_PATH_SQL,
                vec![Value::Integer(domain.0), Value::Text(path.to_string())],
            )
            .await?
            .is_some()
            {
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
        let mut out = Vec::with_capacity(wanted.len());
        for permalink in wanted {
            let Some(r) = query_first(
                &self.conn,
                CITED_ENGRAM_SQL,
                vec![Value::Integer(domain.0), Value::Text(permalink.to_string())],
            )
            .await?
            else {
                continue;
            };
            out.push(cited_engram_from_row(&r));
        }
        Ok(out)
    }

    async fn engram_content(&self, domain: DomainId, path: &str) -> Result<Option<String>> {
        let row = query_first(
            &self.conn,
            "SELECT COALESCE(ec.content, '') FROM engram e \
             LEFT JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.domain_id=?1 AND e.path=?2 AND e.actor = ''",
            vec![Value::Integer(domain.0), Value::Text(path.to_string())],
        )
        .await?;
        Ok(row.and_then(|r| cell_text(&r, 0)))
    }

    async fn all_engram_contents(&self, domain: DomainId) -> Result<Vec<StoredEngram>> {
        // Deliberately unordered in SQL and sorted by path in Rust. This
        // projection carries every body in the domain, and an `ORDER BY path`
        // pushes all of them through turso's sorter, which spills each body to
        // a temp file and holds a read buffer per flushed chunk: linear in
        // domain size, and catastrophic with multi-MB engrams. The caller's
        // contract (a path-ordered listing) is unchanged - the whole result set
        // is materialized here either way, so sorting it in memory moves
        // pointers and touches no body. Sorting in Rust also makes the two
        // backends agree byte for byte, where Postgres' locale collation could
        // differ from turso's binary one.
        let rows = query_all(
            &self.conn,
            "SELECT e.path, e.permalink, COALESCE(ec.content, ''), e.sha256, e.actor, \
             e.tombstone, e.id FROM engram e \
             LEFT JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.domain_id=?1 AND e.actor = ''",
            vec![Value::Integer(domain.0)],
        )
        .await?;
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
        let [engram, children @ ..] = DERIVED_ROWS_SQL;
        let mut stmt = self.conn.prepare_read(engram).await?;
        for path in paths {
            let mut found = stmt
                .query(vec![Value::Integer(domain.0), Value::Text(path.clone())])
                .await?;
            // Drained to the end so the statement completes before its reuse.
            while let Some(r) = found.next().await? {
                let (id, record) = derived_record(&r);
                rows.push(id, record);
            }
        }
        drop(stmt);
        let ids = rows.ids();
        for (n, sql) in children.into_iter().enumerate() {
            let mut stmt = self.conn.prepare_read(sql).await?;
            for id in &ids {
                let mut found = stmt.query(vec![Value::Integer(*id)]).await?;
                while let Some(r) = found.next().await? {
                    derived_child(&mut rows, n + 1, &r);
                }
            }
        }
        Ok(rows.finish())
    }

    async fn reflection_chunks(
        &self,
        domain: DomainId,
        path: &str,
    ) -> Result<Vec<NewReflectionChunk>> {
        let rows = query_all(
            &self.conn,
            REFLECTION_CHUNKS_SQL,
            vec![Value::Integer(domain.0), Value::Text(path.to_string())],
        )
        .await?;
        Ok(rows.iter().map(reflection_chunk_from_row).collect())
    }

    async fn lookup_id(&self, domain: &str, permalink: &str) -> Result<Option<EngramId>> {
        let row = query_first(
            &self.conn,
            "SELECT e.id FROM engram e JOIN domain d ON d.id=e.domain_id \
             WHERE d.name=?1 AND e.permalink=?2 AND e.actor = ''",
            vec![
                Value::Text(domain.to_string()),
                Value::Text(permalink.to_string()),
            ],
        )
        .await?;
        Ok(row.and_then(|r| cell_i64(&r, 0)).map(EngramId))
    }

    async fn find_engram(&self, domain: &str, key: &str) -> Result<Option<EngramDescriptor>> {
        let rows = query_all(
            &self.conn,
            FIND_ENGRAM_SQL,
            vec![
                Value::Text(domain.to_string()),
                Value::Text(key.to_string()),
            ],
        )
        .await?;
        Ok(rows.first().map(descriptor_from_row))
    }

    async fn find_engram_any(&self, key: &str) -> Result<Vec<EngramDescriptor>> {
        let rows = query_all(
            &self.conn,
            "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
             FROM engram e JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (e.permalink=?1 OR lower(e.title)=lower(?1)) \
             ORDER BY CASE WHEN e.permalink=?1 THEN 0 ELSE 1 END, d.name, e.path",
            vec![Value::Text(key.to_string())],
        )
        .await?;
        Ok(rows.iter().map(descriptor_from_row).collect())
    }

    async fn list_engrams(
        &self,
        domain: &str,
        path_prefix: Option<&str>,
        engram_type: Option<&str>,
    ) -> Result<Vec<EngramDescriptor>> {
        let mut clauses = vec!["d.name=?1".to_string()];
        let mut params = vec![Value::Text(domain.to_string())];
        let mut n = 2;
        if let Some(prefix) = path_prefix.filter(|p| !p.is_empty()) {
            clauses.push(path_prefix_like(n, false));
            params.push(Value::Text(format!("{}%", like_escape(prefix))));
            n += 1;
        }
        if let Some(t) = engram_type {
            clauses.push(format!("e.engram_type=?{n}"));
            params.push(Value::Text(t.to_string()));
        }
        let sql = list_engrams_sql(&clauses.join(" AND "));
        let rows = query_all(&self.conn, &sql, params).await?;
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
        let mut clauses = vec!["d.name=?1".to_string()];
        let mut params = vec![Value::Text(domain.to_string())];
        let mut n = 2;
        if !prefix.is_empty() {
            clauses.push(path_prefix_like(n, false));
            params.push(Value::Text(format!("{escaped}%")));
            n += 1;
        }
        let under = clauses.join(" AND ");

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
        let mut level_params = params.clone();
        level.push(path_prefix_like(n, true));
        level_params.push(Value::Text(format!("{escaped}%{}", "/%".repeat(depth))));
        let level = level.join(" AND ");

        // The count runs under exactly the filter the page runs under, so a
        // truncated level can say how much it is not showing without the two
        // queries ever disagreeing.
        let total = scalar_i64(
            &self.conn,
            &format!(
                "SELECT count(*) FROM engram e JOIN domain d ON d.id=e.domain_id \
                 WHERE e.actor = '' AND {level}"
            ),
            level_params.clone(),
        )
        .await?
        .max(0) as usize;

        let rows = query_all(
            &self.conn,
            &format!(
                "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
                 FROM engram e JOIN domain d ON d.id=e.domain_id \
                 WHERE e.actor = '' AND {level} \
                 ORDER BY e.path LIMIT {limit}"
            ),
            level_params,
        )
        .await?;
        let engrams: Vec<EngramDescriptor> = rows.iter().map(descriptor_from_row).collect();

        // The folder names come from the path column alone - the distinct first
        // segment below the prefix - so no body is read to learn that a folder
        // exists and the row cap above can never hide one. `substr` and `instr`
        // count characters, so the offset is a character count.
        //
        // The offset is the caller's prefix length, and the folded filter above
        // admits rows whose own leading characters are a case VARIANT of that
        // prefix rather than the prefix itself. It still cuts in the right place
        // for one reason only: every fold in play is LENGTH-PRESERVING (Turso's
        // `lower()` is ASCII-only, and the per-character mappings of the locales
        // in use map one code point to one). A provider whose `lower()` is not -
        // an ICU Postgres folding U+0130 to two code points - would cut here in
        // the wrong place and derive a wrong or empty folder name. That is what
        // a future reader has to re-check, not where the number came from.
        let rel = format!("substr(e.path, {})", prefix.chars().count() + 1);
        let folder_rows = query_all(&self.conn, &folder_level_sql(&rel, &under), params).await?;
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
        let folded = tag.to_lowercase();
        let mut params = vec![Value::Text(folded)];
        let mut where_domain = String::new();
        if let Some(d) = domain {
            where_domain = " AND d.name=?2".to_string();
            params.push(Value::Text(d.to_string()));
        }
        let sql = format!(
            "SELECT e.id, e.domain_id, d.name, e.path, e.permalink, e.title, e.engram_type, e.status \
             FROM engram e JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (EXISTS (SELECT 1 FROM engram_tag et JOIN tag t ON t.id=et.tag_id \
                            WHERE et.engram_id=e.id AND t.name=?1) \
                 OR EXISTS (SELECT 1 FROM observation_tag ot JOIN tag t ON t.id=ot.tag_id \
                            JOIN observation o ON o.id=ot.observation_id \
                            WHERE o.engram_id=e.id AND t.name=?1)){where_domain} \
             ORDER BY d.name, e.path"
        );
        let rows = query_all(&self.conn, &sql, params).await?;
        Ok(rows.iter().map(descriptor_from_row).collect())
    }

    async fn tag_aliases(&self, domains: Option<&[String]>) -> Result<Vec<(String, String)>> {
        // SELECT DISTINCT so an all-domain sweep unions duplicate pairs across
        // domains into one; the positional ORDER BY makes the binding order
        // deterministic for expansion and the vocabulary surface.
        let mut params: Vec<Value> = Vec::new();
        let where_domain = match domains {
            Some(names) if !names.is_empty() => {
                let ph: Vec<String> = names
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        params.push(Value::Text(name.clone()));
                        format!("?{}", i + 1)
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
            "SELECT DISTINCT ta.alias, ta.canonical FROM tag_alias ta{where_domain} ORDER BY 1, 2"
        );
        let rows = query_all(&self.conn, &sql, params).await?;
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
        // Matches both already-resolved references (`to_id`) and unresolved
        // *bare* references in the engram's own domain whose target text is the
        // engram's permalink or title. Prose wikilinks are never assigned a
        // `to_id`, so the text match is what catches them; `to_domain IS NULL`
        // restricts the rewrite to bare links that would otherwise dangle after
        // the move. Ordered by source domain then path (positional `1, 3`, which
        // a compound select needs) so `read_engram`'s capped sample is
        // deterministic across both backends: TEXT sorts byte-wise here, the
        // order the Postgres twin pins itself to with an explicit `COLLATE "C"`
        // over a wrapped subselect, since a positional key cannot carry one.
        let params = vec![
            Value::Integer(engram_id.0),
            Value::Integer(domain_id.0),
            Value::Text(permalink.to_string()),
            Value::Text(title.to_string()),
        ];
        let rows = query_all(
            &self.conn,
            "SELECT d.name, r.domain_id, e.path, r.to_target, 0, r.to_domain \
             FROM relation r JOIN engram e ON e.id=r.engram_id JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (r.to_id=?1 \
                OR (r.to_id IS NULL AND r.domain_id=?2 AND r.to_domain IS NULL \
                    AND (r.to_target=?3 OR lower(r.to_target)=lower(?4)))) \
             UNION ALL \
             SELECT d.name, l.domain_id, e.path, l.to_target, 1, l.to_domain \
             FROM link l JOIN engram e ON e.id=l.engram_id JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (l.to_id=?1 \
                OR (l.to_id IS NULL AND l.domain_id=?2 AND l.to_domain IS NULL \
                    AND (l.to_target=?3 OR lower(l.to_target)=lower(?4)))) \
             ORDER BY 1, 3",
            params,
        )
        .await?;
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
        // `instr` rather than `LIKE`: this backend's LIKE folds ASCII case and
        // reads `%` and `_` in the needle as wildcards, and an address is
        // matched exactly. Narrow projection, as the trait doc says: the body
        // is read by the predicate and never selected or sorted.
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let rows = query_all(
            &self.conn,
            "SELECT d.name, e.domain_id, e.path \
             FROM engram e JOIN engram_content ec ON ec.engram_id=e.id \
                  JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND instr(ec.content, ?1) > 0 \
             ORDER BY d.name, e.path",
            vec![Value::Text(needle.to_string())],
        )
        .await?;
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
        // Every reference pointing at the target, as one narrow projection: the
        // referencing engram's address, its status and the relation it points
        // with. The predicate is `inbound_refs`'s, unchanged, so a total here
        // and the count `read_engram` reports are the same number - resolved
        // references by id, plus the unresolved same-domain ones whose text
        // names this engram. A prose wikilink carries `links_to`, the word the
        // graph edges and the sweep already use for one.
        //
        // Narrow on purpose: nothing here selects a body, so the sort below
        // never carries one. Sorting wide rows is what made a search spill
        // gigabytes on this project once, and a reference list is exactly the
        // shape that tempts a `SELECT *`.
        let source = format!(
            "SELECT d.name AS domain, e.permalink AS permalink, e.title AS title, \
                    e.path AS path, e.status AS status, r.rel_type AS rel \
             FROM relation r JOIN engram e ON e.id=r.engram_id JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (r.to_id=?1 \
                OR (r.to_id IS NULL AND r.domain_id=?2 AND r.to_domain IS NULL \
                    AND (r.to_target=?3 OR lower(r.to_target)=lower(?4)))) \
             UNION ALL \
             SELECT d.name, e.permalink, e.title, e.path, e.status, '{LINKS_TO}' \
             FROM link l JOIN engram e ON e.id=l.engram_id JOIN domain d ON d.id=e.domain_id \
             WHERE e.actor = '' AND (l.to_id=?1 \
                OR (l.to_id IS NULL AND l.domain_id=?2 AND l.to_domain IS NULL \
                    AND (l.to_target=?3 OR lower(l.to_target)=lower(?4))))"
        );
        let target = || {
            vec![
                Value::Integer(query.engram_id.0),
                Value::Integer(query.domain_id.0),
                Value::Text(query.permalink.to_string()),
                Value::Text(query.title.to_string()),
            ]
        };

        // The visibility exclusion, bound first so the summary below - which
        // takes no reader-chosen filter - can bind exactly this prefix.
        let mut params = target();
        let mut n = 5;
        let mut exclude_sql = String::new();
        if !query.exclude_domains.is_empty() {
            let holes: Vec<String> = query
                .exclude_domains
                .iter()
                .enumerate()
                .map(|(i, _)| format!("?{}", n + i))
                .collect();
            exclude_sql = format!("i.domain NOT IN ({})", holes.join(", "));
            for domain in query.exclude_domains {
                params.push(Value::Text(domain.clone()));
            }
            n += query.exclude_domains.len();
        }
        let excluded = params.clone();

        // The filters, appended after the target and the exclusion.
        let mut clauses: Vec<String> = Vec::new();
        if !exclude_sql.is_empty() {
            clauses.push(exclude_sql.clone());
        }
        if let Some(rel) = query.rel.filter(|r| !r.is_empty()) {
            clauses.push(format!("i.rel=?{n}"));
            params.push(Value::Text(rel.to_string()));
            n += 1;
        }
        if let Some(text) = query.q.map(str::trim).filter(|t| !t.is_empty()) {
            // Lowercased on both sides and escaped, the established
            // case-insensitive LIKE of this backend: a `%` a reader typed is a
            // percent sign, not a wildcard over the whole index.
            let pattern = format!("%{}%", like_escape(&text.to_lowercase()));
            clauses.push(format!(
                "(lower(i.title) LIKE ?{n} ESCAPE '\\' OR lower(i.path) LIKE ?{} ESCAPE '\\')",
                n + 1
            ));
            params.push(Value::Text(pattern.clone()));
            params.push(Value::Text(pattern));
            n += 2;
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };

        let total = scalar_i64(
            &self.conn,
            &format!("SELECT COUNT(*) FROM ({source}) i{where_sql}"),
            params.clone(),
        )
        .await?
        .max(0) as usize;

        // Ordered by title, then permalink, then domain, then relation, so a
        // page boundary is stable across calls even where two engrams share a
        // title. TEXT sorts byte-wise here, which is the ordering the Postgres
        // twin pins itself to with an explicit `COLLATE "C"`.
        let (limit, offset) = page_window(query.page, query.limit);
        let mut paged = params;
        paged.push(Value::Integer(limit));
        paged.push(Value::Integer(offset));
        let rows = query_all(
            &self.conn,
            &format!(
                "SELECT i.domain, i.permalink, i.title, i.path, i.status, i.rel \
                 FROM ({source}) i{where_sql} \
                 ORDER BY i.title, i.permalink, i.domain, i.rel LIMIT ?{n} OFFSET ?{}",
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

        // The summary, deliberately over the unfiltered set: the caller filters
        // *with* it. One grouped pass, no page. The visibility exclusion is
        // the one narrowing it does honor - see the trait's doc comment.
        let summary_sql = if exclude_sql.is_empty() {
            String::new()
        } else {
            format!(" WHERE {exclude_sql}")
        };
        let summary = query_all(
            &self.conn,
            &format!(
                "SELECT i.rel, COUNT(*) FROM ({source}) i{summary_sql} \
                 GROUP BY i.rel ORDER BY 2 DESC, 1"
            ),
            excluded,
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
        // forward reference has been bound to a `to_id`. Ordered by source line.
        //
        // With an actor the flag is derived in that actor's view instead, and
        // the stored column is left exactly as it is: this is a reading of one
        // row by one reader, never a rebinding.
        let mut params = vec![Value::Integer(engram_id.0)];
        let mut n = 2usize;
        let (rel_resolved, link_resolved) = actor_verdicts(actor, &mut params, &mut n);
        let rows = query_all(
            &self.conn,
            &format!(
                "SELECT r.line AS line, 0 AS kind, r.rel_type, r.to_target, r.to_domain, \
                    {rel_resolved} AS resolved, r.to_whole \
             FROM relation r WHERE r.engram_id=?1 \
             UNION ALL \
             SELECT l.line, 1, NULL, l.to_target, l.to_domain, \
                    {link_resolved}, l.to_whole \
             FROM link l WHERE l.engram_id=?1 \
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
        // `unresolved_refs_sql`, which holds the statement.
        let mut params = vec![Value::Integer(domain.0)];
        let mut n = 2usize;
        let src_screen = search::actor_screen_on("e", actor, &mut params, &mut n);
        let (rel_pending, link_pending) = pending_predicates(actor, &mut params, &mut n);
        let rows = query_all(
            &self.conn,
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
        // The semantic and hybrid modes gate on embedding staleness, which reads
        // the coverage snapshot; the cache makes that essentially free once
        // effective_mode has warmed it, and folds the old second aggregate scan
        // into the same shared snapshot. The lexical modes never touch embeddings,
        // so they skip the snapshot and pay nothing for it.
        let coverage = match query.mode {
            SearchMode::Semantic | SearchMode::Hybrid => Some(self.search_coverage(query).await?),
            _ => None,
        };
        // Load the alias map only when the query filters on tags, so every other
        // search pays nothing. Scoped to the query's domains, so a search over B
        // never folds through A's map.
        let aliases = if query_uses_tags(query) {
            AliasMap::from_pairs(&self.tag_aliases(query.domains.as_deref()).await?)
        } else {
            AliasMap::default()
        };
        search::run_search(
            &self.conn,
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
        search::neighbors(&self.conn, ids, depth, actor).await
    }

    async fn recent(&self, filter: &RecentFilter) -> Result<Vec<EngramSummary>> {
        let mut where_clauses: Vec<String> = Vec::new();
        let mut params: Vec<Value> = Vec::new();
        let mut n = 1;

        if let Some(domains) = &filter.domains
            && !domains.is_empty()
        {
            let placeholders: Vec<String> = domains
                .iter()
                .map(|d| {
                    params.push(Value::Text(d.clone()));
                    let p = format!("?{n}");
                    n += 1;
                    p
                })
                .collect();
            where_clauses.push(format!("d.name IN ({})", placeholders.join(",")));
        }
        if let Some(after) = &filter.after {
            where_clauses.push(format!("e.recorded_at >= ?{n}"));
            params.push(Value::Text(after.clone()));
            n += 1;
        }
        if let Some(types) = &filter.engram_types
            && !types.is_empty()
        {
            let placeholders: Vec<String> = types
                .iter()
                .map(|t| {
                    params.push(Value::Text(t.clone()));
                    let p = format!("?{n}");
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
        // The undated engram sorts last, said out loud rather than inherited
        // from the dialect: SQLite already puts a NULL last under `DESC` and
        // Postgres puts it first, so the twin statement has to spell `NULLS
        // LAST` and this one spells the same rule with the key SQLite would
        // apply anyway. The same placement the filter-only listing holds to.
        let sql = format!(
            "SELECT d.name, e.permalink, e.title, e.engram_type, e.status, e.recorded_at, \
             (SELECT group_concat(t.name, ',') FROM engram_tag et JOIN tag t ON t.id=et.tag_id WHERE et.engram_id=e.id) \
             FROM engram e JOIN domain d ON d.id=e.domain_id {where_sql} \
             ORDER BY e.recorded_at IS NULL, e.recorded_at DESC, e.permalink ASC LIMIT {limit}"
        );
        let rows = query_all(&self.conn, &sql, params).await?;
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
        // This projection carries `text`, and the `ORDER BY` does open a sorter.
        // It stays bounded because there is no `GROUP BY` and the `LIMIT` is
        // always present, so turso keeps only `limit` records: one page of chunk
        // texts, each capped by the chunker's token budget. Never add a
        // `GROUP BY` here, and never drop the `LIMIT`.
        let chunk = chunk_sql(table);
        let mut sql = String::from(chunk.needing);
        let mut params = vec![Value::Text(model.to_string())];
        let mut n = 2;
        if let Some(ids) = domains {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            let placeholders: Vec<String> = ids
                .iter()
                .map(|id| {
                    params.push(Value::Integer(id.0));
                    let p = format!("?{n}");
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
                " AND ({owner} > ?{n} OR ({owner} = ?{} AND seq > ?{}))",
                n + 1,
                n + 2
            ));
            params.push(Value::Integer(owner_id));
            params.push(Value::Integer(owner_id));
            params.push(Value::Integer(seq));
            n += 3;
        }
        sql.push_str(&format!(" ORDER BY {owner}, seq LIMIT ?{n}"));
        params.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        let rows = query_all(&self.conn, &sql, params).await?;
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
        let mut params = vec![Value::Integer(domain.0), Value::Text(model.to_string())];
        let mut n = 3usize;
        let actor_screen = search::actor_screen_on("e", actor, &mut params, &mut n);
        let rows = query_all(&self.conn, &lead_vectors_sql(&actor_screen), params).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let (Some(id), Some(dims), Some(blob)) =
                (cell_i64(r, 0), cell_i64(r, 1), cell_blob(r, 2))
            else {
                continue;
            };
            let vector = unpack_vector(&blob);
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
        let rows = query_all(
            &self.conn,
            CONTRADICTION_PAIRS_SCORED_SQL,
            vec![Value::Integer(domain.0), Value::Text(model.to_string())],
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
        let rows = query_all(
            &self.conn,
            CONTRADICTIONS_SQL,
            vec![
                Value::Integer(domain.0),
                Value::Text(model.to_string()),
                Value::Real(f64::from(min_score)),
            ],
        )
        .await?;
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
        let row = query_first(
            &self.conn,
            SCORED_PAIR_COUNT_SQL,
            vec![Value::Text(model.to_string())],
        )
        .await?;
        Ok(row.and_then(|r| cell_i64(&r, 0)).unwrap_or(0).max(0) as u64)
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
        let mut stmt = self
            .conn
            .prepare_read(OBSERVATION_VECTOR_PRESENT_SQL)
            .await?;
        for hash in hashes {
            let mut rows = stmt
                .query(vec![
                    Value::Text(model.to_string()),
                    Value::Text(hash.clone()),
                ])
                .await?;
            // Drained to the end so the statement completes before its reuse.
            while let Some(r) = rows.next().await? {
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
        let mut stmt = self.conn.prepare_read(OBSERVATION_VECTOR_SQL).await?;
        for wanted in hashes {
            let mut rows = stmt
                .query(vec![
                    Value::Text(model.to_string()),
                    Value::Text(wanted.clone()),
                ])
                .await?;
            let mut found = Vec::new();
            // Drained to the end so the statement completes before its reuse.
            while let Some(r) = rows.next().await? {
                found.push(r);
            }
            for r in found {
                let (Some(hash), Some(dims), Some(blob)) =
                    (cell_text(&r, 0), cell_i64(&r, 1), cell_blob(&r, 2))
                else {
                    continue;
                };
                let vector = unpack_vector(&blob);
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
        let rows = query_all(
            &self.conn,
            OBSERVATION_VECTOR_HASHES_SQL,
            vec![Value::Text(model.to_string())],
        )
        .await?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn parse_generation(&self, domain: DomainId) -> Result<u32> {
        let row = query_first(
            &self.conn,
            "SELECT parse_generation FROM domain WHERE id=?1",
            vec![Value::Integer(domain.0)],
        )
        .await?;
        Ok(row
            .and_then(|r| cell_i64(&r, 0))
            .map(|g| u32::try_from(g).unwrap_or(0))
            .unwrap_or(0))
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
        let row = query_first(
            &self.conn,
            "SELECT e.path, e.permalink, COALESCE(ec.content, ''), e.sha256, e.actor, \
             e.tombstone, e.id FROM engram e \
             LEFT JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.domain_id=?1 AND e.actor=?2 AND e.path=?3",
            vec![
                Value::Integer(domain.0),
                Value::Text(actor.to_string()),
                Value::Text(path.to_string()),
            ],
        )
        .await?;
        Ok(row.as_ref().map(stored_engram_from_row))
    }

    async fn overlay_entries(&self, domain: DomainId, actor: &str) -> Result<Vec<StoredEngram>> {
        if actor.is_empty() {
            return Ok(Vec::new());
        }
        // Unordered in SQL and sorted by path in Rust, for the reason
        // `all_engram_contents` spells out: this projection carries bodies, and
        // an `ORDER BY` would push every one of them through the sorter.
        let rows = query_all(
            &self.conn,
            "SELECT e.path, e.permalink, COALESCE(ec.content, ''), e.sha256, e.actor, \
             e.tombstone, e.id FROM engram e \
             LEFT JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.domain_id=?1 AND e.actor=?2",
            vec![Value::Integer(domain.0), Value::Text(actor.to_string())],
        )
        .await?;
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
        let row = query_first(
            &self.conn,
            FOLDER_HOLDS_OTHER_SQL,
            vec![
                Value::Integer(domain.0),
                Value::Text(low),
                Value::Text(high),
                Value::Text(except.to_string()),
            ],
        )
        .await?;
        Ok(row.is_some())
    }

    async fn overlay_paths(&self, domain: DomainId, actor: &str) -> Result<Vec<(String, bool)>> {
        if actor.is_empty() {
            return Ok(Vec::new());
        }
        let rows = query_all(
            &self.conn,
            "SELECT path, tombstone FROM engram WHERE domain_id=?1 AND actor=?2 ORDER BY path",
            vec![Value::Integer(domain.0), Value::Text(actor.to_string())],
        )
        .await?;
        Ok(rows
            .iter()
            .map(|row| {
                (
                    cell_text(row, 0).unwrap_or_default(),
                    cell_i64(row, 1).unwrap_or(0) != 0,
                )
            })
            .collect())
    }

    async fn overlay_counts(&self, domain: DomainId) -> Result<Vec<(String, u64)>> {
        let rows = query_all(
            &self.conn,
            "SELECT actor, count(*) FROM engram WHERE domain_id=?1 AND actor <> '' \
             GROUP BY actor",
            vec![Value::Integer(domain.0)],
        )
        .await?;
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
        // The active full-text path in this milestone is always the candidate
        // scan. `fts_native` records the probe outcome for diagnostics; when a
        // native search path is implemented it flips this to `Native`.
        let db_size = self
            .db_path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len());
        let _ = self.fts_native;
        Ok(StoreInfo {
            fts_mode: FtsMode::CandidateScan,
            schema_version: self.schema_version,
            db_path: self.db_path.clone(),
            db_key: None,
            db_size,
        })
    }

    async fn domain_stats(&self) -> Result<Vec<DomainStats>> {
        let rows = query_all(&self.conn, DOMAIN_STATS_SQL, vec![]).await?;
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
        let rows = query_all(&self.conn, "SELECT name FROM domain ORDER BY name", vec![]).await?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn domains_with_manifest(&self) -> Result<Vec<String>> {
        let rows = query_all(&self.conn, crate::store::DOMAINS_WITH_MANIFEST_SQL, vec![]).await?;
        let mut names: Vec<String> = rows.iter().filter_map(|r| cell_text(r, 0)).collect();
        names.sort();
        Ok(names)
    }

    async fn vocabulary(&self, domain: Option<&str>, actor: Option<&str>) -> Result<Vocabulary> {
        // Six grouped scans: engram tags, observation tags, observation
        // categories, relation types and the engram `type` and `status` columns.
        // When a domain is named each aggregate joins back to the owning
        // engram's domain by name, so an unknown name simply matches no rows and
        // the vocabulary comes back empty. The maps are merged and every vector
        // sorted in Rust (see `build_vocabulary`) so the order does not depend on
        // SQL's grouping.
        //
        // All six carry the same screen, and with no actor it is the base
        // predicate each of them always carried. The domain name binds first
        // when there is one, so the screen's own placeholder falls after it.
        let mut screen_params: Vec<Value> = Vec::new();
        let mut n = if domain.is_some() { 2usize } else { 1usize };
        let actor_screen = search::actor_screen_on("e", actor, &mut screen_params, &mut n);
        let dparam = || {
            let mut out = match domain {
                Some(d) => vec![Value::Text(d.to_string())],
                None => vec![],
            };
            out.extend(screen_params.iter().cloned());
            out
        };
        let decode = |rows: &[Row]| -> Vec<(String, i64)> {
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
             WHERE {actor_screen} AND d.name=?1 GROUP BY t.id"
            )
        } else {
            format!(
                "SELECT t.name, COUNT(*) FROM engram_tag et JOIN tag t ON t.id=et.tag_id \
             JOIN engram e ON e.id=et.engram_id \
             WHERE {actor_screen} GROUP BY t.id"
            )
        };
        let engram_tags = decode(&query_all(&self.conn, &engram_tag_sql, dparam()).await?);

        let obs_tag_sql = if domain.is_some() {
            format!(
                "SELECT t.name, COUNT(*) FROM observation_tag ot \
             JOIN tag t ON t.id=ot.tag_id \
             JOIN observation o ON o.id=ot.observation_id \
             JOIN engram e ON e.id=o.engram_id \
             JOIN domain d ON d.id=e.domain_id \
             WHERE {actor_screen} AND d.name=?1 GROUP BY t.id"
            )
        } else {
            format!(
                "SELECT t.name, COUNT(*) FROM observation_tag ot JOIN tag t ON t.id=ot.tag_id \
             JOIN observation o ON o.id=ot.observation_id \
             JOIN engram e ON e.id=o.engram_id \
             WHERE {actor_screen} GROUP BY t.id"
            )
        };
        let observation_tags = decode(&query_all(&self.conn, &obs_tag_sql, dparam()).await?);

        let category_sql = if domain.is_some() {
            format!(
                "SELECT o.category, COUNT(*) FROM observation o \
             JOIN engram e ON e.id=o.engram_id \
             JOIN domain d ON d.id=e.domain_id \
             WHERE {actor_screen} AND o.category <> '' AND d.name=?1 GROUP BY o.category"
            )
        } else {
            format!(
                "SELECT o.category, COUNT(*) FROM observation o \
             JOIN engram e ON e.id=o.engram_id \
             WHERE o.category <> '' AND {actor_screen} GROUP BY o.category"
            )
        };
        let categories = decode(&query_all(&self.conn, &category_sql, dparam()).await?);

        let rel_sql = if domain.is_some() {
            format!(
                "SELECT r.rel_type, COUNT(*) FROM relation r \
             JOIN domain d ON d.id=r.domain_id \
             JOIN engram e ON e.id=r.engram_id \
             WHERE d.name=?1 AND {actor_screen} GROUP BY r.rel_type"
            )
        } else {
            format!(
                "SELECT r.rel_type, COUNT(*) FROM relation r \
             JOIN engram e ON e.id=r.engram_id \
             WHERE {actor_screen} GROUP BY r.rel_type"
            )
        };
        let relation_types = decode(&query_all(&self.conn, &rel_sql, dparam()).await?);

        // The engram `type` and `status` columns, counted as stored: no folding
        // of `stable` and `current` and no retirement filter, because this
        // surface reports what the engrams are literally written in. The empty
        // guard matches the category scan; both columns default to `''`, and a
        // nameless entry would say nothing.
        let type_sql = if domain.is_some() {
            format!(
                "SELECT e.engram_type, COUNT(*) FROM engram e \
             JOIN domain d ON d.id=e.domain_id \
             WHERE {actor_screen} AND e.engram_type <> '' AND d.name=?1 GROUP BY e.engram_type"
            )
        } else {
            format!(
                "SELECT e.engram_type, COUNT(*) FROM engram e \
             WHERE {actor_screen} AND e.engram_type <> '' GROUP BY e.engram_type"
            )
        };
        let types = decode(&query_all(&self.conn, &type_sql, dparam()).await?);

        let status_sql = if domain.is_some() {
            format!(
                "SELECT e.status, COUNT(*) FROM engram e \
             JOIN domain d ON d.id=e.domain_id \
             WHERE {actor_screen} AND e.status <> '' AND d.name=?1 GROUP BY e.status"
            )
        } else {
            format!(
                "SELECT e.status, COUNT(*) FROM engram e \
             WHERE {actor_screen} AND e.status <> '' GROUP BY e.status"
            )
        };
        let statuses = decode(&query_all(&self.conn, &status_sql, dparam()).await?);

        // The last scan surfaces the derived tag aliases in effect. Scoped by
        // domain name like the counts; `build_vocabulary` dedupes and sorts.
        let alias_sql = if domain.is_some() {
            "SELECT DISTINCT ta.alias, ta.canonical FROM tag_alias ta \
             JOIN domain d ON d.id=ta.domain_id WHERE d.name=?1"
        } else {
            "SELECT DISTINCT ta.alias, ta.canonical FROM tag_alias ta"
        };
        // The alias scan names no engram, so it takes the domain name alone:
        // handing it the screen's placeholder would bind a parameter its text
        // never mentions.
        let dname = || match domain {
            Some(d) => vec![Value::Text(d.to_string())],
            None => vec![],
        };
        let aliases: Vec<(String, String)> = query_all(&self.conn, alias_sql, dname())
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
        let rows = query_all(
            &self.conn,
            "SELECT DISTINCT holder_instance_id FROM domain_lock WHERE holder_label=?1 AND heartbeat_at>=?2",
            vec![
                Value::Text(label.to_string()),
                Value::Text(stale_before.to_string()),
            ],
        )
        .await?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn own_labels(&self, instance_id: &str) -> Result<Vec<String>> {
        let rows = query_all(
            &self.conn,
            "SELECT holder_label FROM domain_lock WHERE holder_instance_id=?1 AND holder_label<>'' \
             UNION SELECT last_host_label FROM domain WHERE last_host_id=?1 AND last_host_label<>''",
            vec![Value::Text(instance_id.to_string())],
        )
        .await?;
        Ok(rows.iter().filter_map(|r| cell_text(r, 0)).collect())
    }

    async fn domain_host(&self, domain: DomainId) -> Result<Option<DomainHost>> {
        let row = query_first(&self.conn, DOMAIN_HOST_SQL, vec![Value::Integer(domain.0)]).await?;
        Ok(row.map(|r| domain_host_of(&r)))
    }

    async fn domain_host_held(&self, domain: DomainId) -> Result<Option<DomainHost>> {
        // One instance owns a Turso database, and its write transaction is
        // the only writer: nothing can claim in between.
        self.domain_host(domain).await
    }

    async fn automation_lease(
        &self,
        domain: DomainId,
        loop_kind: &str,
    ) -> Result<Option<AutomationLease>> {
        let row = query_first(
            &self.conn,
            AUTOMATION_LEASE_SQL,
            vec![Value::Integer(domain.0), Value::Text(loop_kind.to_string())],
        )
        .await?;
        row.map(|r| automation_lease_of(&r)).transpose()
    }

    async fn reflection_reconcile(
        &self,
        domain: DomainId,
        path: &str,
    ) -> Result<Option<ReflectionReconcile>> {
        let row = query_first(
            &self.conn,
            &format!("{RECONCILE_SELECT} WHERE domain_id=?1 AND path=?2"),
            vec![Value::Integer(domain.0), Value::Text(path.to_string())],
        )
        .await?;
        Ok(row.as_ref().and_then(reconcile_of))
    }

    async fn reflection_reconciles(&self, domain: DomainId) -> Result<Vec<ReflectionReconcile>> {
        let rows = query_all(
            &self.conn,
            &format!("{RECONCILE_SELECT} WHERE domain_id=?1 ORDER BY path"),
            vec![Value::Integer(domain.0)],
        )
        .await?;
        Ok(rows.iter().filter_map(reconcile_of).collect())
    }

    async fn reflection_dismissals(&self, domain: DomainId) -> Result<Vec<ReflectionDismissal>> {
        let rows = query_all(
            &self.conn,
            "SELECT folder, version, dismissed_by, dismissed_at FROM reflection_dismissal \
             WHERE domain_id=?1 ORDER BY folder",
            vec![Value::Integer(domain.0)],
        )
        .await?;
        Ok(rows
            .iter()
            .filter_map(|row| {
                Some(ReflectionDismissal {
                    folder: cell_text(row, 0)?,
                    version: cell_text(row, 1)?,
                    by: cell_text(row, 2)?,
                    at: cell_text(row, 3)?,
                })
            })
            .collect())
    }

    async fn reflection_covered(&self, domain: DomainId) -> Result<Vec<ReflectionCovered>> {
        let rows = query_all(
            &self.conn,
            "SELECT path, permalink, checksum FROM reflection_covered \
             WHERE domain_id=?1 ORDER BY path, permalink",
            vec![Value::Integer(domain.0)],
        )
        .await?;
        Ok(rows
            .iter()
            .filter_map(|row| {
                Some(ReflectionCovered {
                    path: cell_text(row, 0)?,
                    permalink: cell_text(row, 1)?,
                    checksum: cell_text(row, 2)?,
                })
            })
            .collect())
    }

    async fn reflection_disclosures(&self, domain: DomainId) -> Result<Vec<(String, String)>> {
        let rows = query_all(
            &self.conn,
            "SELECT path, records FROM reflection_disclosure WHERE domain_id=?1 ORDER BY path",
            vec![Value::Integer(domain.0)],
        )
        .await?;
        Ok(rows
            .iter()
            .filter_map(|r| Some((cell_text(r, 0)?, cell_text(r, 1)?)))
            .collect())
    }

    async fn automation_runs(
        &self,
        domain: DomainId,
        loop_kind: &str,
        limit: usize,
    ) -> Result<Vec<AutomationRun>> {
        let rows = query_all(
            &self.conn,
            "SELECT started_at, ended_at, runner, account, outcome, done, \"left\", \
             judgment_waiting, summary, pr_url, left_items, due_at_start, failure_kind, model_usage \
             FROM automation_run \
             WHERE domain_id=?1 AND loop_kind=?2 ORDER BY id DESC LIMIT ?3",
            vec![
                Value::Integer(domain.0),
                Value::Text(loop_kind.to_string()),
                Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)),
            ],
        )
        .await?;
        rows.iter().map(automation_run_of).collect()
    }

    async fn last_domain_host(&self, domain: DomainId) -> Result<Option<(String, String)>> {
        let row = query_first(
            &self.conn,
            "SELECT last_host_id, last_host_label FROM domain WHERE id=?1",
            vec![Value::Integer(domain.0)],
        )
        .await?;
        Ok(row.and_then(|r| {
            let id = cell_text(&r, 0)?;
            let label = cell_text(&r, 1)
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| id.clone());
            Some((id, label))
        }))
    }

    async fn label_taken(&self, label: &str, instance_id: &str) -> Result<bool> {
        let row = query_first(
            &self.conn,
            "SELECT EXISTS(SELECT 1 FROM domain_lock WHERE holder_label=?1 AND holder_instance_id<>?2) \
             OR EXISTS(SELECT 1 FROM domain WHERE last_host_label=?1 AND last_host_id<>?2)",
            vec![
                Value::Text(label.to_string()),
                Value::Text(instance_id.to_string()),
            ],
        )
        .await?;
        Ok(row.and_then(|r| cell_i64(&r, 0)).unwrap_or(0) != 0)
    }

    async fn host_move_text(&self, domain: DomainId) -> Result<Option<String>> {
        let row = query_first(&self.conn, HOST_MOVE_SQL, vec![Value::Integer(domain.0)]).await?;
        Ok(row.and_then(|r| cell_text(&r, 0)))
    }

    async fn get_asset(
        &self,
        table: AssetTable,
        domain: DomainId,
        path: &str,
    ) -> Result<Option<AttachmentRow>> {
        let row = query_first(
            &self.conn,
            asset_sql(table).get,
            vec![Value::Integer(domain.0), Value::Text(path.to_string())],
        )
        .await?;
        Ok(row.as_ref().map(attachment_from_row))
    }

    async fn list_assets(&self, table: AssetTable, domain: DomainId) -> Result<Vec<AttachmentRow>> {
        let rows = query_all(
            &self.conn,
            asset_sql(table).list,
            vec![Value::Integer(domain.0)],
        )
        .await?;
        Ok(rows.iter().map(attachment_from_row).collect())
    }

    async fn read_attachment_blob(&self, domain: DomainId, path: &str) -> Result<Option<Vec<u8>>> {
        let row = query_first(
            &self.conn,
            "SELECT b.content FROM attachment_blob b JOIN attachment a ON a.id=b.attachment_id \
             WHERE a.domain_id=?1 AND a.path=?2",
            vec![Value::Integer(domain.0), Value::Text(path.to_string())],
        )
        .await?;
        Ok(row.and_then(|r| match r.get_value(0) {
            Ok(Value::Blob(b)) => Some(b),
            _ => None,
        }))
    }

    async fn get_reflection(&self, domain: DomainId, path: &str) -> Result<Option<ReflectionRow>> {
        let row = query_first(
            &self.conn,
            "SELECT path, title, content, sha256, size, modified FROM reflection \
             WHERE domain_id=?1 AND path=?2",
            vec![Value::Integer(domain.0), Value::Text(path.to_string())],
        )
        .await?;
        Ok(row.as_ref().map(reflection_from_row))
    }

    async fn list_reflections(&self, domain: DomainId) -> Result<Vec<ReflectionRow>> {
        // TEXT sorts byte-wise here, the order the Postgres twin pins itself to
        // with an explicit `COLLATE "C"`.
        let rows = query_all(
            &self.conn,
            "SELECT path, title, content, sha256, size, modified FROM reflection \
             WHERE domain_id=?1 ORDER BY path",
            vec![Value::Integer(domain.0)],
        )
        .await?;
        Ok(rows.iter().map(reflection_from_row).collect())
    }

    async fn list_reflection_stamps(&self, domain: DomainId) -> Result<Vec<ReflectionStamp>> {
        let rows = query_all(
            &self.conn,
            REFLECTION_STAMPS_SQL,
            vec![Value::Integer(domain.0)],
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
        // Byte order, as `list_reflections` answers; sorted here so the
        // statement stays a plain seek of the domain's rows.
        stamps.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(stamps)
    }

    async fn reflection_vector_hits(
        &self,
        domain: DomainId,
        query: &[f32],
        model: &str,
    ) -> Result<Vec<SectionVector>> {
        let coverage = self.reflection_coverage(domain).await?;
        crate::rank::check_staleness(&coverage, model, query.len())?;
        let rows = query_all(
            &self.conn,
            REFLECTION_VECTOR_SQL,
            vec![
                Value::Blob(crate::store::pack_f32_le(query)),
                Value::Integer(domain.0),
                Value::Text(model.to_string()),
                Value::Integer(query.len() as i64),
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
impl Store for TursoStore {
    async fn upsert_domain(
        &self,
        name: &str,
        path: Option<&str>,
        kind: DomainKind,
    ) -> Result<DomainId> {
        // Virtual domains have no filesystem root; SQLite keeps `path NOT NULL`,
        // so an absent path stores the empty string and `kind` discriminates.
        let path = path.unwrap_or("");
        let kind = kind_str(kind);
        // Every sync of every domain comes through here, and almost every
        // time the row is already exactly this one. Read first and write
        // nothing then: an upsert that changes nothing still rewrites the
        // row and appends to the log, on every sync of an idle domain.
        // Two point reads, no subquery: turso backs a correlated subquery
        // with an ephemeral table, which creates a temporary directory.
        let existing = query_first(
            &self.conn,
            "SELECT id, path, kind FROM domain WHERE name=?1",
            vec![Value::Text(name.to_string())],
        )
        .await?;
        if let Some(r) = &existing
            && let Some(id) = cell_i64(r, 0)
            && cell_text(r, 1).as_deref() == Some(path)
            && cell_text(r, 2).as_deref() == Some(kind)
            && query_first(
                &self.conn,
                "SELECT 1 FROM domain_spelling WHERE spelling=?1",
                vec![Value::Text(name.to_string())],
            )
            .await?
            .is_some()
        {
            return Ok(DomainId(id));
        }
        self.conn
            .execute(
                // A new row is stamped with the current parser generation, so
                // a fresh index never reparses what it has only just parsed; an
                // existing row keeps the generation it has.
                "INSERT INTO domain(name, path, kind, parse_generation) VALUES(?1, ?2, ?3, ?4) \
                 ON CONFLICT(name) DO UPDATE SET path=excluded.path, kind=excluded.kind",
                vec![
                    Value::Text(name.to_string()),
                    Value::Text(path.to_string()),
                    Value::Text(kind.to_string()),
                    Value::Integer(i64::from(crystalline_core::PARSE_GENERATION)),
                ],
            )
            .await?;
        let id = scalar_i64(
            &self.conn,
            "SELECT id FROM domain WHERE name=?1",
            vec![Value::Text(name.to_string())],
        )
        .await?;
        // The row answers to its own name. A spelling another domain already
        // holds is left with it; the name table's refresh settles precedence.
        // No transaction of its own: a sync may already be inside one.
        self.conn
            .execute(
                "INSERT INTO domain_spelling(spelling, domain_id) VALUES(?1, ?2) \
                 ON CONFLICT(spelling) DO NOTHING",
                vec![Value::Text(name.to_string()), Value::Integer(id)],
            )
            .await?;
        Ok(DomainId(id))
    }

    async fn replace_domain_spellings(
        &self,
        spellings: &[(String, DomainId)],
    ) -> Result<Vec<String>> {
        let SpellingPlan { rows, scope } = spelling_plan(spellings)?;
        in_transaction(self, async {
            for id in &scope {
                let known = query_first(
                    &self.conn,
                    "SELECT id FROM domain WHERE id=?1",
                    vec![Value::Integer(id.0)],
                )
                .await?;
                if known.is_none() {
                    return Err(IndexError::Invalid(format!(
                        "no domain row has id {}; sync the domain before recording its spellings",
                        id.0
                    )));
                }
            }
            let before = self.domain_spellings().await?;
            // The listed domains' spellings go, all but each row's own name.
            for id in &scope {
                self.conn
                    .execute(
                        "DELETE FROM domain_spelling WHERE domain_id=?1 \
                         AND spelling <> (SELECT name FROM domain WHERE id=?1)",
                        vec![Value::Integer(id.0)],
                    )
                    .await?;
            }
            // The list, each spelling taken for its domain from whoever held it.
            for (spelling, id) in &rows {
                self.conn
                    .execute(
                        "INSERT INTO domain_spelling(spelling, domain_id) VALUES(?1, ?2) \
                         ON CONFLICT(spelling) DO UPDATE SET domain_id=excluded.domain_id",
                        vec![Value::Text(spelling.clone()), Value::Integer(id.0)],
                    )
                    .await?;
            }
            // Then every row's own name, last, so a local name wins over any
            // canonical name or alias on the same spelling - the list's or one
            // recorded earlier, by this instance or another.
            let displaced = query_all(
                &self.conn,
                "SELECT d.name, d.id FROM domain d WHERE NOT EXISTS \
                 (SELECT 1 FROM domain_spelling s WHERE s.spelling=d.name AND s.domain_id=d.id)",
                Vec::new(),
            )
            .await?;
            for r in &displaced {
                let (Some(name), Some(id)) = (cell_text(r, 0), cell_i64(r, 1)) else {
                    continue;
                };
                self.conn
                    .execute(
                        "INSERT INTO domain_spelling(spelling, domain_id) VALUES(?1, ?2) \
                         ON CONFLICT(spelling) DO UPDATE SET domain_id=excluded.domain_id",
                        vec![Value::Text(name), Value::Integer(id)],
                    )
                    .await?;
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
        let params: Vec<Value> = spellings.iter().map(|s| Value::Text(s.clone())).collect();
        // -- actor: all - a draft's reference named the spelling too, and binds
        // again through the actor's own resolve pass.
        in_transaction(self, async {
            let mut reset = 0;
            for table in ["relation", "link"] {
                reset += self
                    .conn
                    .execute(&reset_spelled_references_sql(table, &list), params.clone())
                    .await?;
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
        let params: Vec<Value> = spellings.iter().map(|s| Value::Text(s.clone())).collect();
        in_transaction(self, async {
            let mut bound = 0;
            for table in ["relation", "link"] {
                bound += self
                    .conn
                    .execute(
                        &resolve_spelled_references_sql(table, &list, REFERENCE_BASE_SCREEN),
                        params.clone(),
                    )
                    .await?;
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
            .map(|i| format!("lower(?{i})"))
            .collect::<Vec<_>>()
            .join(",");
        let mut params: Vec<Value> = vec![Value::Integer(domain.0)];
        params.extend(spellings.iter().map(|s| Value::Text(s.clone())));
        params.extend(targets.iter().map(|t| Value::Text(t.clone())));
        in_transaction(self, async {
            let mut counts: BTreeMap<i64, u64> = BTreeMap::new();
            for table in ["relation", "link"] {
                let rows = query_all(
                    &self.conn,
                    &count_references_to_sql(
                        table,
                        "?1",
                        &spelled,
                        &targeted,
                        REFERENCE_BASE_SCREEN,
                    ),
                    params.clone(),
                )
                .await?;
                for row in rows {
                    if let (Some(id), Some(n)) = (cell_i64(&row, 0), cell_i64(&row, 1)) {
                        *counts.entry(id).or_default() += n as u64;
                    }
                }
                self.conn
                    .execute(
                        &resolve_references_to_sql(
                            table,
                            "?1",
                            &spelled,
                            &targeted,
                            REFERENCE_BASE_SCREEN,
                        ),
                        params.clone(),
                    )
                    .await?;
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
            match (old_id, new_id) {
                (Some(_), Some(_)) => return Err(rename_onto_taken_row(old, new)),
                (Some(id), None) => {
                    self.conn
                        .execute(
                            "UPDATE domain SET name=?2 WHERE id=?1",
                            vec![Value::Integer(id.0), Value::Text(new.to_string())],
                        )
                        .await?;
                    // The old name stays an alias of the row, so every
                    // reference spelled with it keeps resolving; one another
                    // domain holds is left with that domain.
                    self.conn
                        .execute(
                            "INSERT INTO domain_spelling(spelling, domain_id) VALUES(?1, ?2) \
                             ON CONFLICT(spelling) DO NOTHING",
                            vec![Value::Text(old.to_string()), Value::Integer(id.0)],
                        )
                        .await?;
                    self.take_spelling_for_rename(new, id).await?;
                }
                // Renamed already: make sure the own name is in place, and
                // leave `old` alone - by now it may be an alias on purpose, or
                // it was never this row's name and must not become one.
                (None, Some(id)) => self.take_spelling_for_rename(new, id).await?,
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
            // -- actor: all - one actor's draft is content too, so any row of
            // any actor keeps the domain row.
            let id = query_first(
                &self.conn,
                "SELECT d.id FROM domain d WHERE d.name=?1 \
                 AND NOT EXISTS (SELECT 1 FROM engram e WHERE e.domain_id=d.id) \
                 AND NOT EXISTS (SELECT 1 FROM attachment a WHERE a.domain_id=d.id) \
                 AND NOT EXISTS (SELECT 1 FROM reflection r WHERE r.domain_id=d.id) \
                 AND NOT EXISTS (SELECT 1 FROM reflection_asset f WHERE f.domain_id=d.id)",
                vec![Value::Text(name.to_string())],
            )
            .await?
            .and_then(|r| cell_i64(&r, 0));
            let Some(id) = id else {
                return Ok(false);
            };
            // Foreign keys are not enforced here, so every table that names
            // the row is cleared by hand before the row itself.
            for sql in [
                "DELETE FROM domain_spelling WHERE domain_id=?1",
                // A chunk is not content, so it does not keep the row; it
                // goes with it (the funnel never leaves one without its page).
                "DELETE FROM reflection_chunk WHERE domain_id=?1",
                "DELETE FROM tag_alias WHERE domain_id=?1",
                "DELETE FROM domain_lock WHERE domain_id=?1",
                "DELETE FROM automation_lease WHERE domain_id=?1",
                "DELETE FROM automation_run WHERE domain_id=?1",
                "DELETE FROM reflection_disclosure WHERE domain_id=?1",
                "DELETE FROM reflection_reconcile WHERE domain_id=?1",
                "DELETE FROM reflection_covered WHERE domain_id=?1",
                "DELETE FROM reflection_dismissal WHERE domain_id=?1",
                "DELETE FROM relation WHERE domain_id=?1",
                "DELETE FROM link WHERE domain_id=?1",
                "DELETE FROM domain WHERE id=?1",
            ] {
                self.conn.execute(sql, vec![Value::Integer(id)]).await?;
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
        // Compare-and-swap: if a row exists at this path and the caller supplied
        // an expected sha that no longer matches the stored one, refuse. The
        // engine holds the transaction open around this, so the compare and the
        // subsequent write are one atomic unit. No row at all is an insert,
        // which nothing guards.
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
        // the domain row. Child rows first, then chunks, then the engram rows
        // themselves; attachment blobs before the attachment rows that own
        // them, and the bodies in `engram_content` before the engram rows they
        // hang off, which is written out rather than left to a cascade because
        // foreign keys are not enforced here. `upsert_domain` reuses the id for
        // a name it has seen, so anything left here would resurface as the next
        // registration's own.
        // -- actor: all - a domain's removal takes its drafts with it. Nothing
        // survives the domain they were drafts of, so these statements name
        // every actor's rows on purpose; the overlay journal is swept on the
        // same paths so the rows and their mirror go together.
        let did = vec![Value::Integer(domain.0)];
        for sql in [
            "DELETE FROM contradiction WHERE domain_id=?1",
            "DELETE FROM contradiction_pair WHERE domain_id=?1",
            "DELETE FROM observation_tag WHERE observation_id IN \
             (SELECT o.id FROM observation o JOIN engram e ON e.id=o.engram_id WHERE e.domain_id=?1)",
            "DELETE FROM engram_tag WHERE engram_id IN (SELECT id FROM engram WHERE domain_id=?1)",
            "DELETE FROM engram_meta_value WHERE engram_id IN (SELECT id FROM engram WHERE domain_id=?1)",
            "DELETE FROM chunk WHERE engram_id IN (SELECT id FROM engram WHERE domain_id=?1)",
            "DELETE FROM observation WHERE engram_id IN (SELECT id FROM engram WHERE domain_id=?1)",
            "DELETE FROM relation WHERE domain_id=?1",
            "DELETE FROM link WHERE domain_id=?1",
            // Every reference from another domain that named one of these
            // engrams goes back to pending before the rows go, in whatever
            // transaction the caller holds, as `delete_engram` does: a `to_id`
            // naming a row nobody holds would read as resolved forever.
            CLEAR_DOMAIN_UNBIND_INBOUND_LINKS_SQL,
            CLEAR_DOMAIN_UNBIND_INBOUND_RELATIONS_SQL,
            // -- actor: all - the bodies of every row about to go, named
            // through them since `engram_content` has no domain of its own.
            "DELETE FROM engram_content WHERE engram_id IN \
             (SELECT id FROM engram WHERE domain_id=?1)",
            "DELETE FROM engram WHERE domain_id=?1",
            "DELETE FROM tag_alias WHERE domain_id=?1",
            "DELETE FROM attachment_blob WHERE attachment_id IN \
             (SELECT id FROM attachment WHERE domain_id=?1)",
            "DELETE FROM attachment WHERE domain_id=?1",
            "DELETE FROM reflection_chunk WHERE domain_id=?1",
            "DELETE FROM reflection WHERE domain_id=?1",
            "DELETE FROM reflection_asset WHERE domain_id=?1",
            // Every spelling but the row's own name, which stays with the row.
            "DELETE FROM domain_spelling WHERE domain_id=?1 \
             AND spelling <> (SELECT name FROM domain WHERE id=?1)",
        ] {
            self.conn.execute(sql, did.clone()).await?;
        }
        Ok(())
    }

    async fn delete_engram(&self, domain: DomainId, path: &str) -> Result<()> {
        // Deletes the engram's chunks, so the coverage snapshot is now stale.
        let _coverage = self.invalidate_coverage();
        let id = query_first(
            &self.conn,
            // The base row at this path. A draft is dropped by its own
            // actor through `clear_overlay_entry`, never by the sync driver
            // noticing that a file left disk - the draft was never on disk.
            "SELECT id FROM engram WHERE domain_id=?1 AND path=?2 AND actor = ''",
            vec![Value::Integer(domain.0), Value::Text(path.to_string())],
        )
        .await?
        .and_then(|r| cell_i64(&r, 0));
        if let Some(id) = id {
            // The scores of every pair this engram is in. Here and in
            // `clear_domain` only, never in `delete_children`, which every
            // upsert runs: a full reindex would erase every score.
            for sql in [
                DELETE_ENGRAM_CONTRADICTIONS_SQL,
                DELETE_ENGRAM_CONTRADICTION_PAIRS_SQL,
            ] {
                self.conn.execute(sql, vec![Value::Integer(id)]).await?;
            }
            self.delete_children(id).await?;
            // Every reference that named this engram, from any domain and any
            // actor, goes back to pending in the same transaction: a `to_id`
            // naming a row nobody holds would read as resolved forever.
            for sql in [UNBIND_INBOUND_LINKS_SQL, UNBIND_INBOUND_RELATIONS_SQL] {
                self.conn.execute(sql, vec![Value::Integer(id)]).await?;
            }
            self.conn
                .execute(
                    "DELETE FROM chunk WHERE engram_id=?1",
                    vec![Value::Integer(id)],
                )
                .await?;
            self.conn
                .execute(
                    "DELETE FROM engram_content WHERE engram_id=?1",
                    vec![Value::Integer(id)],
                )
                .await?;
            // -- actor: all - the row is already named by its id, which the
            // base-scoped lookup above resolved.
            self.conn
                .execute("DELETE FROM engram WHERE id=?1", vec![Value::Integer(id)])
                .await?;
        }
        Ok(())
    }

    async fn rename_engram(&self, domain: DomainId, from: &str, to: &str) -> Result<()> {
        // The permalink follows the move only when it was path-derived, so an
        // explicit frontmatter permalink is preserved across a move.
        let old_slug = crystalline_core::slugify(from);
        let new_slug = crystalline_core::slugify(to);
        self.conn
            .execute(
                "UPDATE engram SET path=?1, \
                 permalink = CASE WHEN permalink=?2 THEN ?3 ELSE permalink END \
                 WHERE domain_id=?4 AND path=?5 AND actor = ''",
                vec![
                    Value::Text(to.to_string()),
                    Value::Text(old_slug),
                    Value::Text(new_slug),
                    Value::Integer(domain.0),
                    Value::Text(from.to_string()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn readdress_engram(
        &self,
        domain: DomainId,
        from: &str,
        to: &str,
        permalink: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "UPDATE engram SET path=?1, permalink=?2 \
                 WHERE domain_id=?3 AND path=?4 AND actor = ''",
                vec![
                    Value::Text(to.to_string()),
                    Value::Text(permalink.to_string()),
                    Value::Integer(domain.0),
                    Value::Text(from.to_string()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn resolve_pending_relations(&self, domain: DomainId) -> Result<u64> {
        if !self.resolve_pending_due("relation", domain).await? {
            return Ok(0);
        }
        let n = self
            .conn
            .execute(
                &resolve_pending_sql("relation"),
                vec![Value::Integer(domain.0)],
            )
            .await?;
        Ok(n)
    }

    async fn resolve_pending_links(&self, domain: DomainId) -> Result<u64> {
        // The wikilink twin of resolve_pending_relations over the `link` table,
        // matching by the same rule. Links carry no rel_type.
        if !self.resolve_pending_due("link", domain).await? {
            return Ok(0);
        }
        let n = self
            .conn
            .execute(&resolve_pending_sql("link"), vec![Value::Integer(domain.0)])
            .await?;
        Ok(n)
    }

    async fn reresolve_actor_references(&self, domain: DomainId, actor: &str) -> Result<u64> {
        if actor.is_empty() {
            return Err(IndexError::Constraint(
                "a reference pass over an actor's own rows must name that actor; the empty \
                 actor is the base row's own key"
                    .to_string(),
            ));
        }
        let mut bound = 0u64;
        for table in ["relation", "link"] {
            // What dangles is unbound. A `to_id` naming a row nobody holds any
            // more is the trace of a draft that went away, and the existence
            // probe deliberately asks about every actor's rows: whose the
            // vanished row was does not change that this one now points at
            // nothing.
            let dangling = format!(
                "UPDATE {table} SET to_id = NULL WHERE domain_id = ?1 AND to_id IS NOT NULL \
                 AND engram_id IN (SELECT id FROM engram WHERE domain_id = ?1 AND actor = ?2) \
                 AND NOT EXISTS (SELECT 1 FROM engram t WHERE t.id = {table}.to_id)"
            );
            self.conn
                .execute(
                    &dangling,
                    vec![Value::Integer(domain.0), Value::Text(actor.to_string())],
                )
                .await?;
            // Then what is pending is bound, in this actor's own view.
            let mut params = vec![Value::Integer(domain.0), Value::Text(actor.to_string())];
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
                 WHERE {table}.to_id IS NULL AND {table}.domain_id = ?1 \
                 AND {table}.engram_id IN (SELECT id FROM engram WHERE domain_id = ?1 AND actor = ?2) \
                 AND {view} IS NOT NULL"
            );
            bound += self.conn.execute(&sql, params).await?;
        }
        Ok(bound)
    }

    async fn replace_tag_aliases(
        &self,
        domain: DomainId,
        pairs: &[(String, String)],
    ) -> Result<bool> {
        // A map that already holds exactly these pairs is left alone, so the
        // refresh every sync runs writes nothing while the MANIFEST is
        // unchanged.
        let held = query_all(
            &self.conn,
            "SELECT alias, canonical FROM tag_alias WHERE domain_id=?1",
            vec![Value::Integer(domain.0)],
        )
        .await?;
        let held: std::collections::BTreeMap<String, String> = held
            .iter()
            .filter_map(|r| Some((cell_text(r, 0)?, cell_text(r, 1)?)))
            .collect();
        if held == crate::store::wanted_tag_aliases(pairs) {
            return Ok(false);
        }
        // Delete then re-insert: the map is fully derived from MANIFEST content,
        // so a change replaces the domain's rows wholesale and an empty slice
        // clears them. `INSERT OR IGNORE` drops a duplicate alias (the caller
        // already deduped first-wins, so this is belt and braces).
        self.conn
            .execute(
                "DELETE FROM tag_alias WHERE domain_id=?1",
                vec![Value::Integer(domain.0)],
            )
            .await?;
        for (alias, canonical) in pairs {
            self.conn
                .execute(
                    "INSERT OR IGNORE INTO tag_alias(domain_id, alias, canonical) VALUES(?1, ?2, ?3)",
                    vec![
                        Value::Integer(domain.0),
                        Value::Text(alias.clone()),
                        Value::Text(canonical.clone()),
                    ],
                )
                .await?;
        }
        Ok(true)
    }

    async fn replace_chunks(&self, engram_id: EngramId, chunks: &[NewChunk]) -> Result<()> {
        let eid = engram_id.0;
        // The set the engram already holds is left alone, vectors and all.
        let held = query_all(&self.conn, ENGRAM_CHUNKS_SQL, vec![Value::Integer(eid)]).await?;
        if already_stored(
            held.iter().map(|r| {
                let chunk = NewChunk {
                    seq: cell_i64(r, 0).unwrap_or(0),
                    text: cell_text(r, 1).unwrap_or_default(),
                    text_hash: cell_text(r, 2).unwrap_or_default(),
                };
                (chunk, cell_i64(r, 3).unwrap_or(0) != 0)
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
        // an edit only re-embeds the paragraphs that actually changed. The
        // fingerprint folds in the model id, so a chunk embedded by a different
        // model does not match and is left for re-embedding.
        let existing = query_all(
            &self.conn,
            "SELECT text_hash, model, dims, embedding FROM chunk WHERE engram_id=?1 AND embedding IS NOT NULL",
            vec![Value::Integer(eid)],
        )
        .await?;
        let mut carry: HashMap<String, (Value, Value, Vec<u8>)> = HashMap::new();
        for r in &existing {
            let Some(hash) = cell_text(r, 0) else {
                continue;
            };
            let model = match r.get_value(1) {
                Ok(Value::Text(s)) => Value::Text(s),
                _ => Value::Null,
            };
            let dims = match r.get_value(2) {
                Ok(Value::Integer(i)) => Value::Integer(i),
                _ => Value::Null,
            };
            let Ok(Value::Blob(emb)) = r.get_value(3) else {
                continue;
            };
            carry.insert(hash, (model, dims, emb));
        }

        self.conn
            .execute(
                "DELETE FROM chunk WHERE engram_id=?1",
                vec![Value::Integer(eid)],
            )
            .await?;

        // One 7-column multi-row insert for every chunk: a carry hit binds its
        // preserved model, dims and embedding, a miss binds NULL for all three
        // and leaves the chunk pending re-embedding.
        for batch in chunks.chunks(INSERT_CHUNK) {
            let mut params: Vec<Value> = Vec::with_capacity(batch.len() * 7);
            for c in batch {
                params.push(Value::Integer(eid));
                params.push(Value::Integer(c.seq));
                params.push(Value::Text(c.text.clone()));
                params.push(Value::Text(c.text_hash.clone()));
                match carry.get(&c.text_hash) {
                    Some((model, dims, emb)) => {
                        params.push(model.clone());
                        params.push(dims.clone());
                        params.push(Value::Blob(emb.clone()));
                    }
                    None => {
                        params.push(Value::Null);
                        params.push(Value::Null);
                        params.push(Value::Null);
                    }
                }
            }
            let sql = format!(
                "INSERT INTO chunk(engram_id, seq, text, text_hash, model, dims, embedding) VALUES {}",
                value_rows(7, batch.len(), None)
            );
            self.conn.execute(&sql, params).await?;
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
        // Validate the whole batch before opening the transaction so a bad row
        // never leaves earlier rows committed. The transaction then makes the
        // per-row updates all-or-nothing against a mid-batch database error,
        // mirroring `wipe`.
        for row in batch {
            if row.embedding.len() != row.dims {
                return Err(IndexError::Invalid(format!(
                    "embedding length {} does not match declared dims {}",
                    row.embedding.len(),
                    row.dims
                )));
            }
        }
        self.conn.execute("BEGIN", ()).await?;
        for row in batch {
            let mut bytes = Vec::with_capacity(row.embedding.len() * 4);
            for f in &row.embedding {
                bytes.extend_from_slice(&f.to_le_bytes());
            }
            if let Err(e) = self
                .conn
                .execute(
                    chunk_sql(table).store,
                    vec![
                        Value::Blob(bytes),
                        Value::Integer(row.dims as i64),
                        Value::Text(model.to_string()),
                        Value::Integer(row.chunk_id),
                    ],
                )
                .await
            {
                let _ = self.conn.execute("ROLLBACK", ()).await;
                return Err(e.into());
            }
        }
        self.conn.execute("COMMIT", ()).await?;
        Ok(())
    }

    async fn prune_embeddings_except_in(&self, table: ChunkTable, model: &str) -> Result<usize> {
        // Clears embeddings, so the coverage snapshot is now stale.
        let _coverage = self.invalidate_coverage();
        let n = self
            .conn
            .execute(chunk_sql(table).prune, vec![Value::Text(model.to_string())])
            .await?;
        Ok(n as usize)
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
            let key = vec![
                Value::Integer(pair.a.0),
                Value::Integer(pair.b.0),
                Value::Text(model.to_string()),
            ];
            self.conn
                .execute(DELETE_PAIR_CONTRADICTIONS_SQL, key.clone())
                .await?;
            self.conn
                .execute(DELETE_CONTRADICTION_PAIR_SQL, key)
                .await?;
            let stored = self
                .conn
                .execute(
                    INSERT_CONTRADICTION_PAIR_SQL,
                    vec![
                        Value::Integer(domain.0),
                        Value::Integer(pair.a.0),
                        Value::Integer(pair.b.0),
                        Value::Text(pair.checksum_a.clone()),
                        Value::Text(pair.checksum_b.clone()),
                        Value::Real(cosine),
                        Value::Text(model.to_string()),
                        Value::Text(scored_at.to_string()),
                    ],
                )
                .await?;
            // Either engram went while the pair was scored: nothing to keep.
            if stored == 0 {
                return Ok(());
            }
            for row in rows {
                self.conn
                    .execute(
                        "INSERT INTO contradiction (domain_id, engram_a, engram_b, line_a, line_b, hash_a, hash_b, model, score_ab, score_ba, similarity, period) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                        vec![
                            Value::Integer(domain.0),
                            Value::Integer(row.a.0),
                            Value::Integer(row.b.0),
                            Value::Integer(row.line_a as i64),
                            Value::Integer(row.line_b as i64),
                            Value::Text(row.hash_a.clone()),
                            Value::Text(row.hash_b.clone()),
                            Value::Text(model.to_string()),
                            Value::Real(f64::from(row.score_ab)),
                            Value::Real(f64::from(row.score_ba)),
                            Value::Real(f64::from(row.similarity)),
                            Value::Integer(i64::from(row.period)),
                        ],
                    )
                    .await?;
            }
            Ok(())
        })
        .await
    }

    async fn delete_contradiction_pair(&self, model: &str, a: EngramId, b: EngramId) -> Result<()> {
        in_transaction(self, async {
            let key = vec![
                Value::Integer(a.0),
                Value::Integer(b.0),
                Value::Text(model.to_string()),
            ];
            self.conn
                .execute(DELETE_PAIR_CONTRADICTIONS_SQL, key.clone())
                .await?;
            self.conn
                .execute(DELETE_CONTRADICTION_PAIR_SQL, key)
                .await?;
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
            for row in rows {
                self.conn
                    .execute(
                        "INSERT INTO observation_vector (model, hash, dims, vector) \
                         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(model, hash) DO NOTHING",
                        vec![
                            Value::Text(model.to_string()),
                            Value::Text(row.hash.clone()),
                            Value::Integer(row.vector.len() as i64),
                            Value::Blob(crate::store::pack_f32_le(&row.vector)),
                        ],
                    )
                    .await?;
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
            let mut gone = 0u64;
            for hash in hashes {
                gone += self
                    .conn
                    .execute(
                        DELETE_OBSERVATION_VECTOR_SQL,
                        vec![Value::Text(model.to_string()), Value::Text(hash.clone())],
                    )
                    .await?;
            }
            Ok(gone)
        })
        .await
    }

    async fn delete_observation_vectors_except(&self, model: &str) -> Result<u64> {
        Ok(self
            .conn
            .execute(
                DELETE_OBSERVATION_VECTORS_EXCEPT_SQL,
                vec![Value::Text(model.to_string())],
            )
            .await?)
    }

    async fn clear_observation_vectors(&self) -> Result<u64> {
        Ok(self.conn.execute(CLEAR_OBSERVATION_VECTORS_SQL, ()).await?)
    }

    async fn clear_contradictions(&self, domains: Option<&[DomainId]>) -> Result<()> {
        in_transaction(self, async {
            match domains {
                None => {
                    for sql in [
                        CLEAR_ALL_CONTRADICTIONS_SQL,
                        CLEAR_ALL_CONTRADICTION_PAIRS_SQL,
                    ] {
                        self.conn.execute(sql, ()).await?;
                    }
                }
                Some(ids) => {
                    for id in ids {
                        for sql in [
                            CLEAR_DOMAIN_CONTRADICTIONS_SQL,
                            CLEAR_DOMAIN_CONTRADICTION_PAIRS_SQL,
                        ] {
                            self.conn.execute(sql, vec![Value::Integer(id.0)]).await?;
                        }
                    }
                }
            }
            Ok(())
        })
        .await
    }

    /// A turso index is this process's own file: nobody else works on it.
    async fn try_work_claim(&self, _key: &str) -> Result<Option<WorkClaim>> {
        Ok(Some(WorkClaim::unshared()))
    }

    async fn wipe(&self) -> Result<()> {
        // No read connection runs while every row goes: each one waits until
        // the wipe is over and then sees the empty index.
        let _drained = match &self.readers {
            Some(readers) => Some(readers.drain().await?),
            None => None,
        };
        // Deletes every chunk, so the coverage snapshot is now stale.
        let _coverage = self.invalidate_coverage();
        self.conn.execute("BEGIN", ()).await?;
        for table in migrations::WIPE_TABLES {
            if let Err(e) = self.conn.execute(&format!("DELETE FROM {table}"), ()).await {
                let _ = self.conn.execute("ROLLBACK", ()).await;
                return Err(e.into());
            }
        }
        self.conn.execute("COMMIT", ()).await?;
        self.tag_cache.lock().unwrap().clear();
        // A wipe deletes every row, which is the biggest single write a store
        // sees; truncate the WAL back down rather than leaving it to grow
        // until the next natural checkpoint.
        self.truncate_wal().await?;
        Ok(())
    }

    /// A read connection inside a call keeps the WAL from being reset, and
    /// with searches running back to back one always is: measured, a full
    /// reindex of 20k engrams beside eight searchers left the WAL at 1.5 GiB
    /// per reindex and never reset it. So the checkpoint first waits for the
    /// calls in flight to end and holds new ones off (each call is one short
    /// read transaction), then truncates with no reader in the WAL. A busy
    /// answer after that is still no failure of the sync that asked; the next
    /// checkpoint tries again.
    async fn checkpoint_wal(&self) -> Result<()> {
        let _drained = match &self.readers {
            Some(readers) => Some(readers.drain().await?),
            None => None,
        };
        match self
            .conn
            .query_all("PRAGMA wal_checkpoint(TRUNCATE)", vec![])
            .await
        {
            Ok(_) => Ok(()),
            Err(turso::Error::Busy(e) | turso::Error::BusySnapshot(e))
                if self.readers.is_some() =>
            {
                tracing::debug!("the WAL checkpoint did not finish beside a reader: {e}");
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn record_sync(
        &self,
        domain: DomainId,
        when: &str,
        changed: bool,
        refresh_before: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                RECORD_SYNC_SQL,
                vec![
                    Value::Text(when.to_string()),
                    Value::Integer(domain.0),
                    Value::Integer(i64::from(changed)),
                    Value::Text(refresh_before.to_string()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn stamp_registered(&self, names: &[&str], when: &str) -> Result<()> {
        // `IN ()` is a syntax error, and an empty configuration is a legitimate
        // one, so stamping nothing touches no SQL at all.
        if names.is_empty() {
            return Ok(());
        }
        let mut params: Vec<Value> = vec![Value::Text(when.to_string())];
        let placeholders: Vec<String> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                params.push(Value::Text((*name).to_string()));
                format!("?{}", i + 2)
            })
            .collect();
        self.conn
            .execute(
                &format!(
                    "UPDATE domain SET last_registered=?1 WHERE name IN ({})",
                    placeholders.join(",")
                ),
                params,
            )
            .await?;
        Ok(())
    }

    async fn begin_rebuild(&self, domain: DomainId, when: &str, kind: RebuildKind) -> Result<()> {
        self.conn
            .execute(
                "UPDATE domain SET rebuild_started=?1, rebuild_kind=?2 WHERE id=?3",
                vec![
                    Value::Text(when.to_string()),
                    Value::Text(kind.as_str().to_string()),
                    Value::Integer(domain.0),
                ],
            )
            .await?;
        Ok(())
    }

    async fn end_rebuild(&self, domain: DomainId) -> Result<()> {
        self.conn
            .execute(
                "UPDATE domain SET rebuild_started=NULL, rebuild_kind=NULL WHERE id=?1",
                vec![Value::Integer(domain.0)],
            )
            .await?;
        Ok(())
    }

    async fn set_parse_generation(&self, domain: DomainId, generation: u32) -> Result<()> {
        self.conn
            .execute(
                "UPDATE domain SET parse_generation=?2 WHERE id=?1",
                vec![
                    Value::Integer(domain.0),
                    Value::Integer(i64::from(generation)),
                ],
            )
            .await?;
        Ok(())
    }

    fn set_aside_database(&self) -> Option<PathBuf> {
        self.set_aside.clone()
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
        let id = query_first(
            &self.conn,
            "SELECT id FROM engram WHERE domain_id=?1 AND actor=?2 AND path=?3",
            vec![
                Value::Integer(domain.0),
                Value::Text(actor.to_string()),
                Value::Text(path.to_string()),
            ],
        )
        .await?
        .and_then(|r| cell_i64(&r, 0));
        let Some(id) = id else {
            return Ok(false);
        };
        self.delete_children(id).await?;
        // Every reference that named this draft, from any domain, goes back
        // to pending in the same transaction, as `delete_engram` does for a
        // base row: a `to_id` naming a row nobody holds would read as
        // resolved forever. The author's own references in this domain are
        // bound again by the engine's re-resolve pass right after.
        for sql in [UNBIND_INBOUND_LINKS_SQL, UNBIND_INBOUND_RELATIONS_SQL] {
            self.conn.execute(sql, vec![Value::Integer(id)]).await?;
        }
        self.conn
            .execute(
                "DELETE FROM chunk WHERE engram_id=?1",
                vec![Value::Integer(id)],
            )
            .await?;
        self.conn
            .execute(
                "DELETE FROM engram_content WHERE engram_id=?1",
                vec![Value::Integer(id)],
            )
            .await?;
        // -- actor: by id - the row is already named by its id, which the
        // actor-scoped lookup above resolved, so this statement is inside that
        // actor's dimension without screening for it again. The census reads
        // each statement alone, and alone this one names no actor, so it says
        // here which of the two waivers it holds.
        self.conn
            .execute("DELETE FROM engram WHERE id=?1", vec![Value::Integer(id)])
            .await?;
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
        // One atomic upsert: insert when unheld, or take over when this instance
        // already holds it (a re-claim, refreshing the heartbeat), or when
        // `take_over` is set, or when the current heartbeat is older than
        // `stale_before`. The guarded `ON CONFLICT ... DO UPDATE ... WHERE` leaves
        // a live holder untouched; the re-read then tells us who holds it now.
        // Every claim that lands writes a new token, a re-claim included.
        let token = crate::store::claim_token(now);
        self.conn
            .execute(
                "INSERT INTO domain_lock(domain_id, holder_instance_id, holder_label, acquired_at, heartbeat_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(domain_id) DO UPDATE SET \
                 holder_instance_id=excluded.holder_instance_id, holder_label=excluded.holder_label, \
                 acquired_at=excluded.acquired_at, heartbeat_at=excluded.heartbeat_at \
                 WHERE domain_lock.holder_instance_id=excluded.holder_instance_id \
                    OR ?6 \
                    OR domain_lock.heartbeat_at < ?7",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(instance_id.to_string()),
                    Value::Text(label.to_string()),
                    Value::Text(token.clone()),
                    Value::Text(now.to_string()),
                    Value::Integer(if take_over { 1 } else { 0 }),
                    Value::Text(stale_before.to_string()),
                ],
            )
            .await?;
        match self.domain_host(domain).await? {
            Some(h) if h.instance_id == instance_id => Ok(HostClaim::Acquired { token: h.token }),
            Some(h) => Ok(HostClaim::HeldByOther(h)),
            None => Ok(HostClaim::Acquired { token }),
        }
    }

    async fn renew_domain_host(
        &self,
        domain: DomainId,
        instance_id: &str,
        label: &str,
        now: &str,
    ) -> Result<bool> {
        let n = self
            .conn
            .execute(
                "UPDATE domain_lock SET heartbeat_at=?1, \
                 holder_label=CASE WHEN ?4='' THEN holder_label ELSE ?4 END \
                 WHERE domain_id=?2 AND holder_instance_id=?3",
                vec![
                    Value::Text(now.to_string()),
                    Value::Integer(domain.0),
                    Value::Text(instance_id.to_string()),
                    Value::Text(label.to_string()),
                ],
            )
            .await?;
        Ok(n > 0)
    }

    async fn release_domain_host(
        &self,
        domain: DomainId,
        instance_id: &str,
        token: &str,
    ) -> Result<bool> {
        let n = self
            .conn
            .execute(
                "DELETE FROM domain_lock WHERE domain_id=?1 AND holder_instance_id=?2 AND acquired_at=?3",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(instance_id.to_string()),
                    Value::Text(token.to_string()),
                ],
            )
            .await?;
        Ok(n > 0)
    }

    async fn hand_back_domain_host(
        &self,
        domain: DomainId,
        instance_id: &str,
        token: &str,
        previous: &str,
    ) -> Result<bool> {
        let n = self
            .conn
            .execute(
                "UPDATE domain_lock SET acquired_at=?4 \
                 WHERE domain_id=?1 AND holder_instance_id=?2 AND acquired_at=?3",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(instance_id.to_string()),
                    Value::Text(token.to_string()),
                    Value::Text(previous.to_string()),
                ],
            )
            .await?;
        Ok(n > 0)
    }

    async fn take_automation_lease(
        &self,
        domain: DomainId,
        loop_kind: &str,
        holder: &LeaseHolder,
        now: &str,
        stale_before: &str,
    ) -> Result<LeaseClaim> {
        // One atomic upsert, the host lock's claim: insert when unheld, or
        // replace a row whose last renewal is older than `stale_before`. A
        // fresh row is left untouched, whoever asks; the re-read then tells
        // whose token the row carries. One instance owns a Turso database,
        // so the row read before the claim is the row a landed claim
        // replaced.
        let token = crate::store::claim_token(now);
        let before = self.automation_lease(domain, loop_kind).await?;
        self.conn
            .execute(
                "INSERT INTO automation_lease(domain_id, loop_kind, instance_id, account, runner, \
                 token, taken_at, renewed_at, unshared_at_start, due_at_start) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9) \
                 ON CONFLICT(domain_id, loop_kind) DO UPDATE SET \
                 instance_id=excluded.instance_id, account=excluded.account, runner=excluded.runner, \
                 token=excluded.token, taken_at=excluded.taken_at, renewed_at=excluded.renewed_at, \
                 unshared_at_start=excluded.unshared_at_start, due_at_start=excluded.due_at_start, \
                 pr_url=NULL, written='[]' \
                 WHERE automation_lease.renewed_at < ?10",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(loop_kind.to_string()),
                    Value::Text(holder.instance_id.clone()),
                    opt_text(&holder.account),
                    Value::Text(holder.runner.clone()),
                    Value::Text(token.clone()),
                    Value::Text(now.to_string()),
                    Value::Text(serde_json::to_string(&holder.unshared_at_start)?),
                    Value::Text(serde_json::to_string(&holder.due_at_start)?),
                    Value::Text(stale_before.to_string()),
                ],
            )
            .await?;
        match self.automation_lease(domain, loop_kind).await? {
            Some(lease) if lease.token != token => Ok(LeaseClaim::Held(lease)),
            _ => Ok(LeaseClaim::Acquired {
                token,
                replaced: before,
            }),
        }
    }

    async fn set_automation_pr_url(
        &self,
        domain: DomainId,
        loop_kind: &str,
        token: &str,
        pr_url: &str,
    ) -> Result<bool> {
        let n = self
            .conn
            .execute(
                "UPDATE automation_lease SET pr_url=?4 \
                 WHERE domain_id=?1 AND loop_kind=?2 AND token=?3",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(loop_kind.to_string()),
                    Value::Text(token.to_string()),
                    Value::Text(pr_url.to_string()),
                ],
            )
            .await?;
        Ok(n > 0)
    }

    async fn note_automation_written(
        &self,
        domain: DomainId,
        account: &str,
        only: Option<&str>,
        paths: &[crate::store::WrittenPath],
    ) -> Result<u64> {
        // One process owns a Turso database and the engine serializes its
        // store calls, so a read and a token-guarded write of each lease
        // cannot interleave with another note.
        let mut noted = 0;
        for loop_kind in ["reflect", "evolve"] {
            if only.is_some_and(|only| only != loop_kind) {
                continue;
            }
            let Some(lease) = self.automation_lease(domain, loop_kind).await? else {
                continue;
            };
            if lease.holder.account.as_deref() != Some(account) {
                continue;
            }
            // What the row holds, less the checksums this note replaces.
            let kept: Vec<crate::store::WrittenPath> = lease
                .written
                .into_iter()
                .filter(|path| !paths.iter().any(|noted| noted.path == *path))
                .map(|path| crate::store::WrittenPath {
                    checksum: lease
                        .written_checksums
                        .iter()
                        .find(|known| known.path == path)
                        .map(|known| known.checksum.clone()),
                    path,
                })
                .collect();
            let mut written = crate::store::written_entries(&kept);
            for entry in crate::store::written_entries(paths) {
                if !written.contains(&entry) {
                    written.push(entry);
                }
            }
            let n = self
                .conn
                .execute(
                    "UPDATE automation_lease SET written=?4 \
                     WHERE domain_id=?1 AND loop_kind=?2 AND token=?3",
                    vec![
                        Value::Integer(domain.0),
                        Value::Text(loop_kind.to_string()),
                        Value::Text(lease.token.clone()),
                        Value::Text(serde_json::to_string(&written)?),
                    ],
                )
                .await?;
            noted += n;
        }
        Ok(noted)
    }

    async fn renew_automation_lease(
        &self,
        domain: DomainId,
        loop_kind: &str,
        token: &str,
        now: &str,
    ) -> Result<bool> {
        let n = self
            .conn
            .execute(
                "UPDATE automation_lease SET renewed_at=?4 \
                 WHERE domain_id=?1 AND loop_kind=?2 AND token=?3",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(loop_kind.to_string()),
                    Value::Text(token.to_string()),
                    Value::Text(now.to_string()),
                ],
            )
            .await?;
        Ok(n > 0)
    }

    async fn release_automation_lease(
        &self,
        domain: DomainId,
        loop_kind: &str,
        token: &str,
    ) -> Result<Option<AutomationLease>> {
        // One process owns a Turso database: the row read here is the row
        // the token-guarded delete removes.
        let Some(lease) = self.automation_lease(domain, loop_kind).await? else {
            return Ok(None);
        };
        if lease.token != token {
            return Ok(None);
        }
        let n = self
            .conn
            .execute(
                "DELETE FROM automation_lease WHERE domain_id=?1 AND loop_kind=?2 AND token=?3",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(loop_kind.to_string()),
                    Value::Text(token.to_string()),
                ],
            )
            .await?;
        Ok((n > 0).then_some(lease))
    }

    async fn record_automation_run(
        &self,
        domain: DomainId,
        loop_kind: &str,
        run: &AutomationRun,
        keep: usize,
    ) -> Result<()> {
        let count = |n: u64| Value::Integer(i64::try_from(n).unwrap_or(i64::MAX));
        let left_items = serde_json::to_string(&run.left_items)?;
        let due_at_start = serde_json::to_string(&run.due_at_start)?;
        self.conn
            .execute(
                "INSERT INTO automation_run(domain_id, loop_kind, started_at, ended_at, runner, \
                 account, outcome, done, \"left\", judgment_waiting, summary, pr_url, left_items, \
                 due_at_start, failure_kind, model_usage) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(loop_kind.to_string()),
                    Value::Text(run.started_at.clone()),
                    Value::Text(run.ended_at.clone()),
                    Value::Text(run.runner.clone()),
                    opt_text(&run.account),
                    Value::Text(run.outcome.clone()),
                    count(run.done),
                    count(run.left),
                    count(run.judgment_waiting),
                    Value::Text(run.summary.clone()),
                    opt_text(&run.pr_url),
                    Value::Text(left_items),
                    Value::Text(due_at_start),
                    opt_text(&run.failure_kind),
                    opt_text(&usage_to_cell(&run.usage)?),
                ],
            )
            .await?;
        // The newest `keep` by id stay; the id grows with every insert. Not
        // one transaction: a prune that does not land is done by the next.
        self.conn
            .execute(
                "DELETE FROM automation_run WHERE domain_id=?1 AND loop_kind=?2 AND id <= \
                 COALESCE((SELECT id FROM automation_run WHERE domain_id=?1 AND loop_kind=?2 \
                 ORDER BY id DESC LIMIT 1 OFFSET ?3), -1)",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(loop_kind.to_string()),
                    Value::Integer(i64::try_from(keep).unwrap_or(i64::MAX)),
                ],
            )
            .await?;
        Ok(())
    }

    async fn set_reflection_reconcile(
        &self,
        domain: DomainId,
        state: &ReflectionReconcile,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO reflection_reconcile \
                 (domain_id, path, last_reconciled, outcome, pact_hash, version) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(domain_id, path) DO UPDATE SET \
                 last_reconciled=excluded.last_reconciled, outcome=excluded.outcome, \
                 pact_hash=excluded.pact_hash, version=excluded.version",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(state.path.clone()),
                    Value::Text(state.last_reconciled.clone()),
                    Value::Text(state.outcome.clone()),
                    Value::Text(state.pact_hash.clone()),
                    Value::Text(state.version.clone()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn set_reflection_dismissal(
        &self,
        domain: DomainId,
        dismissal: &ReflectionDismissal,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO reflection_dismissal \
                 (domain_id, folder, version, dismissed_by, dismissed_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(domain_id, folder) DO UPDATE SET \
                 version=excluded.version, dismissed_by=excluded.dismissed_by, \
                 dismissed_at=excluded.dismissed_at",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(dismissal.folder.clone()),
                    Value::Text(dismissal.version.clone()),
                    Value::Text(dismissal.by.clone()),
                    Value::Text(dismissal.at.clone()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn delete_reflection_dismissal(&self, domain: DomainId, folder: &str) -> Result<bool> {
        let gone = self
            .conn
            .execute(
                "DELETE FROM reflection_dismissal WHERE domain_id=?1 AND folder=?2",
                vec![Value::Integer(domain.0), Value::Text(folder.to_string())],
            )
            .await?;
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
        let changed = self
            .conn
            .execute(
                "UPDATE reflection_reconcile SET pact_hash=?5 \
                 WHERE domain_id=?1 AND path=?2 AND pact_hash=?3 AND last_reconciled=?4",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(path.to_string()),
                    Value::Text(seen_hash.to_string()),
                    Value::Text(seen_at.to_string()),
                    Value::Text(hash.to_string()),
                ],
            )
            .await?;
        Ok(changed > 0)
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
        let key = vec![
            Value::Integer(domain.0),
            Value::Text(from.to_string()),
            Value::Text(to.to_string()),
        ];
        // The target's state goes only when there is one to take its place.
        self.conn
            .execute(
                "DELETE FROM reflection_reconcile WHERE domain_id=?1 AND path=?3 \
                 AND EXISTS (SELECT 1 FROM reflection_reconcile \
                 WHERE domain_id=?1 AND path=?2)",
                key.clone(),
            )
            .await?;
        self.conn
            .execute(
                "UPDATE reflection_reconcile SET path=?3 WHERE domain_id=?1 AND path=?2",
                key.clone(),
            )
            .await?;
        self.conn
            .execute(
                "DELETE FROM reflection_covered WHERE domain_id=?1 AND path=?3",
                key.clone(),
            )
            .await?;
        self.conn
            .execute(
                "UPDATE reflection_covered SET path=?3 WHERE domain_id=?1 AND path=?2",
                key,
            )
            .await?;
        Ok(())
    }

    async fn update_reflection_covered(
        &self,
        domain: DomainId,
        path: &str,
        add: &[(String, String)],
        remove: &[String],
    ) -> Result<()> {
        for (permalink, checksum) in add {
            self.conn
                .execute(
                    "INSERT INTO reflection_covered (domain_id, path, permalink, checksum) \
                     VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT(domain_id, path, permalink) DO UPDATE SET \
                     checksum=excluded.checksum",
                    vec![
                        Value::Integer(domain.0),
                        Value::Text(path.to_string()),
                        Value::Text(permalink.clone()),
                        Value::Text(checksum.clone()),
                    ],
                )
                .await?;
        }
        for permalink in remove {
            self.conn
                .execute(
                    "DELETE FROM reflection_covered \
                     WHERE domain_id=?1 AND path=?2 AND permalink=?3",
                    vec![
                        Value::Integer(domain.0),
                        Value::Text(path.to_string()),
                        Value::Text(permalink.clone()),
                    ],
                )
                .await?;
        }
        Ok(())
    }

    async fn set_reflection_disclosures(
        &self,
        domain: DomainId,
        path: &str,
        records: Option<&str>,
    ) -> Result<()> {
        match records {
            Some(records) => {
                self.conn
                    .execute(
                        "INSERT INTO reflection_disclosure (domain_id, path, records) \
                         VALUES (?1, ?2, ?3) \
                         ON CONFLICT(domain_id, path) DO UPDATE SET records=excluded.records",
                        vec![
                            Value::Integer(domain.0),
                            Value::Text(path.to_string()),
                            Value::Text(records.to_string()),
                        ],
                    )
                    .await?;
            }
            None => {
                self.conn
                    .execute(
                        "DELETE FROM reflection_disclosure WHERE domain_id=?1 AND path=?2",
                        vec![Value::Integer(domain.0), Value::Text(path.to_string())],
                    )
                    .await?;
            }
        }
        Ok(())
    }

    async fn swap_host_move(
        &self,
        domain: DomainId,
        expected: Option<&str>,
        next: Option<&HostMove>,
    ) -> Result<bool> {
        if self.host_move_text(domain).await?.as_deref() != expected {
            return Ok(false);
        }
        self.set_host_move(domain, next).await?;
        Ok(true)
    }

    async fn set_last_domain_host(
        &self,
        domain: DomainId,
        instance_id: &str,
        label: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "UPDATE domain SET last_host_id=?1, last_host_label=?2 WHERE id=?3",
                vec![
                    Value::Text(instance_id.to_string()),
                    Value::Text(label.to_string()),
                    Value::Integer(domain.0),
                ],
            )
            .await?;
        Ok(())
    }

    async fn end_rebuild_stamped(&self, domain: DomainId, started: &str) -> Result<()> {
        self.conn
            .execute(
                "UPDATE domain SET rebuild_started=NULL, rebuild_kind=NULL WHERE id=?1 AND rebuild_started=?2",
                vec![Value::Integer(domain.0), Value::Text(started.to_string())],
            )
            .await?;
        Ok(())
    }

    async fn set_host_move(&self, domain: DomainId, host_move: Option<&HostMove>) -> Result<()> {
        let text = host_move.map(crate::store::host_move_text);
        self.conn
            .execute(
                "UPDATE domain SET host_move=?1 WHERE id=?2",
                vec![opt_text(&text), Value::Integer(domain.0)],
            )
            .await?;
        Ok(())
    }

    async fn upsert_asset(
        &self,
        table: AssetTable,
        domain: DomainId,
        row: &AttachmentRow,
    ) -> Result<()> {
        self.conn
            .execute(
                asset_sql(table).upsert,
                vec![
                    Value::Integer(domain.0),
                    Value::Text(row.path.clone()),
                    Value::Text(row.sha256.clone()),
                    Value::Text(row.mime.clone()),
                    Value::Integer(row.size as i64),
                    Value::Text(row.modified.clone()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn delete_asset(&self, table: AssetTable, domain: DomainId, path: &str) -> Result<bool> {
        let sql = asset_sql(table);
        let key = vec![Value::Integer(domain.0), Value::Text(path.to_string())];
        // The blob goes first and by hand: this connection does not enable
        // `PRAGMA foreign_keys`, so the declared cascade would not fire and the
        // blob would outlive its row.
        if let Some(blobs) = sql.delete_blobs {
            self.conn.execute(blobs, key.clone()).await?;
        }
        let n = self.conn.execute(sql.delete, key).await?;
        Ok(n > 0)
    }

    async fn write_attachment_blob(
        &self,
        domain: DomainId,
        path: &str,
        bytes: &[u8],
    ) -> Result<()> {
        let id = attachment_id(&self.conn, domain, path).await?;
        self.conn
            .execute(
                "INSERT INTO attachment_blob(attachment_id, content) VALUES(?1, ?2) \
                 ON CONFLICT(attachment_id) DO UPDATE SET content=excluded.content",
                vec![Value::Integer(id), Value::Blob(bytes.to_vec())],
            )
            .await?;
        Ok(())
    }

    async fn upsert_reflection(&self, domain: DomainId, row: &ReflectionRow) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO reflection(domain_id, path, title, content, sha256, size, modified) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(domain_id, path) DO UPDATE SET \
                     title=excluded.title, content=excluded.content, sha256=excluded.sha256, \
                     size=excluded.size, modified=excluded.modified",
                vec![
                    Value::Integer(domain.0),
                    Value::Text(row.path.clone()),
                    Value::Text(row.title.clone()),
                    Value::Text(row.content.clone()),
                    Value::Text(row.sha256.clone()),
                    Value::Integer(row.size as i64),
                    Value::Text(row.modified.clone()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn delete_reflection(&self, domain: DomainId, path: &str) -> Result<bool> {
        // Takes the page's chunks too (R53), so the coverage snapshot is now
        // stale.
        let _coverage = self.invalidate_coverage();
        let key = vec![Value::Integer(domain.0), Value::Text(path.to_string())];
        self.conn
            .execute(
                "DELETE FROM reflection_chunk WHERE domain_id=?1 AND path=?2",
                key.clone(),
            )
            .await?;
        self.conn
            .execute(
                "DELETE FROM reflection_reconcile WHERE domain_id=?1 AND path=?2",
                key.clone(),
            )
            .await?;
        self.conn
            .execute(
                "DELETE FROM reflection_covered WHERE domain_id=?1 AND path=?2",
                key.clone(),
            )
            .await?;
        let n = self
            .conn
            .execute("DELETE FROM reflection WHERE domain_id=?1 AND path=?2", key)
            .await?;
        Ok(n > 0)
    }

    async fn replace_reflection_chunks(
        &self,
        domain: DomainId,
        path: &str,
        chunks: &[NewReflectionChunk],
    ) -> Result<()> {
        let key = vec![Value::Integer(domain.0), Value::Text(path.to_string())];
        // The set the page already holds is left alone, vectors and all.
        let held = query_all(&self.conn, REFLECTION_CHUNKS_SQL, key.clone()).await?;
        if already_stored(
            held.iter().map(|r| {
                (
                    reflection_chunk_from_row(r),
                    cell_i64(r, 6).unwrap_or(0) != 0,
                )
            }),
            chunks,
            |chunk| &chunk.chunk.text_hash,
        ) {
            return Ok(());
        }
        // Deletes and reinserts this page's chunks, so the coverage snapshot
        // is now stale.
        let _coverage = self.invalidate_coverage();
        // Carry over the vector of any chunk whose fingerprint is unchanged, as
        // `replace_chunks` does within an engram, so an edit re-embeds only the
        // sections that changed and a provenance-only write keeps them all.
        let existing = query_all(
            &self.conn,
            "SELECT text_hash, model, dims, embedding FROM reflection_chunk \
             WHERE domain_id=?1 AND path=?2 AND embedding IS NOT NULL",
            key.clone(),
        )
        .await?;
        let mut carry: HashMap<String, (Value, Value, Vec<u8>)> = HashMap::new();
        for r in &existing {
            let Some(hash) = cell_text(r, 0) else {
                continue;
            };
            let model = match r.get_value(1) {
                Ok(Value::Text(s)) => Value::Text(s),
                _ => Value::Null,
            };
            let dims = match r.get_value(2) {
                Ok(Value::Integer(i)) => Value::Integer(i),
                _ => Value::Null,
            };
            let Ok(Value::Blob(emb)) = r.get_value(3) else {
                continue;
            };
            carry.insert(hash, (model, dims, emb));
        }

        self.conn
            .execute(
                "DELETE FROM reflection_chunk WHERE domain_id=?1 AND path=?2",
                key,
            )
            .await?;

        // One 11-column multi-row insert per batch: a carry hit binds its
        // preserved model, dims and embedding, a miss binds NULL for all three
        // and leaves the chunk pending embedding.
        for batch in chunks.chunks(REFLECTION_INSERT_CHUNK) {
            let mut params: Vec<Value> = Vec::with_capacity(batch.len() * 11);
            for c in batch {
                params.push(Value::Integer(domain.0));
                params.push(Value::Text(path.to_string()));
                params.push(Value::Integer(c.chunk.seq));
                params.push(Value::Integer(c.section_ord));
                params.push(match &c.section {
                    Some(id) => Value::Text(id.clone()),
                    None => Value::Null,
                });
                params.push(Value::Text(c.heading.clone()));
                params.push(Value::Text(c.chunk.text.clone()));
                params.push(Value::Text(c.chunk.text_hash.clone()));
                match carry.get(&c.chunk.text_hash) {
                    Some((model, dims, emb)) => {
                        params.push(model.clone());
                        params.push(dims.clone());
                        params.push(Value::Blob(emb.clone()));
                    }
                    None => {
                        params.push(Value::Null);
                        params.push(Value::Null);
                        params.push(Value::Null);
                    }
                }
            }
            let sql = format!(
                "INSERT INTO reflection_chunk(domain_id, path, seq, section_ord, section, heading, \
                 text, text_hash, model, dims, embedding) VALUES {}",
                value_rows(11, batch.len(), None)
            );
            self.conn.execute(&sql, params).await?;
        }
        Ok(())
    }

    async fn begin(&self) -> Result<Tx<'_>> {
        // A transaction a dropped `Tx` gave up is rolled back here (the
        // connection settles it before any statement); one still open
        // without that mark belongs to a live `Tx`.
        self.conn.settle_abandoned().await;
        if !self.conn.is_autocommit() {
            return Err(IndexError::db("a transaction is already open"));
        }
        let used = metrics::pool_use(Pool::Write, DbSystem::Turso);
        self.conn.execute("BEGIN", ()).await?;
        self.coverage.began();
        crate::reader::txn::opened();
        Ok(Tx::new(self, Some(used)))
    }

    async fn commit_open(&self, _: TxKey) -> Result<()> {
        let committed = self.conn.execute("COMMIT", ()).await;
        // A refused COMMIT can leave the transaction open: the caller rolls
        // it back, and that ends it.
        if committed.is_ok() || self.conn.is_autocommit() {
            self.coverage.ended(false);
            crate::reader::txn::closed();
        }
        committed?;
        Ok(())
    }

    async fn rollback_open(&self, _: TxKey) -> Result<()> {
        // A rollback reverts any chunk mutation made in the transaction, so a
        // snapshot recomputed mid-transaction must not survive it.
        let rolled_back = self.conn.execute("ROLLBACK", ()).await;
        self.coverage.ended(true);
        crate::reader::txn::closed();
        rolled_back?;
        Ok(())
    }

    fn abandon(&self, _: TxKey) {
        // One connection serves every writer, so no statement may run on it
        // in the background: the connection rolls the transaction back
        // before its next statement.
        self.conn.mark_abandoned();
        self.coverage.ended(true);
        crate::reader::txn::closed();
    }

    fn read_pool(&self) -> Option<Arc<dyn ReadStore>> {
        self.readers
            .clone()
            .map(|readers| readers as Arc<dyn ReadStore>)
    }
}

/// The text a refused temp directory reaches a caller as, through
/// `IndexError::from`.
fn tempdir_refusal_text() -> &'static str {
    static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TEXT.get_or_init(|| {
        IndexError::from(turso::Error::IoError(
            std::io::ErrorKind::PermissionDenied,
            "tempdir",
        ))
        .to_string()
    })
}

/// A read connection: one read transaction per call, and one more run of the
/// whole call when the engine refused a temp directory (the read transaction
/// may be gone then, so the statement alone cannot run again; a read is
/// idempotent, so the call can).
#[async_trait]
impl ReaderBackend for TursoStore {
    async fn open_read(&self) -> Result<()> {
        if let Some(seen) = &self.reader_generation {
            seen.store(self.coverage.generation(), Ordering::Release);
        }
        // A read transaction an earlier call left open (it was cut off by a
        // panic) is ended first: a new one would be refused inside it.
        if !self.conn.is_autocommit() {
            let _ = self.conn.execute("ROLLBACK", ()).await;
        }
        self.conn.execute("BEGIN", ()).await?;
        Ok(())
    }

    async fn close_read(&self, ok: bool) {
        if self.conn.is_autocommit() {
            return;
        }
        let end = if ok { "COMMIT" } else { "ROLLBACK" };
        if let Err(e) = self.conn.execute(end, ()).await {
            tracing::debug!("a read transaction did not end cleanly ({end}): {e}");
            if !self.conn.is_autocommit() {
                let _ = self.conn.execute("ROLLBACK", ()).await;
            }
        }
    }

    fn retryable(&self, err: &IndexError) -> bool {
        err.to_string() == tempdir_refusal_text()
    }

    /// Roll back a read transaction a cut-off call left open. turso steps a
    /// statement on the calling thread, so the `ROLLBACK` is done after one
    /// poll; a read transaction never waits on a lock to end. Left open, it
    /// would keep the WAL from being reset after the pool lets a checkpoint
    /// run, until the slot served its next call.
    fn abandon_read(&self) {
        if self.conn.is_autocommit() {
            return;
        }
        let mut rollback = std::pin::pin!(self.conn.execute("ROLLBACK", ()));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match rollback.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(Ok(_)) => {}
            std::task::Poll::Ready(Err(e)) => {
                tracing::warn!("a cut-off read did not roll back: {e}");
            }
            std::task::Poll::Pending => {
                tracing::warn!("a cut-off read did not roll back at once");
            }
        }
    }

    fn blocking(&self) -> bool {
        true
    }

    fn system(&self) -> DbSystem {
        DbSystem::Turso
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::store::{FileStamp, ObservationRecord};

    /// The reflection vector statement compares the query only with vectors
    /// of its own width: a chunk of the active model stored at another width
    /// is left out, not handed to the distance function. Run against the
    /// statement itself, because `reflection_vector_hits` refuses such a
    /// domain at its staleness gate before the statement runs, so the width
    /// predicate is the statement's own guard.
    #[tokio::test]
    async fn the_reflection_vector_statement_reads_one_width() {
        let store = TursoStore::open_in_memory().await.unwrap();
        let did = store
            .upsert_domain("eng", Some("/k/eng"), crate::store::DomainKind::File)
            .await
            .unwrap();
        let chunk = |ord: i64, text: &str| NewReflectionChunk {
            section_ord: ord,
            section: None,
            heading: String::new(),
            chunk: crate::store::NewChunk {
                seq: ord,
                text: text.to_string(),
                text_hash: text.to_string(),
            },
        };
        store
            .replace_reflection_chunks(did, "a.md", &[chunk(0, "wide"), chunk(1, "narrow")])
            .await
            .unwrap();
        let jobs = store
            .chunks_needing_embedding_in(ChunkTable::Reflection, "m", None, 10, None)
            .await
            .unwrap();
        for job in &jobs {
            let width = if job.text == "wide" { 8 } else { 4 };
            store
                .store_embeddings_in(
                    ChunkTable::Reflection,
                    &[crate::store::EmbeddingRow {
                        chunk_id: job.chunk_id,
                        embedding: vec![0.5; width],
                        dims: width,
                    }],
                    "m",
                )
                .await
                .unwrap();
        }
        let rows = query_all(
            &store.conn,
            REFLECTION_VECTOR_SQL,
            vec![
                Value::Blob(crate::store::pack_f32_le(&[0.5; 8])),
                Value::Integer(did.0),
                Value::Text("m".to_string()),
                Value::Integer(8),
            ],
        )
        .await
        .expect("the narrow chunk never reaches the distance function");
        let got: Vec<(String, i64)> = rows
            .iter()
            .map(|r| (cell_text(r, 0).unwrap(), cell_i64(r, 1).unwrap()))
            .collect();
        assert_eq!(got, [("a.md".to_string(), 0)], "the 8-wide chunk alone");
    }

    /// A line vector whose stored blob disagrees with its `dims` column is
    /// skipped, not returned: a blob of one float under `dims` 4, and a blob
    /// that is not a whole number of floats, beside one good row.
    #[tokio::test]
    async fn a_line_vector_whose_width_disagrees_with_its_dims_is_skipped() {
        let store = TursoStore::open_in_memory().await.unwrap();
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
            store
                .conn
                .execute(
                    "INSERT INTO observation_vector (model, hash, dims, vector) VALUES (?1, ?2, 4, ?3)",
                    vec![
                        Value::Text("m".to_string()),
                        Value::Text(hash.to_string()),
                        Value::Blob(blob),
                    ],
                )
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
        // Present still reports the rows: presence is about the key, the
        // width check is the reader's.
        assert_eq!(
            store
                .observation_vectors_present("m", &asked)
                .await
                .unwrap()
                .len(),
            3
        );
    }

    /// Deleting an attachment row takes its blob with it. Counted raw,
    /// because `read_attachment_blob` joins `attachment` and so cannot see a
    /// blob whose row is gone: this connection enforces no foreign key, so
    /// the blob statement in `ATTACHMENT_SQL` is the only thing that deletes
    /// it.
    #[tokio::test]
    async fn deleting_an_attachment_leaves_no_orphaned_blob() {
        let store = TursoStore::open_in_memory().await.unwrap();
        let did = store
            .upsert_domain("v", None, DomainKind::Virtual)
            .await
            .unwrap();
        store
            .upsert_attachment(
                did,
                &AttachmentRow {
                    path: "assets/shot.png".to_string(),
                    sha256: "abc".to_string(),
                    mime: "image/png".to_string(),
                    size: 5,
                    modified: "2026-10-14T09:00:00+00:00".to_string(),
                },
            )
            .await
            .unwrap();
        store
            .write_attachment_blob(did, "assets/shot.png", b"bytes")
            .await
            .unwrap();
        let blobs = async || {
            query_first(&store.conn, "SELECT COUNT(*) FROM attachment_blob", vec![])
                .await
                .unwrap()
                .and_then(|r| cell_i64(&r, 0))
        };
        assert_eq!(blobs().await, Some(1));
        assert!(
            store
                .delete_attachment(did, "assets/shot.png")
                .await
                .unwrap()
        );
        assert_eq!(blobs().await, Some(0), "the blob went with its row");
    }

    #[test]
    fn observation_insert_is_one_statement_with_a_tuple_per_row() {
        let sql = observation_insert_sql(3);
        assert_eq!(sql.matches("INSERT").count(), 1, "one INSERT: {sql}");
        // One `(?` opens each value tuple, so three tuples for three rows.
        assert_eq!(sql.matches("(?").count(), 3, "three value tuples: {sql}");
        assert!(
            sql.contains("VALUES (?1,?2,?3,?4,?5),(?6,?7,?8,?9,?10),(?11,?12,?13,?14,?15)"),
            "sequential placeholders across all rows: {sql}"
        );
        assert!(
            sql.ends_with("RETURNING id, line"),
            "returns id and line: {sql}"
        );
    }

    fn obs(line: usize, content: &str, tags: &[&str]) -> ObservationRecord {
        ObservationRecord {
            line,
            category: "fact".to_string(),
            content: content.to_string(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            context: None,
        }
    }

    /// A file store with `n` read connections, in a temp folder.
    async fn with_readers(n: usize) -> (tempfile::TempDir, TursoStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = TursoStore::open_with_readers(&dir.path().join("index.db"), n)
            .await
            .unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn a_read_connection_refuses_a_write() {
        let (_dir, store) = with_readers(1).await;
        // A read connection as the pool opens them.
        let reader = store.reader().await.unwrap();
        let refused = reader
            .conn
            .execute("INSERT INTO domain(name, kind) VALUES('x', 'virtual')", ())
            .await;
        assert!(refused.is_err(), "query_only refuses an insert");
        assert!(store.domain_id("x").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_read_connection_caches_few_pages() {
        let (_dir, store) = with_readers(1).await;
        let reader = store.reader().await.unwrap();
        let rows = query_all(&reader.conn, "PRAGMA cache_size", vec![])
            .await
            .unwrap();
        assert_eq!(cell_i64(&rows[0], 0), Some(READER_CACHE_PAGES as i64));
    }

    #[tokio::test]
    async fn a_checkpoint_waits_for_a_live_read_and_then_truncates_the_wal() {
        let (dir, store) = with_readers(1).await;
        let store = Arc::new(store);
        let wal = || {
            std::fs::metadata(dir.path().join("index.db-wal"))
                .map(|m| m.len())
                .unwrap_or(0)
        };
        let readers = store.readers.clone().unwrap();
        let opened = Arc::new(tokio::sync::Notify::new());
        let end = Arc::new(tokio::sync::Notify::new());
        // A read held open on its reader thread, as a long search is: one
        // call, one read transaction, which waits for `end` inside.
        let held = {
            let signals = (opened.clone(), end.clone());
            tokio::spawn(async move {
                readers
                    .run(signals, |reader, (opened, end)| {
                        Box::pin(async move {
                            reader.domain_names().await?;
                            opened.notify_one();
                            end.notified().await;
                            // Still its own snapshot.
                            Ok(reader.domain_names().await?.len())
                        })
                    })
                    .await
            })
        };
        opened.notified().await;
        for i in 0..20 {
            store
                .upsert_domain(&format!("d{i}"), None, DomainKind::Virtual)
                .await
                .unwrap();
        }
        assert!(wal() > 0, "the writes are in the WAL");
        let checkpoint = {
            let store = store.clone();
            tokio::spawn(async move { store.checkpoint_wal().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !checkpoint.is_finished(),
            "the checkpoint waits for the read"
        );
        end.notify_one();
        assert_eq!(held.await.unwrap().unwrap(), 0);
        checkpoint.await.unwrap().unwrap();
        assert_eq!(wal(), 0, "with no reader inside, the WAL is truncated");
        assert_eq!(store.domain_names().await.unwrap().len(), 20);
    }

    #[tokio::test]
    async fn a_read_that_panics_inside_its_transaction_leaves_the_wal_free() {
        let (dir, store) = with_readers(1).await;
        let wal = || {
            std::fs::metadata(dir.path().join("index.db-wal"))
                .map(|m| m.len())
                .unwrap_or(0)
        };
        let readers = store.readers.clone().unwrap();
        let out = readers
            .run((), |reader, _| {
                Box::pin(async move {
                    reader.domain_names().await?;
                    panic!("a read that panics inside its transaction");
                    #[allow(unreachable_code)]
                    Ok(())
                })
            })
            .await;
        assert!(out.unwrap_err().to_string().contains("panic"));
        for i in 0..50 {
            store
                .upsert_domain(&format!("d{i}"), None, DomainKind::Virtual)
                .await
                .unwrap();
        }
        assert!(wal() > 0, "the writes are in the WAL");
        store.checkpoint_wal().await.unwrap();
        assert_eq!(wal(), 0, "no reader was left inside a read transaction");
    }

    #[tokio::test]
    async fn a_coverage_fill_from_a_snapshot_older_than_a_commit_is_not_kept() {
        let (_dir, store) = with_readers(1).await;
        let did = store
            .upsert_domain("d", None, DomainKind::Virtual)
            .await
            .unwrap();
        let id = store
            .upsert_engram(did, &record_with_observations(Vec::new()))
            .await
            .unwrap();
        // A read connection as the pool opens them, sharing the cache.
        let reader = store.reader().await.unwrap();
        reader.open_read().await.unwrap();
        // The snapshot is taken before the chunk lands.
        reader.domain_names().await.unwrap();
        store
            .replace_chunks(
                id,
                &[NewChunk {
                    seq: 0,
                    text: "body".to_string(),
                    text_hash: "h".to_string(),
                }],
            )
            .await
            .unwrap();
        let stale = reader
            .embedding_coverage_in(ChunkTable::Engram, None)
            .await
            .unwrap();
        reader.close_read(true).await;
        assert_eq!(stale.total_chunks, 0, "the reader saw its older snapshot");
        assert!(
            store.coverage.get(ChunkTable::Engram).is_none(),
            "and its answer was not kept for the next caller"
        );
        let fresh = store
            .read_pool()
            .unwrap()
            .embedding_coverage_in(ChunkTable::Engram, None)
            .await
            .unwrap();
        assert_eq!(fresh.total_chunks, 1);
        assert!(store.coverage.get(ChunkTable::Engram).is_some());
    }

    #[tokio::test]
    async fn a_wipe_waits_for_the_readers_and_they_see_it_after() {
        let (_dir, store) = with_readers(2).await;
        store
            .upsert_domain("d", None, DomainKind::Virtual)
            .await
            .unwrap();
        let pool = store.read_pool().unwrap();
        assert_eq!(pool.domain_names().await.unwrap(), vec!["d".to_string()]);
        store.wipe().await.unwrap();
        assert!(pool.domain_names().await.unwrap().is_empty());
    }

    #[test]
    fn a_refused_temp_directory_is_what_a_reader_runs_again() {
        let refused = IndexError::from(turso::Error::IoError(
            std::io::ErrorKind::PermissionDenied,
            "tempdir",
        ));
        let store_kind = tempdir_refusal_text();
        assert_eq!(refused.to_string(), store_kind);
        let other = IndexError::from(turso::Error::IoError(
            std::io::ErrorKind::PermissionDenied,
            "open",
        ));
        assert_ne!(other.to_string(), store_kind);
    }

    fn record_with_observations(observations: Vec<ObservationRecord>) -> EngramRecord {
        EngramRecord {
            path: "a.md".to_string(),
            permalink: "a".to_string(),
            title: "A".to_string(),
            engram_type: "engram".to_string(),
            status: "current".to_string(),
            recorded_at: Some("2026-01-01".to_string()),
            valid_from: None,
            valid_to: None,
            timestamp: None,
            description: None,
            content: "body".to_string(),
            metadata: serde_json::json!({}),
            tags: Vec::new(),
            observations,
            relations: Vec::new(),
            links: Vec::new(),
            stamp: FileStamp {
                mtime: 0,
                size: 4,
                sha256: "sha".to_string(),
            },
            actor: String::new(),
            tombstone: false,
        }
    }

    /// Every observation's tag set read back keyed by source line, so a
    /// mismapped tag surfaces against the wrong line.
    async fn tags_by_line(store: &TursoStore, engram_id: i64) -> Vec<(i64, Vec<String>)> {
        let rows = query_all(
            &store.conn,
            "SELECT o.line, t.name FROM observation o \
             LEFT JOIN observation_tag ot ON ot.observation_id=o.id \
             LEFT JOIN tag t ON t.id=ot.tag_id \
             WHERE o.engram_id=?1 ORDER BY o.line, t.name",
            vec![Value::Integer(engram_id)],
        )
        .await
        .unwrap();
        let mut map: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        for r in &rows {
            let line = cell_i64(r, 0).unwrap();
            let entry = map.entry(line).or_default();
            if let Some(name) = cell_text(r, 1) {
                entry.push(name);
            }
        }
        map.into_iter().collect()
    }

    /// The resolve pass seeks the title index on the arm that needs it.
    ///
    /// The in-source twin of the registry's two `resolve_pending_*` entries
    /// (`tests/it/plans.rs`), kept rather than folded into it: the registry asks
    /// the general question - does any arm of this statement scan a guarded
    /// table - and this asks the specific one, which index each arm seeks, by
    /// name. A statement can lose the title index to a rewrite that still has
    /// it seeking something, and only this notices that.
    ///
    /// The statement is the one `resolve_pending_sql` builds, not a copy of it:
    /// the guard this replaces asserted on a hand-copied literal, went on
    /// explaining a statement the store had stopped issuing, and stayed green
    /// while the shipped title arm lost its index to a path tie-break. A guard
    /// that reads the shipped builder cannot go stale that way.
    ///
    /// What is at stake: `COALESCE` evaluates lazily, so a reference that
    /// resolves by permalink never reaches the title arm - but a reference the
    /// pass actually works on is by definition one that did NOT resolve, so it
    /// falls through to the title arms every time. A scan there is a scan of
    /// the whole domain per dangling reference, measured at 2.4 s for 500 of
    /// them where the seek takes 25 ms.
    #[tokio::test]
    async fn the_reference_resolve_pass_seeks_the_title_index() {
        let store = TursoStore::open_in_memory().await.unwrap();
        let domain = store
            .upsert_domain("d", Some("/tmp/d"), DomainKind::File)
            .await
            .unwrap();
        // One row in each table, so the planner is choosing over a real schema
        // rather than an empty one.
        let record = record_with_observations(Vec::new());
        store.upsert_engram(domain, &record).await.unwrap();

        for table in ["relation", "link"] {
            let plan = store
                .explain_query_plan(&resolve_pending_sql(table))
                .await
                .unwrap()
                .join(" | ");
            assert!(
                plan.contains("idx_engram_title_lower"),
                "the {table} resolve pass must seek the title index, plan was: {plan}"
            );
            assert!(
                plan.contains("idx_engram_path_actor"),
                "the {table} resolve pass must seek the path index for a relative \
                 link, plan was: {plan}"
            );
            assert!(
                !plan.contains("SCAN engram") && !plan.contains("SCAN e "),
                "no arm of the {table} resolve pass may scan the engram table, \
                 plan was: {plan}"
            );
            assert!(
                plan.contains(&format!(
                    "SEARCH {table} USING INDEX idx_{table}_unresolved"
                )),
                "the {table} pass itself stays bounded by the unresolved index, \
                 plan was: {plan}"
            );
            // The target domain is read through the spelling table, and that
            // read is a seek on its primary key in every arm, never a pass
            // over the table.
            assert!(
                plan.contains("SEARCH s USING INDEX sqlite_autoindex_domain_spelling_1"),
                "the {table} resolve pass must seek the spelling key, plan was: {plan}"
            );
            assert!(
                !plan.contains("SCAN domain_spelling") && !plan.contains("SCAN s "),
                "no arm of the {table} resolve pass may scan the spelling table, \
                 plan was: {plan}"
            );
        }
    }

    #[tokio::test]
    async fn observation_tags_map_to_correct_observations() {
        let store = TursoStore::open_in_memory().await.unwrap();
        let domain = store
            .upsert_domain("d", Some("/tmp/d"), DomainKind::File)
            .await
            .unwrap();
        // Distinct lines, distinct tag sets, one observation deliberately
        // untagged, and a tag shared by two observations.
        let record = record_with_observations(vec![
            obs(3, "first fact", &["alpha", "shared"]),
            obs(7, "second fact", &["beta"]),
            obs(11, "third fact", &[]),
            obs(15, "fourth fact", &["shared", "gamma"]),
        ]);
        let id = store.upsert_engram(domain, &record).await.unwrap().0;

        let expected = vec![
            (3i64, vec!["alpha".to_string(), "shared".to_string()]),
            (7, vec!["beta".to_string()]),
            (11, Vec::new()),
            (15, vec!["gamma".to_string(), "shared".to_string()]),
        ];
        assert_eq!(
            tags_by_line(&store, id).await,
            expected,
            "each tag set maps to its own observation after the first upsert"
        );

        // A re-upsert clears and recreates the child rows; join-on-line keeps the
        // mapping stable where a positional RETURNING map could scramble it.
        let id2 = store.upsert_engram(domain, &record).await.unwrap().0;
        assert_eq!(id2, id, "the same path keeps its engram id");
        assert_eq!(
            tags_by_line(&store, id).await,
            expected,
            "the mapping survives a re-upsert"
        );
    }

    /// [`must_not_be_set_aside`] against [`IndexError::SchemaTooNew`]: a
    /// resilient open over a schema a newer Crystalline already raised past
    /// what this binary knows must return the guard's own error, not the file
    /// renamed aside as if it were corrupt.
    ///
    /// Before this test existed the case fell through `Err(_) => {}` in
    /// [`TursoStore::open_resilient`] exactly the way real corruption does,
    /// which would move a virtual domain's only copy of its engrams aside
    /// under a timestamped sibling and open an empty database in its place -
    /// over nothing worse than this binary being behind. `reindex --wipe` is
    /// the caller that reaches this path.
    #[tokio::test]
    async fn open_resilient_refuses_a_schema_newer_than_this_binary_knows_rather_than_setting_it_aside()
     {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.db");
        {
            let store = TursoStore::open(&path).await.unwrap();
            // Stamp one version past the newest this binary ships, the way an
            // actually-newer Crystalline's own migration would have. Dropped
            // at the end of this scope so the next open is not fighting this
            // store's own handle for the file.
            store
                .conn
                .execute(
                    "INSERT INTO schema_migration (version, applied_at) VALUES (?1, ?2)",
                    vec![
                        Value::Integer(store.schema_version + 1),
                        Value::Text(time::now().rfc3339()),
                    ],
                )
                .await
                .unwrap();
        }
        let before = std::fs::read(&path).unwrap();

        let err = match TursoStore::open_resilient(&path).await {
            Err(e) => e,
            Ok(_) => panic!("a schema this binary cannot read yet is refused, not opened"),
        };
        assert!(
            matches!(err, IndexError::SchemaTooNew { .. }),
            "expected SchemaTooNew, got: {err}"
        );

        assert!(
            path.exists(),
            "the original file is still at its own path, not renamed aside"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "and its bytes are untouched"
        );
        let siblings: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !siblings.iter().any(|n| n.contains(".unreadable-")),
            "no set-aside sibling was created: {siblings:?}"
        );
    }
}
