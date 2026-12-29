//! Read connections beside the writer: what a reader sees while the writer
//! holds a transaction open, and that it never waits for it.

use std::sync::Arc;
use std::time::Duration;

use crystalline_index::{DomainKind, ReadStore, Store, TursoStore};

use crate::db_metrics::{WAIT, record_all};

/// How long a reader may take beside an open write transaction before the
/// test calls it waiting.
const ANSWER: Duration = Duration::from_secs(10);

/// `reader.domain_id(name)` on a task of its own: a write transaction is
/// open on this task, and the debug build refuses a reader here.
async fn domain_id_elsewhere(reader: &Arc<dyn ReadStore>, name: &str) -> bool {
    let reader = reader.clone();
    let name = name.to_string();
    tokio::time::timeout(
        ANSWER,
        tokio::spawn(async move { reader.domain_id(&name).await.unwrap().is_some() }),
    )
    .await
    .expect("the reader answered beside the open write transaction")
    .unwrap()
}

async fn reader_beside_open_transaction(writer: &dyn Store, reader: Arc<dyn ReadStore>) {
    writer
        .upsert_domain("before", None, DomainKind::Virtual)
        .await
        .unwrap();
    let writer_tx = writer.begin().await.unwrap();
    writer
        .upsert_domain("inside", None, DomainKind::Virtual)
        .await
        .unwrap();
    // The writer sees its own row; a reader answers at once, from the state
    // before the transaction.
    assert!(writer.domain_id("inside").await.unwrap().is_some());
    assert!(domain_id_elsewhere(&reader, "before").await);
    assert!(!domain_id_elsewhere(&reader, "inside").await);
    writer_tx.commit().await.unwrap();
    // Written and committed, then read: the reader sees it.
    assert!(reader.domain_id("inside").await.unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turso_reader_answers_beside_an_open_write_transaction_and_sees_only_commits() {
    let dir = tempfile::tempdir().unwrap();
    let store = TursoStore::open_with_readers(&dir.path().join("index.db"), 2)
        .await
        .unwrap();
    let reader = store
        .read_pool()
        .expect("a file store opens read connections");
    reader_beside_open_transaction(&store, reader).await;
}

#[tokio::test]
async fn a_turso_reader_works_on_a_single_threaded_runtime_too() {
    let dir = tempfile::tempdir().unwrap();
    let store = TursoStore::open_with_readers(&dir.path().join("index.db"), 2)
        .await
        .unwrap();
    let reader = store.read_pool().unwrap();
    store
        .upsert_domain("one", None, DomainKind::Virtual)
        .await
        .unwrap();
    assert_eq!(
        reader.domain_names().await.unwrap(),
        vec!["one".to_string()]
    );
}

#[tokio::test]
async fn a_store_with_no_readers_hands_out_no_pool() {
    let dir = tempfile::tempdir().unwrap();
    let store = TursoStore::open_with_readers(&dir.path().join("index.db"), 0)
        .await
        .unwrap();
    assert!(store.read_pool().is_none());
    let memory = TursoStore::open_in_memory().await.unwrap();
    assert!(memory.read_pool().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turso_readers_and_a_write_loop_run_side_by_side() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        TursoStore::open_with_readers(&dir.path().join("index.db"), 4)
            .await
            .unwrap(),
    );
    let reader = store.read_pool().unwrap();
    let writer = {
        let store = store.clone();
        tokio::spawn(async move {
            for i in 0..200 {
                let tx = store.begin().await.unwrap();
                store
                    .upsert_domain(&format!("d{i}"), None, DomainKind::Virtual)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
                store.checkpoint_wal().await.unwrap();
            }
        })
    };
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let reader = reader.clone();
            tokio::spawn(async move {
                let mut last = 0;
                for _ in 0..200 {
                    let n = reader.domain_names().await.unwrap().len();
                    assert!(n >= last, "a later read never sees fewer committed rows");
                    last = n;
                }
            })
        })
        .collect();
    writer.await.unwrap();
    for r in readers {
        r.await.unwrap();
    }
    assert_eq!(reader.domain_names().await.unwrap().len(), 200);
}

#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_postgres_reader_answers_beside_the_pinned_transaction_and_sees_only_commits() {
    let Some(scratch) = crate::pg::scratch("rc") else {
        return;
    };
    let store = crystalline_index::PostgresStore::open_in_schema_with_readers(
        scratch.url(),
        scratch.name(),
        2,
    )
    .await
    .unwrap();
    let reader = store
        .read_pool()
        .expect("a postgres store opens read connections");
    reader_beside_open_transaction(&store, reader).await;
}

/// A read whose caller gives up while it waits on a lock: the reader holds a
/// read transaction then, and a caller that is gone must not leave it open.
#[cfg(feature = "postgres")]
async fn cancel_a_postgres_read(
    readers: usize,
) -> (
    crystalline_index::ScratchSchema,
    crystalline_index::PostgresStore,
) {
    use sqlx::{AssertSqlSafe, Connection};
    let scratch = crate::pg::scratch("rv").expect("checked by the caller");
    let store = crystalline_index::PostgresStore::open_in_schema_with_readers(
        scratch.url(),
        scratch.name(),
        readers,
    )
    .await
    .unwrap();
    store
        .upsert_domain("a", None, DomainKind::Virtual)
        .await
        .unwrap();
    let reader = store.read_pool().unwrap();
    reader.domain_names().await.unwrap();
    let mut locker = sqlx::PgConnection::connect(scratch.url()).await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "BEGIN; LOCK TABLE \"{}\".domain IN ACCESS EXCLUSIVE MODE",
        scratch.name()
    )))
    .execute(&mut locker)
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(500), reader.domain_names())
            .await
            .is_err(),
        "the read waits on the lock"
    );
    sqlx::raw_sql("COMMIT").execute(&mut locker).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    (scratch, store)
}

#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_postgres_read_leaves_no_transaction_behind() {
    if crate::pg::pg_url().is_none() {
        return;
    }
    let (_scratch, store) = cancel_a_postgres_read(2).await;
    store
        .upsert_domain("b", None, DomainKind::Virtual)
        .await
        .unwrap();
    let reader = store.read_pool().unwrap();
    for _ in 0..6 {
        assert_eq!(
            reader.domain_names().await.unwrap(),
            vec!["a".to_string(), "b".to_string()],
            "every read sees the write before it"
        );
    }
}

#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_postgres_read_does_not_stall_the_only_reader() {
    if crate::pg::pg_url().is_none() {
        return;
    }
    let (_scratch, store) = cancel_a_postgres_read(1).await;
    store
        .upsert_domain("b", None, DomainKind::Virtual)
        .await
        .unwrap();
    let reader = store.read_pool().unwrap();
    let names = tokio::time::timeout(Duration::from_secs(5), reader.domain_names())
        .await
        .expect("the next read does not wait for a leaked transaction")
        .unwrap();
    assert_eq!(names, vec!["a".to_string(), "b".to_string()]);
}

/// How `connections` shows a pool.
fn counted(pool: &str, idle: u32, used: u32) -> [(String, u32); 2] {
    [
        (format!("{pool} idle"), idle),
        (format!("{pool} used"), used),
    ]
}

#[tokio::test]
async fn a_turso_read_is_one_wait_and_one_use() {
    let recording = record_all();
    let dir = tempfile::tempdir().unwrap();
    let store = TursoStore::open_with_readers(&dir.path().join("index.db"), 2)
        .await
        .unwrap();
    let reader = store.read_pool().unwrap();
    reader.domain_names().await.unwrap();
    reader.domain_names().await.unwrap();
    assert_eq!(recording.uses(2).await, ["read turso"; 2]);
    assert_eq!(recording.pools(WAIT), ["read turso"; 2]);
}

/// Also while somebody still holds the readers.
#[tokio::test]
async fn a_closed_store_is_no_longer_counted() {
    let recording = record_all();
    let dir = tempfile::tempdir().unwrap();
    let store = TursoStore::open_with_readers(&dir.path().join("index.db"), 2)
        .await
        .unwrap();
    assert_eq!(recording.connections(), counted("read turso", 2, 0));
    let reader = store.read_pool().unwrap();
    std::mem::drop(store);
    assert_eq!(recording.connections(), []);
    std::mem::drop(reader);
    assert_eq!(recording.connections(), []);
}

#[tokio::test]
async fn a_store_opened_with_metrics_off_is_not_counted() {
    let dir = tempfile::tempdir().unwrap();
    let _store = TursoStore::open_with_readers(&dir.path().join("index.db"), 2)
        .await
        .unwrap();
    let recording = record_all();
    assert_eq!(recording.connections(), []);
}

#[cfg(feature = "postgres")]
mod measured_on_postgres {
    use crystalline_index::PostgresStore;
    use sqlx::{AssertSqlSafe, Connection};

    use super::*;
    use crate::db_metrics::{USE, WRITE_POOL_SIZE, starts_to_wait};

    const READ: &str = "read postgresql";

    async fn open(scratch: &crystalline_index::ScratchSchema, readers: usize) -> PostgresStore {
        PostgresStore::open_in_schema_with_readers(scratch.url(), scratch.name(), readers)
            .await
            .unwrap()
    }

    /// The read's own connection is no use of the write pool, and it is not
    /// measured a second time when the read opens its transaction.
    #[tokio::test]
    async fn a_postgres_read_is_one_wait_and_one_use() {
        let Some(scratch) = crate::pg::scratch("rmo") else {
            return;
        };
        let recording = record_all();
        let store = open(&scratch, 2).await;
        store.read_pool().unwrap().domain_names().await.unwrap();
        assert_eq!(recording.uses(1).await, [READ]);
        assert_eq!(recording.pools(WAIT), [READ]);
    }

    /// The first read of a pool of one waits for a lock, the second for the
    /// first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_second_read_waits_as_long_as_the_first_one_reads() {
        let Some(scratch) = crate::pg::scratch("rmw") else {
            return;
        };
        let recording = record_all();
        let store = open(&scratch, 1).await;
        let reader = store.read_pool().unwrap();
        let mut locker = sqlx::PgConnection::connect(scratch.url()).await.unwrap();
        sqlx::raw_sql(AssertSqlSafe(format!(
            "BEGIN; LOCK TABLE \"{}\".domain IN ACCESS EXCLUSIVE MODE",
            scratch.name()
        )))
        .execute(&mut locker)
        .await
        .unwrap();

        let mut first = std::pin::pin!(reader.domain_names());
        let mut second = std::pin::pin!(reader.domain_names());
        starts_to_wait(first.as_mut()).await;
        starts_to_wait(second.as_mut()).await;
        let both_wait = std::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let waited = both_wait.elapsed().as_secs_f64();
        sqlx::raw_sql("COMMIT").execute(&mut locker).await.unwrap();
        first.await.unwrap();
        second.await.unwrap();

        assert_eq!(recording.uses(2).await, [READ; 2]);
        let waits = recording.seconds(WAIT);
        assert_eq!(waits.len(), 2, "{waits:?}");
        assert!(waits[0] < waited && waits[1] >= waited, "{waits:?}");
        assert!(recording.seconds(USE)[0] >= waited);
    }

    /// The connections that are open, not the ones that could be: the write
    /// pool opens more when it needs them, and the read pool starts empty.
    #[tokio::test]
    async fn the_open_connections_of_both_pools_are_counted() {
        let Some(scratch) = crate::pg::scratch("rmc") else {
            return;
        };
        let recording = record_all();
        let store = open(&scratch, 2).await;
        let counts = || {
            let now = recording.connections();
            let names: Vec<&str> = now.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(
                names,
                [
                    "read postgresql idle",
                    "read postgresql used",
                    "write postgresql idle",
                    "write postgresql used"
                ]
            );
            [now[0].1, now[1].1, now[2].1, now[3].1]
        };
        // A connection goes back to its pool on a task of its own.
        let all_idle = async || {
            for _ in 0..500 {
                if counts()[3] == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            counts()
        };
        // The open takes a connection twice, and the second one is new when
        // the first is not back yet.
        let opened = all_idle().await[2];
        assert!((1..=2).contains(&opened), "{opened}");
        assert_eq!(counts(), [0, 0, opened, 0]);

        let mut claims = Vec::new();
        for used in 1..=WRITE_POOL_SIZE {
            claims.push(store.try_work_claim(&format!("{used}")).await.unwrap());
            assert_eq!(counts(), [0, 0, opened.saturating_sub(used), used]);
        }
        for claim in claims {
            claim.unwrap().release().await;
        }
        assert_eq!(all_idle().await, [0, 0, WRITE_POOL_SIZE, 0]);

        let reader = store.read_pool().unwrap();
        reader.domain_names().await.unwrap();
        let [idle, used, ..] = counts();
        assert_eq!(idle + used, 1);

        std::mem::drop(store);
        assert_eq!(recording.connections(), []);
        reader.domain_names().await.unwrap();
        assert_eq!(recording.connections(), []);
    }
}
