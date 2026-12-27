//! The write transaction's guard on both backends: a `Tx` dropped without
//! commit or rollback (its caller's future cancelled) rolls the transaction
//! back and leaves the store writable, and a second `begin` while a `Tx` is
//! still live is refused. Turso (in-memory) always runs; Postgres runs when
//! `CRYSTALLINE_TEST_POSTGRES_URL` is set.

use std::sync::Arc;

use crystalline_index::{DomainKind, ReadStore, Store, TursoStore};

use crate::db_metrics::{Recording, USE, WAIT, record_all};
use crate::store::titled_record;

/// The message a nested `begin` is refused with, on both backends.
const NESTED: &str = "a transaction is already open";

/// Begin, write `dropped`, drop the guard unsettled; then begin, write `kept`
/// and commit. The first write is gone and the second is there.
async fn a_dropped_transaction_rolls_back(store: &dyn Store) {
    let tx = store.begin().await.unwrap();
    store
        .upsert_domain("dropped", None, DomainKind::Virtual)
        .await
        .unwrap();
    std::mem::drop(tx);

    let tx = store
        .begin()
        .await
        .expect("a begin after a dropped transaction succeeds");
    store
        .upsert_domain("kept", None, DomainKind::Virtual)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let names = store.domain_names().await.unwrap();
    assert!(!names.contains(&"dropped".to_string()), "{names:?}");
    assert!(names.contains(&"kept".to_string()), "{names:?}");
}

/// Two `begin`s while the first guard lives: the second is refused, and the
/// first still commits.
async fn nesting_is_refused(store: &dyn Store) {
    let tx = store.begin().await.unwrap();
    store
        .upsert_domain("outer", None, DomainKind::Virtual)
        .await
        .unwrap();
    let nested = store.begin().await;
    let err = nested.err().expect("a nested begin is refused");
    assert!(err.to_string().contains(NESTED), "{err}");
    tx.commit().await.unwrap();
    assert!(
        store
            .domain_names()
            .await
            .unwrap()
            .contains(&"outer".to_string())
    );
}

#[tokio::test]
async fn a_dropped_transaction_leaves_the_turso_store_writable() {
    let store = TursoStore::open_in_memory().await.unwrap();
    a_dropped_transaction_rolls_back(&store).await;
}

#[tokio::test]
async fn nesting_is_still_refused_on_turso() {
    let store = TursoStore::open_in_memory().await.unwrap();
    nesting_is_refused(&store).await;
}

/// Turso's one connection keeps a dropped transaction open until its next
/// statement: that statement rolls it back first, so a write outside any
/// transaction right after the drop commits on its own instead of joining
/// the dead transaction.
#[tokio::test]
async fn a_write_after_a_dropped_transaction_is_not_lost_on_turso() {
    let store = TursoStore::open_in_memory().await.unwrap();
    let tx = store.begin().await.unwrap();
    store
        .upsert_domain("dropped", None, DomainKind::Virtual)
        .await
        .unwrap();
    std::mem::drop(tx);
    store
        .upsert_domain("after", None, DomainKind::Virtual)
        .await
        .unwrap();
    let tx = store.begin().await.unwrap();
    tx.rollback().await.unwrap();

    let names = store.domain_names().await.unwrap();
    assert!(!names.contains(&"dropped".to_string()), "{names:?}");
    assert!(names.contains(&"after".to_string()), "{names:?}");
}

/// Three writes in a transaction are one use of `pool`, whichever way it
/// ends, and it is over when the transaction is. `waits` is what one `begin`
/// waited for.
async fn a_transaction_is_measured_once(
    recording: &Recording,
    store: &dyn Store,
    pool: &str,
    waits: &[&str],
) {
    for (done, commit) in [(0, true), (1, false)] {
        let tx = store.begin().await.unwrap();
        for name in ["one", "two", "three"] {
            store
                .upsert_domain(name, None, DomainKind::Virtual)
                .await
                .unwrap();
        }
        assert!(store.begin().await.is_err(), "a nested begin is refused");
        assert_eq!(recording.pools(USE).len(), done, "still in use");
        if commit {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        assert_eq!(recording.pools(USE), vec![pool; done + 1]);
        assert_eq!(recording.pools(WAIT), waits.repeat(done + 1));
    }
}

/// A transaction whose guard is dropped is one use, and so is one whose
/// future is dropped in the middle.
async fn a_dropped_transaction_is_measured_once(
    recording: &Recording,
    store: &dyn Store,
    pool: &str,
) {
    let tx = store.begin().await.unwrap();
    std::mem::drop(tx);
    assert_eq!(recording.pools(USE), [pool]);

    {
        let (begun, has_begun) = tokio::sync::oneshot::channel();
        let cut_off = std::pin::pin!(async {
            let tx = store.begin().await.unwrap();
            begun.send(()).unwrap();
            std::future::pending::<()>().await;
            tx.commit().await.unwrap();
        });
        tokio::select! {
            () = cut_off => unreachable!("it never commits"),
            begun = has_begun => begun.unwrap(),
        }
        assert_eq!(recording.pools(USE), [pool], "still in use");
    }
    assert_eq!(recording.pools(USE), [pool, pool]);

    // The next transaction is a use of its own.
    store.begin().await.unwrap().commit().await.unwrap();
    assert_eq!(recording.pools(USE), [pool, pool, pool]);
}

/// A transaction whose task panics is one use, and so is one that returns
/// early because a statement in it failed.
async fn a_transaction_that_ends_badly_is_measured_once(store: Arc<dyn Store>, pool: &str) {
    let domain = store
        .upsert_domain("notes", None, DomainKind::Virtual)
        .await
        .unwrap();
    for name in ["one", "two"] {
        let engram = titled_record(&format!("{name}.md"), name, name);
        store.upsert_engram(domain, &engram).await.unwrap();
    }
    let recording = record_all();

    let panics = tokio::spawn({
        let store = Arc::clone(&store);
        async move {
            let _tx = store.begin().await.unwrap();
            panic!("in the middle of a transaction");
        }
    });
    assert!(panics.await.unwrap_err().is_panic());
    assert_eq!(recording.pools(USE), [pool]);

    let fails = async {
        let tx = store.begin().await?;
        store.rename_engram(domain, "one.md", "two.md").await?;
        tx.commit().await
    };
    let failed = fails.await.unwrap_err().to_string();
    assert!(failed.to_lowercase().contains("unique"), "{failed}");
    assert_eq!(recording.pools(USE), [pool, pool]);

    // Neither left a transaction open.
    store.begin().await.unwrap().commit().await.unwrap();
    assert_eq!(recording.pools(USE), [pool, pool, pool]);
}

#[tokio::test]
async fn a_transaction_is_one_use() {
    let recording = record_all();
    let store = TursoStore::open_in_memory().await.unwrap();
    a_transaction_is_measured_once(&recording, &store, "write turso", &[]).await;
}

#[tokio::test]
async fn a_dropped_transaction_still_ends_its_use() {
    let recording = record_all();
    let store = TursoStore::open_in_memory().await.unwrap();
    a_dropped_transaction_is_measured_once(&recording, &store, "write turso").await;
}

#[tokio::test]
async fn a_transaction_that_ends_badly_is_one_use() {
    let store = Arc::new(TursoStore::open_in_memory().await.unwrap());
    a_transaction_that_ends_badly_is_measured_once(store, "write turso").await;
}

/// Turso writes on its one connection: there is no pool to wait for, and a
/// statement of its own is no transaction.
#[tokio::test]
async fn a_turso_statement_outside_a_transaction_is_not_measured() {
    let recording = record_all();
    let store = TursoStore::open_in_memory().await.unwrap();
    store
        .upsert_domain("one", None, DomainKind::Virtual)
        .await
        .unwrap();
    store.domain_names().await.unwrap();
    assert_eq!(recording.pools(USE).len(), 0);
    assert_eq!(recording.pools(WAIT).len(), 0);
}

#[cfg(feature = "postgres")]
mod postgres {
    use std::time::Duration;

    use crystalline_index::{DomainKind, PostgresStore, ReadStore, Store};

    use crate::db_metrics::{USE, WAIT, record_all};

    const WRITE: &str = "write postgresql";

    async fn open(scratch: &crystalline_index::ScratchSchema) -> PostgresStore {
        PostgresStore::open_in_schema(scratch.url(), scratch.name())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_dropped_transaction_leaves_the_postgres_store_writable() {
        let Some(scratch) = crate::pg::scratch("txd") else {
            return;
        };
        let store = open(&scratch).await;
        super::a_dropped_transaction_rolls_back(&store).await;
    }

    #[tokio::test]
    async fn nesting_is_still_refused_on_postgres() {
        let Some(scratch) = crate::pg::scratch("txn") else {
            return;
        };
        let store = open(&scratch).await;
        super::nesting_is_refused(&store).await;
    }

    /// Store A updates a row inside a transaction and drops its guard
    /// unsettled; store B on the same schema updates the same row within two
    /// seconds, because the dropped transaction was rolled back at once and
    /// its row lock went with it.
    #[tokio::test]
    async fn a_dropped_transaction_frees_its_locks_on_postgres() {
        let Some(scratch) = crate::pg::scratch("txl") else {
            return;
        };
        let a = open(&scratch).await;
        let b = open(&scratch).await;
        b.upsert_domain("held", Some("/held"), DomainKind::File)
            .await
            .unwrap();

        let tx = a.begin().await.unwrap();
        a.upsert_domain("held", Some("/a"), DomainKind::File)
            .await
            .unwrap();
        std::mem::drop(tx);

        tokio::time::timeout(
            Duration::from_secs(2),
            b.upsert_domain("held", Some("/b"), DomainKind::File),
        )
        .await
        .expect("the dropped transaction's row lock is gone")
        .unwrap();
    }

    #[tokio::test]
    async fn a_transaction_is_one_use_on_postgres() {
        let Some(scratch) = crate::pg::scratch("txu") else {
            return;
        };
        let recording = record_all();
        let store = open(&scratch).await;
        super::a_transaction_is_measured_once(&recording, &store, WRITE, &[WRITE]).await;
    }

    #[tokio::test]
    async fn a_dropped_transaction_still_ends_its_use_on_postgres() {
        let Some(scratch) = crate::pg::scratch("txe") else {
            return;
        };
        let recording = record_all();
        let store = open(&scratch).await;
        super::a_dropped_transaction_is_measured_once(&recording, &store, WRITE).await;
    }

    #[tokio::test]
    async fn a_transaction_that_ends_badly_is_one_use_on_postgres() {
        let Some(scratch) = crate::pg::scratch("txb") else {
            return;
        };
        let store = std::sync::Arc::new(open(&scratch).await);
        super::a_transaction_that_ends_badly_is_measured_once(store, WRITE).await;
    }

    /// Outside a transaction each statement borrows a connection: one wait
    /// and one use, also when the statement fails.
    #[tokio::test]
    async fn a_statement_outside_a_transaction_is_one_use_on_postgres() {
        let Some(scratch) = crate::pg::scratch("txs") else {
            return;
        };
        let recording = record_all();
        let store = open(&scratch).await;
        assert_eq!(recording.pools(USE).len(), 0, "the open is not measured");
        store.domain_names().await.unwrap();
        assert_eq!(recording.pools(USE), [WRITE]);
        assert_eq!(recording.pools(WAIT), [WRITE]);

        assert!(store.explain_json("no statement").await.is_err());
        assert_eq!(recording.pools(USE), [WRITE, WRITE]);
        assert_eq!(recording.pools(WAIT), [WRITE, WRITE]);
    }
}
