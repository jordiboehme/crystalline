//! The store factory: open the configured backend as a [`Store`] trait object.
//!
//! The engine and the CLI hold `Arc<StoreLock<dyn Store>>` rather than a concrete
//! type, so which backend they talk to is a runtime decision driven by the
//! `database` config block. This module is the single place that decision is
//! made. The Turso arm reproduces the historical open behaviour exactly (the
//! `--db` override, the default `index.db` path, the corruption-recovery
//! reopen); the Postgres arm opens an sqlx pool at `database.url` and migrates,
//! behind the `postgres` cargo feature.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crystalline_core::config::{self, DatabaseBackend, DatabaseConfig};

use crate::error::{IndexError, Result};
#[cfg(feature = "postgres")]
use crate::postgres::PgSessionOptions;
use crate::store::Store;
use crate::store_lock::StoreLock;
use crate::turso::TursoStore;

/// Open (creating if needed) the storage backend named by `cfg` as a boxed
/// [`Store`], behind the same [`StoreLock`] the engine serializes all
/// access through.
///
/// - `db_override` is the `--db` flag: when present it wins for the Turso
///   backend, ahead of a `database.url` file-path override and the default
///   `index.db` path. It is ignored by the Postgres backend, whose location
///   comes from `database.url`.
/// - `resilient` selects the corruption-recovery open for the Turso backend
///   (set an unreadable database file aside under a timestamped name and start
///   fresh beside it, never deleting it); it is the
///   `reindex --wipe` recovery path and has no effect on Postgres.
///
/// The backend/url combination is validated here (never at config parse time),
/// so `verify` and `prompt` never trip on a database block they do not use.
pub async fn open_store(
    cfg: &DatabaseConfig,
    db_override: Option<&Path>,
    resilient: bool,
) -> Result<Arc<StoreLock<dyn Store>>> {
    #[cfg(feature = "postgres")]
    {
        open_store_with(cfg, db_override, resilient, &PgSessionOptions::default()).await
    }
    #[cfg(not(feature = "postgres"))]
    {
        open_store_in(
            cfg,
            db_override,
            resilient,
            config::write_fence::fence(),
            &(),
        )
        .await
    }
}

/// [`open_store`] with every Postgres connection built with `opts`: the
/// instance tag in its `application_name` and, when `opts` carries a fence,
/// the fence check on every new connection of the store's pools. The Turso
/// backend ignores `opts`.
#[cfg(feature = "postgres")]
pub async fn open_store_with(
    cfg: &DatabaseConfig,
    db_override: Option<&Path>,
    resilient: bool,
    opts: &PgSessionOptions,
) -> Result<Arc<StoreLock<dyn Store>>> {
    open_store_in(
        cfg,
        db_override,
        resilient,
        config::write_fence::fence(),
        opts,
    )
    .await
}

/// The Postgres session options a build without the backend passes along:
/// nothing.
#[cfg(not(feature = "postgres"))]
type PgSessionOptions = ();

/// [`open_store`] under `fence`, the process's own one in production.
async fn open_store_in(
    cfg: &DatabaseConfig,
    db_override: Option<&Path>,
    resilient: bool,
    fence: Option<&config::WriteFence>,
    opts: &PgSessionOptions,
) -> Result<Arc<StoreLock<dyn Store>>> {
    cfg.validate()
        .map_err(|e| IndexError::Invalid(e.to_string()))?;
    match cfg.backend {
        DatabaseBackend::Turso => {
            let path = turso_path(cfg, db_override)?;
            // Before the folder is created: inside an app package a new
            // folder or file under AppData lands in the package's copy.
            if let Some(fence) = fence {
                fence.check(&path).map_err(|e| IndexError::Io {
                    path: path.display().to_string(),
                    source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, e),
                })?;
            }
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|source| IndexError::Io {
                    path: parent.display().to_string(),
                    source,
                })?;
            }
            let store = if resilient {
                TursoStore::open_resilient(&path).await?
            } else {
                TursoStore::open(&path).await?
            };
            // Unsize the concrete store into the trait object the callers hold.
            let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
            Ok(store)
        }
        // Boxed so the caller's future is not sized for the sqlx open and
        // migration machinery, whose inlined debug-build state machine is
        // large enough to overflow the smaller default stacks on Windows
        // main threads and tokio workers.
        DatabaseBackend::Postgres => Box::pin(open_postgres(cfg, resilient, opts)).await,
    }
}

/// Open the Postgres backend. `validate()` already guaranteed a good `url`, so
/// the pool open is the only failure point here. `resilient` is a no-op for
/// Postgres: corruption recovery is a Turso file concern, so the branch is kept
/// for a uniform signature but ignored.
#[cfg(feature = "postgres")]
async fn open_postgres(
    cfg: &DatabaseConfig,
    resilient: bool,
    opts: &PgSessionOptions,
) -> Result<Arc<StoreLock<dyn Store>>> {
    let _ = resilient;
    let target = crate::postgres::PgTarget::from_config(cfg)?;
    let store = crate::postgres::PostgresStore::build_with(
        &target,
        crate::postgres::default_readers(),
        opts,
    )
    .await?;
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    Ok(store)
}

/// Without the `postgres` feature the backend code is not compiled in, so a
/// `backend: postgres` config on a Turso-only build is an actionable error
/// rather than a silent fallback.
#[cfg(not(feature = "postgres"))]
async fn open_postgres(
    _cfg: &DatabaseConfig,
    _resilient: bool,
    _opts: &PgSessionOptions,
) -> Result<Arc<StoreLock<dyn Store>>> {
    Err(IndexError::Unsupported(
        "this build has no postgres backend; rebuild with the postgres feature \
         or use backend: turso"
            .to_string(),
    ))
}

/// Resolve the Turso database file path: the `--db` override first, then a
/// `database.url` file-path override, then the default `index.db` path.
fn turso_path(cfg: &DatabaseConfig, db_override: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = db_override {
        return Ok(p.to_path_buf());
    }
    if let Some(url) = cfg.url.as_deref().filter(|u| !u.is_empty()) {
        return Ok(config::expand_tilde(url));
    }
    config::index_db_path().map_err(|e| IndexError::Invalid(e.to_string()))
}

/// The index `open_store(cfg, db_override, _)` opens, named the way its
/// store's `store_info().db_path` names it, without opening anything: the
/// Turso file path as resolved, or the Postgres `host:port/db` with no
/// credentials and no query. `None` when the location cannot be resolved (no
/// state directory, a Postgres block with no url, or a build without the
/// Postgres backend).
///
/// Lets a caller tell two indexes apart before it opens either, where
/// opening the second would contend with the first for the same file.
pub fn store_location(cfg: &DatabaseConfig, db_override: Option<&Path>) -> Option<String> {
    match cfg.backend {
        DatabaseBackend::Turso => turso_path(cfg, db_override)
            .ok()
            .map(|path| path.to_string_lossy().to_string()),
        DatabaseBackend::Postgres => postgres_location(cfg),
    }
}

/// The [`StoreInfo::db_key`](crate::StoreInfo::db_key) the store
/// `open_store(cfg, ..)` opens would answer, without opening anything: a
/// hash of the Postgres host, port, database and schema, never shown, and
/// `None` on Turso, where the path is the identity.
pub fn store_key(cfg: &DatabaseConfig) -> Option<String> {
    match cfg.backend {
        DatabaseBackend::Turso => None,
        DatabaseBackend::Postgres => postgres_key(cfg),
    }
}

#[cfg(feature = "postgres")]
fn postgres_key(cfg: &DatabaseConfig) -> Option<String> {
    let url = cfg.url.as_deref()?;
    crate::postgres::database_key(url, cfg.schema.as_deref())
}

#[cfg(not(feature = "postgres"))]
fn postgres_key(_cfg: &DatabaseConfig) -> Option<String> {
    None
}

#[cfg(feature = "postgres")]
fn postgres_location(cfg: &DatabaseConfig) -> Option<String> {
    cfg.url.as_deref().and_then(crate::postgres::sanitize_url)
}

#[cfg(not(feature = "postgres"))]
fn postgres_location(_cfg: &DatabaseConfig) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The location named before opening is the one the opened store
    /// reports.
    #[tokio::test]
    async fn a_turso_location_is_what_the_opened_store_reports() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        let cfg = DatabaseConfig::default();
        let named = store_location(&cfg, Some(&db));
        let store = open_store(&cfg, Some(&db), false).await.unwrap();
        let info = store.lock().await.store_info().await.unwrap();
        assert!(named.is_some());
        assert_eq!(named, info.db_path);
    }

    /// A packaged process (the write fence is up) opens no index under a
    /// fenced root: a new database file there would land in the package's
    /// private copy. The folder is not created either. An index outside
    /// the fence still opens.
    #[tokio::test]
    async fn a_fenced_open_refuses_an_index_under_appdata() {
        let home = tempfile::tempdir().unwrap();
        let roaming = home.path().join("roaming");
        let fence = config::WriteFence::new("inside a package", vec![roaming.clone()], vec![]);
        let cfg = DatabaseConfig::default();
        let db = roaming.join("crystalline").join("index.db");
        let err =
            match open_store_in(&cfg, Some(&db), false, Some(&fence), &Default::default()).await {
                Ok(_) => panic!("the fenced open went ahead"),
                Err(err) => err.to_string(),
            };
        assert!(err.contains("inside a package"), "{err}");
        assert!(!roaming.exists(), "nothing was created under the fence");
        let outside = home.path().join("data").join("index.db");
        open_store_in(
            &cfg,
            Some(&outside),
            false,
            Some(&fence),
            &Default::default(),
        )
        .await
        .unwrap();
    }

    /// A schema set while the backend is Turso is ignored: the store opens
    /// as it always did.
    #[tokio::test]
    async fn factory_ignores_schema_on_turso() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        let cfg = DatabaseConfig {
            schema: Some("team_a".to_string()),
            ..DatabaseConfig::default()
        };
        let store = open_store(&cfg, Some(&db), false).await.unwrap();
        let info = store.lock().await.store_info().await.unwrap();
        assert_eq!(info.db_path, store_location(&cfg, Some(&db)));
    }

    /// A Postgres location is the url's host, port and database, with the
    /// credentials and the query left out, and `--db` plays no part.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_postgres_location_leaves_out_credentials_and_query() {
        let cfg = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://user:secret@db.example:5432/kb?sslmode=require".to_string()),
            schema: None,
            ..Default::default()
        };
        assert_eq!(
            store_location(&cfg, Some(Path::new("/ignored.db"))).as_deref(),
            Some("db.example:5432/kb")
        );
    }
}
