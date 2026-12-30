//! Error type for the storage and index layer.

impl IndexError {
    /// Whether this is another process holding the database file, rather than
    /// a damaged file or any other failure.
    ///
    /// turso raises the lock failure through its catch-all string variant
    /// rather than a typed one, so the `Locking error` text its own message
    /// carries is the only handle there is. Read conservatively: a message this
    /// does not recognize answers `false`, which every caller treats as the
    /// ordinary failure it already handled.
    ///
    /// Public because two layers act on it differently. The store's recovery
    /// path must never set a held file aside as if it were damaged, and the
    /// daemon's startup waits a moment for a predecessor that has given up
    /// ownership but not yet let go of the file.
    pub fn is_locked_by_another_process(&self) -> bool {
        self.to_string().contains("Locking error")
    }

    /// A database error with `message` and nothing else.
    pub fn db(message: impl Into<String>) -> IndexError {
        IndexError::Db {
            message: message.into(),
            sqlstate: None,
            source: None,
        }
    }

    /// The Postgres SQLSTATE of a database error, when the server sent one.
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            IndexError::Db { sqlstate, .. } => sqlstate.as_deref(),
            IndexError::InDomain { source, .. } => source.sqlstate(),
            _ => None,
        }
    }

    /// The error of a pool of at most `max` connections whose wait of
    /// `waited_secs` ran out while it held `size` connections, `idle` of
    /// them free. `PoolWait::of` tells a busy pool from one whose time
    /// went into connecting. Logged at most every 30 seconds per kind, so
    /// the cause is seen without a line per waiting request: an ERROR when
    /// the database did not answer, a WARN when it was busy.
    pub fn pool_timeout(size: u32, idle: u32, max: u32, waited_secs: u64) -> IndexError {
        static TIMEOUTS: std::sync::LazyLock<crystalline_core::log_limit::OncePer> =
            std::sync::LazyLock::new(|| {
                crystalline_core::log_limit::OncePer::new(std::time::Duration::from_secs(30))
            });
        let wait = PoolWait::of(size, idle, max);
        if let Some(suppressed) = TIMEOUTS.decide_now(wait.as_str()) {
            // A database that does not answer is a fault and pages; a busy
            // one is load.
            match wait {
                PoolWait::Unreachable => tracing::error!(
                    kind = wait.as_str(),
                    size,
                    idle,
                    pool_size = max,
                    waited_secs,
                    suppressed,
                    "the database pool had no connection ready in time"
                ),
                PoolWait::Busy => tracing::warn!(
                    kind = wait.as_str(),
                    size,
                    idle,
                    pool_size = max,
                    waited_secs,
                    suppressed,
                    "the database pool had no connection ready in time"
                ),
            }
        }
        match wait {
            PoolWait::Busy => IndexError::Busy {
                waited_secs,
                pool_size: max,
            },
            PoolWait::Unreachable => IndexError::Unreachable { waited_secs },
        }
    }
}

/// Why a Postgres pool had no connection ready within its wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolWait {
    /// Every connection was open and in use: the database is busy.
    Busy,
    /// The pool had room for a connection, so the wait went into
    /// connecting: the database did not answer.
    Unreachable,
}

impl PoolWait {
    /// The case of a pool of at most `max` connections that holds `size`,
    /// `idle` of them free, when its wait ran out. Only a pool with room
    /// for another connection spent its wait connecting; a full pool means
    /// the database answered, even when a connection came back just as the
    /// wait ran out, so `idle` does not decide.
    pub fn of(size: u32, _idle: u32, max: u32) -> PoolWait {
        if size >= max {
            PoolWait::Busy
        } else {
            PoolWait::Unreachable
        }
    }

    /// The `kind` field of the log line.
    pub fn as_str(self) -> &'static str {
        match self {
            PoolWait::Busy => "busy",
            PoolWait::Unreachable => "unreachable",
        }
    }
}

/// How long a request waits for a connection of a Postgres pool. It also
/// bounds the pool's first connect at start, which waited 30 s before.
#[cfg(feature = "postgres")]
pub const POOL_ACQUIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How many connections the Postgres writer's pool holds.
#[cfg(feature = "postgres")]
pub const WRITE_POOL_SIZE: u32 = 4;

/// The result type used across `crystalline-index`.
pub type Result<T> = std::result::Result<T, IndexError>;

/// An error from the store, the sync engine or the search planner.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    /// A database error surfaced by the backend. Built with
    /// [`IndexError::db`] from a message; from a Postgres error it also keeps
    /// the SQLSTATE and the driver's error as its source.
    #[error("database error: {message}")]
    Db {
        /// What went wrong, as the backend said it.
        message: String,
        /// The Postgres SQLSTATE (`40001`, `53300`, `57P01`, ...), when the
        /// server sent one.
        sqlstate: Option<String>,
        /// The driver's own error, when there is one.
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
    },
    /// No connection of the database pool was free within its wait. The
    /// request did nothing; trying again is safe.
    #[error(
        "The database is busy: no connection was free within {waited_secs} s (pool size {pool_size}). \
         Try again; if it repeats, report it."
    )]
    Busy {
        /// How long the request waited for a connection, in seconds.
        waited_secs: u64,
        /// How many connections the pool holds.
        pool_size: u32,
    },
    /// A Postgres pool had room for a connection but none was ready within
    /// its wait: the time went into connecting, so the database is down,
    /// unreachable or refusing connections. The request did nothing.
    #[error(
        "The database did not answer within {waited_secs} s, so it may be down or unreachable. \
         Try again; if it repeats, report it."
    )]
    Unreachable {
        /// How long the request waited for a connection, in seconds.
        waited_secs: u64,
    },
    /// A schema migration failed.
    #[error("migration error: {0}")]
    Migration(String),
    /// A constraint was violated, for example a duplicate permalink.
    #[error("constraint violation: {0}")]
    Constraint(String),
    /// A compare-and-swap write found the stored engram already changed since
    /// the caller last read it. Raised only by [`crate::Store::upsert_engram_checked`]
    /// when an `expected_sha` is supplied and differs from the stored one; the
    /// engine surfaces it as a conflict so a stale virtual edit is refused rather
    /// than silently clobbering a concurrent change.
    #[error("stale edit: engram changed since it was read (expected {expected}, found {found})")]
    StaleEdit {
        /// The sha256 the caller expected the stored row to still have.
        expected: String,
        /// The sha256 actually stored now.
        found: String,
    },
    /// A referenced entity was not found.
    #[error("not found: {0}")]
    NotFound(String),
    /// A JSON (de)serialization error.
    #[error("json error: {0}")]
    Json(String),
    /// A filesystem error during sync.
    #[error("io error at {path}: {source}{}", crystalline_core::config::io_hint_suffix(.path, .source))]
    Io {
        /// The path involved.
        path: String,
        /// The underlying error.
        source: std::io::Error,
    },
    /// A feature that is planned for a later milestone was requested.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// An input was malformed.
    #[error("invalid input: {0}")]
    Invalid(String),
    /// A walk tried to apply to a file domain whose host lock no longer names
    /// the instance that walked it: another instance took the domain over
    /// while the walk ran, so its rows are no longer this instance's to
    /// write. The message names the holder.
    #[error("{0}")]
    NotHost(String),
    /// A walk was not applied because the domain's host move changed while
    /// it ran (another walk of the same instance, for example a `crystalline
    /// sync` beside the daemon, wrote it first). The walker still holds the
    /// lock; the next walk applies.
    #[error("{0}")]
    HostMoveChanged(String),
    /// A multi-domain run failed while working on one named domain.
    ///
    /// The name is otherwise lost: a driver rebuilding five domains that
    /// reports only "constraint violation" does not say which domain to look
    /// at. The underlying error is kept as the source, so a caller matching on
    /// a specific failure still can.
    #[error("{operation} of '{domain}' failed: {source}")]
    InDomain {
        /// The verb the caller was running, for example `reindex`.
        operation: String,
        /// The domain the failure happened in.
        domain: String,
        /// The failure itself.
        #[source]
        source: Box<IndexError>,
    },
    /// The embedding model or its inference failed.
    #[error("embedding error: {0}")]
    Embedding(String),
    /// The contradiction check's NLI model failed to download, load or score.
    /// Kept distinct from `Embedding`: the two model families are unrelated to
    /// a person reading `status` or `doctor`, and calling an NLI failure an
    /// "embedding error" there would be confusing. The message already names
    /// the model and its repository (the loader's own hub errors are mapped
    /// into this variant at the call site).
    #[error("contradiction model error: {0}")]
    Nli(String),
    /// The contradiction check's NLI model could not be fetched: the model
    /// cache directory could not be made or the download failed. Rendered
    /// like [`IndexError::Nli`], but kept apart because it is worth trying
    /// again later on its own (a laptop comes back online, a proxy recovers),
    /// where a checkpoint that fails to build is not.
    #[error("contradiction model error: {0}")]
    NliFetch(String),
    /// A model was refused on the device it was built for, with the reason
    /// for the report. Only a candidate of the loader, from its build or its
    /// warm-up, may return it: the loader takes it and goes on to the next way
    /// to run the model. From candle on the CPU, the last way, it would reach
    /// a person as an error.
    #[error("model refused: {0}")]
    Device(crate::device::CpuReason),
    /// A remote embedding endpoint returned an error or was unreachable.
    #[error("remote embedding error: {0}")]
    Remote(String),
    /// A remote embedding service is busy or out of reach after its own
    /// retries: throttled, overloaded, down or timed out. Worth trying again
    /// later, not now. See [`crate::embed::EmbedErrorKind::Unavailable`].
    #[error("remote embedding error: {0}")]
    RemoteUnavailable(String),
    /// A remote embedding service refuses this instance: no credentials, no
    /// access or a model that is not enabled. Every call fails the same way
    /// until an operator acts. See [`crate::embed::EmbedErrorKind::Refused`].
    #[error("remote embedding error: {0}")]
    RemoteRefused(String),
    /// Semantic search was asked to compare against embeddings from a different
    /// model or dimensionality than the active provider. The index is being
    /// re-embedded; callers surface this as "reindex in progress" rather than
    /// returning results from the wrong vector space. Text search is unaffected.
    #[error(
        "stale embeddings: {embedded} of {total} chunks embedded with '{stored_model}', active model is '{active_model}' (reindex in progress)"
    )]
    StaleEmbeddings {
        /// The model that produced the stored embeddings.
        stored_model: String,
        /// The active provider's model.
        active_model: String,
        /// Chunks already embedded for the active model.
        embedded: usize,
        /// Total chunks in the index.
        total: usize,
    },
    /// The database's recorded schema version is above the newest migration
    /// this binary knows: a later Crystalline already raised the schema past
    /// what this copy ships. Applying nothing and refusing is the only safe
    /// move - a migration list this binary does not have cannot be replayed
    /// backwards, and running the known migrations against a newer schema
    /// would either no-op past the gap or, worse, misapply a step whose
    /// preconditions the newer schema no longer meets.
    ///
    /// This is exactly the 2026-09-23 incident: an older bundled binary
    /// (Claude Desktop's extension, still on a previous release) opened an
    /// index a newer install had already migrated, found no guard, and ran
    /// anyway - failing partway through sync and re-downloading a model the
    /// newer binary had already pruned. The message names both versions and
    /// the two remedies (the two ways an out-of-date binary reaches this
    /// index) so a person fixes the actual cause rather than the symptom.
    ///
    /// Deliberately not `is_locked_by_another_process`: this is a version
    /// mismatch, not a held file, so `open_store_as_owner`'s retry must never
    /// treat it as a predecessor still letting go and wait it out.
    #[error(
        "this index was upgraded by a newer Crystalline (schema v{found}, this binary knows v{known}). \
         This copy is out of date. If Claude Desktop runs Crystalline as an extension, install the \
         current .mcpb over it; otherwise upgrade this binary."
    )]
    SchemaTooNew {
        /// The schema version recorded in the database.
        found: i64,
        /// The newest migration version this binary ships.
        known: i64,
    },
    /// A write whose commit was sent but whose outcome is unknown: the
    /// connection broke or the answer did not come in time after the
    /// `COMMIT` went out. The write may or may not be stored, so a caller
    /// reads the stored state again instead of assuming either.
    #[error("{0}")]
    MaybeStored(String),
}

/// The opening words of [`IndexError::SchemaTooNew`]'s message. The readers
/// that turn an index error into advice receive it as text, and this one must
/// not be wrapped in advice about locks and file permissions that contradicts
/// its own remedy, so they recognise it by these words. A test pins the
/// message to them.
pub const SCHEMA_TOO_NEW_OPENING: &str = "this index was upgraded by a newer Crystalline";

/// Whether an index error, as text, is the schema-too-new refusal.
pub fn is_schema_too_new_text(error: &str) -> bool {
    error.contains(SCHEMA_TOO_NEW_OPENING)
}

impl From<turso::Error> for IndexError {
    fn from(e: turso::Error) -> Self {
        match e {
            turso::Error::Constraint(m) => IndexError::Constraint(m),
            turso::Error::Corrupt(m) => IndexError::db(format!("corrupt: {m}")),
            turso::Error::NotAdb(m) => IndexError::db(format!("not a database: {m}")),
            other => IndexError::db(other.to_string()),
        }
    }
}

impl From<serde_json::Error> for IndexError {
    fn from(e: serde_json::Error) -> Self {
        IndexError::Json(e.to_string())
    }
}

#[cfg(feature = "postgres")]
impl From<sqlx::Error> for IndexError {
    fn from(e: sqlx::Error) -> Self {
        // A unique-violation (SQLSTATE 23505) is a constraint the sync engine
        // collects into `SyncReport.failed` rather than aborting the batch, so
        // it maps to `Constraint` the same way Turso's constraint error does.
        // Everything else is a plain database error.
        if let sqlx::Error::Database(db) = &e
            && db.code().as_deref() == Some("23505")
        {
            return IndexError::Constraint(db.message().to_string());
        }
        // A fenced connect is refused through the protocol variant, whose
        // own wording ("encountered unexpected or invalid data") would hide
        // the reason: the refusal is said as it is.
        if let sqlx::Error::Protocol(text) = &e
            && text.starts_with(crate::postgres::session::FENCED_PREFIX)
        {
            return IndexError::db(text.clone());
        }
        // A pool whose wait ran out, mapped without the pool in hand: no
        // connection came, which is all that is known. The stores map it
        // with their pool's state (`PostgresStore::acquire_failed`).
        if matches!(e, sqlx::Error::PoolTimedOut) {
            return IndexError::Unreachable {
                waited_secs: POOL_ACQUIRE_TIMEOUT.as_secs(),
            };
        }
        let sqlstate = match &e {
            sqlx::Error::Database(db) => db.code().map(|code| code.into_owned()),
            _ => None,
        };
        IndexError::Db {
            message: e.to_string(),
            sqlstate,
            source: Some(Box::new(e)),
        }
    }
}

impl From<reqwest::Error> for IndexError {
    fn from(e: reqwest::Error) -> Self {
        IndexError::Remote(reqwest_text(e))
    }
}

/// The text of a reqwest error, with its cause chain and without its URL.
///
/// reqwest's own text for a failed send is only "error sending request":
/// the refused connection, the DNS or TLS failure is further down the
/// chain, so the chain is written out. The URL is left out: an endpoint
/// may carry a key in its query string.
pub(crate) fn reqwest_text(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut text = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        source = cause.source();
    }
    text
}

#[cfg(all(test, feature = "postgres"))]
mod fence_tests {
    use super::*;

    /// A fenced connect's refusal reads as itself, not as a protocol error.
    #[test]
    fn a_fence_refusal_is_said_without_the_protocol_wording() {
        let refused = sqlx::Error::Protocol(format!(
            "{}: the lock session 7 does not hold the owner lock",
            crate::postgres::session::FENCED_PREFIX
        ));
        assert_eq!(
            IndexError::from(refused).to_string(),
            "database error: this instance no longer owns the database: the lock session 7 does not hold the owner lock"
        );
        let other = IndexError::from(sqlx::Error::Protocol("bad frame".to_string()));
        assert!(other.to_string().contains("bad frame"), "{other}");
    }
}

#[cfg(all(test, feature = "postgres"))]
mod db_tests {
    use super::*;
    use std::borrow::Cow;
    use std::error::Error as _;

    /// A database error with a SQLSTATE, as Postgres sends one.
    #[derive(Debug)]
    struct Refused;

    impl std::fmt::Display for Refused {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("could not serialize access due to concurrent update")
        }
    }

    impl std::error::Error for Refused {}

    impl sqlx::error::DatabaseError for Refused {
        fn message(&self) -> &str {
            "could not serialize access due to concurrent update"
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed("40001"))
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    /// A database error keeps its SQLSTATE as a field and the driver's
    /// error as its source, and reads as before.
    #[test]
    fn a_database_error_keeps_its_sqlstate_and_its_source() {
        let e = IndexError::from(sqlx::Error::Database(Box::new(Refused)));
        let IndexError::Db { sqlstate, .. } = &e else {
            panic!("not a database error: {e:?}");
        };
        assert_eq!(sqlstate.as_deref(), Some("40001"));
        assert!(e.to_string().starts_with("database error: "), "{e}");
        assert!(e.to_string().contains("could not serialize access"), "{e}");
        assert!(e.source().is_some(), "the driver's error is the source");
        assert_eq!(e.sqlstate(), Some("40001"));
        assert_eq!(IndexError::db("plain").sqlstate(), None);
    }

    /// An unreachable database is a fault and logs an ERROR; a busy one is
    /// load and logs a WARN.
    #[test]
    fn an_unreachable_pool_logs_an_error_and_a_busy_one_a_warning() {
        #[derive(Clone, Default)]
        struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let _ = IndexError::pool_timeout(0, 0, 4, 5);
        let _ = IndexError::pool_timeout(4, 0, 4, 5);
        let logged = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = logged.lines().map(str::trim_start).collect();
        assert_eq!(lines.len(), 2, "{logged}");
        assert!(
            lines[0].starts_with("ERROR") && lines[0].contains("kind=\"unreachable\""),
            "{logged}"
        );
        assert!(
            lines[1].starts_with("WARN") && lines[1].contains("kind=\"busy\""),
            "{logged}"
        );
    }

    /// A pool whose wait ran out is busy only when every connection was
    /// open and none was free; otherwise the time went into connecting.
    #[test]
    fn a_pool_timeout_is_unreachable_only_when_the_pool_had_room() {
        assert_eq!(PoolWait::of(4, 0, 4), PoolWait::Busy);
        assert_eq!(PoolWait::of(0, 0, 4), PoolWait::Unreachable);
        assert_eq!(PoolWait::of(3, 0, 4), PoolWait::Unreachable);
        // Every connection is open: the database answered, and one came
        // back just as the wait ran out. That is busy, not down.
        assert_eq!(PoolWait::of(4, 1, 4), PoolWait::Busy);
        assert_eq!(
            IndexError::pool_timeout(4, 0, 4, 5).to_string(),
            "The database is busy: no connection was free within 5 s (pool size 4). \
             Try again; if it repeats, report it."
        );
        assert_eq!(
            IndexError::pool_timeout(0, 0, 4, 5).to_string(),
            "The database did not answer within 5 s, so it may be down or unreachable. \
             Try again; if it repeats, report it."
        );
        // Without the pool in hand nothing says it was busy.
        let e = IndexError::from(sqlx::Error::PoolTimedOut);
        assert!(
            matches!(e, IndexError::Unreachable { waited_secs: 5 }),
            "{e:?}"
        );
    }
}

#[cfg(test)]
mod remote_tests {
    use super::*;

    /// An HTTP failure keeps the cause its own text leaves out: reqwest says
    /// only "error sending request for url", and the refused connection or the
    /// TLS failure is further down the chain.
    #[tokio::test]
    async fn a_remote_error_names_the_cause_from_its_chain() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = closed.local_addr().unwrap();
        drop(closed);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let err = client
            .get(format!("http://{addr}/v1/embeddings"))
            .send()
            .await
            .unwrap_err();
        let e = IndexError::from(err);
        let IndexError::Remote(text) = &e else {
            panic!("not a remote error: {e:?}");
        };
        assert!(text.starts_with("error sending request"), "{text}");
        assert!(
            text.to_lowercase().contains("connect"),
            "the chain is kept: {text}"
        );
        assert!(!text.contains("/v1/embeddings"), "no URL: {text}");
    }
}

// The whole module is macos-gated, not just the test: on other platforms a
// gated-out lone test would leave `use super::*` dangling and fail clippy.
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn io_display_carries_the_privacy_hint_for_eperm_under_documents() {
        let path = crystalline_core::config::expand_tilde("~/Documents/x")
            .to_string_lossy()
            .to_string();
        let e = IndexError::Io {
            path,
            source: std::io::Error::from_raw_os_error(1),
        };
        assert!(e.to_string().contains("Files and Folders"), "{e}");
    }
}
