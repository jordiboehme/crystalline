//! The postgres leg's shared helpers: the database URL and a scratch schema
//! that is dropped even when the test fails.

use crystalline_index::{DomainKind, PostgresStore, ReadStore, ScratchSchema, Store};

use crate::db_metrics::{TIMEOUTS, USE, WAIT, WRITE_POOL_SIZE, record_all};

/// The Postgres URL the parity legs run against, or `None` with a note when
/// `CRYSTALLINE_TEST_POSTGRES_URL` is unset.
pub fn pg_url() -> Option<String> {
    use std::sync::Once;
    static NOTE: Once = Once::new();
    match std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") {
        Ok(u) if !u.is_empty() => Some(u),
        _ => {
            NOTE.call_once(|| {
                eprintln!(
                    "note: skipping the postgres legs (CRYSTALLINE_TEST_POSTGRES_URL is unset); turso only"
                )
            });
            None
        }
    }
}

/// A scratch schema named from `prefix`, dropped when it goes out of scope
/// even if the test fails, or `None` without a URL. Declare it before any
/// store opened in it, so it drops last.
pub fn scratch(prefix: &str) -> Option<ScratchSchema> {
    pg_url().map(|url| ScratchSchema::new(&url, prefix))
}

/// `open_store` routes a Postgres config's `schema` to the connection's
/// search path: the tables land in the scratch schema and none in `public`.
#[tokio::test]
async fn factory_opens_in_the_configured_schema() {
    use crystalline_core::config::{DatabaseBackend, DatabaseConfig};
    use sqlx::Connection;

    let Some(scratch) = scratch("factory_schema") else {
        return;
    };
    let cfg = DatabaseConfig {
        backend: DatabaseBackend::Postgres,
        url: Some(scratch.url().to_string()),
        schema: Some(scratch.name().to_string()),
        ..Default::default()
    };
    let store = crystalline_index::open_store(&cfg, None, false)
        .await
        .unwrap();
    drop(store);

    let mut raw = sqlx::PgConnection::connect(scratch.url()).await.unwrap();
    let mut count = async |schema: &str| -> i64 {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM information_schema.tables \
             WHERE table_schema=$1 AND table_name='engram'",
        )
        .bind(schema)
        .fetch_one(&mut raw)
        .await
        .unwrap();
        n
    };
    assert_eq!(count(scratch.name()).await, 1);
    assert_eq!(count("public").await, 0);
}

/// The claim keeps its connection for as long as the work takes, which says
/// nothing about the pool: only the wait for it is measured.
#[tokio::test]
async fn a_work_claim_waits_for_the_pool_and_is_no_use() {
    let Some(scratch) = scratch("pwc") else {
        return;
    };
    let recording = record_all();
    let store = PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let claim = store.try_work_claim("work").await.unwrap().unwrap();
    assert_eq!(recording.pools(WAIT), ["write postgresql"]);
    claim.release().await;
    assert_eq!(recording.pools(USE).len(), 0);
}

/// Each of the three ways to a connection of the write pool counts its own
/// timeout, and gets neither a wait nor a use. A statement of an open
/// transaction needs no connection.
#[tokio::test]
async fn a_wait_for_the_busy_pool_that_runs_out_is_a_timeout() {
    let Some(scratch) = scratch("pwt") else {
        return;
    };
    let recording = record_all();
    let store = PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let mut claims = Vec::new();
    for n in 0..WRITE_POOL_SIZE {
        claims.push(store.try_work_claim(&n.to_string()).await.unwrap());
    }
    let waits = recording.pools(WAIT).len();

    let (statement, claim, begin) = tokio::join!(
        store.domain_names(),
        store.try_work_claim("one more"),
        async {
            // Behind the statement: `begin` holds the transaction's slot
            // while it waits, and a statement would wait for that.
            tokio::task::yield_now().await;
            store.begin().await.map(drop)
        }
    );
    for error in [
        statement.unwrap_err(),
        claim.map(drop).unwrap_err(),
        begin.unwrap_err(),
    ] {
        assert!(error.to_string().contains("busy"), "{error}");
    }
    assert_eq!(recording.pools(TIMEOUTS), ["write postgresql"; 3]);
    assert_eq!(recording.pools(WAIT).len(), waits);
    assert_eq!(recording.pools(USE).len(), 0);

    claims.pop();
    let tx = store.begin().await.unwrap();
    store
        .upsert_domain("one", None, DomainKind::Virtual)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(recording.pools(TIMEOUTS).len(), 3);
}
