//! The write transaction's guard on both backends: a `Tx` dropped without
//! commit or rollback (its caller's future cancelled) rolls the transaction
//! back and leaves the store writable, and a second `begin` while a `Tx` is
//! still live is refused. Turso (in-memory) always runs; Postgres runs when
//! `CRYSTALLINE_TEST_POSTGRES_URL` is set.

use crystalline_index::{DomainKind, ReadStore, Store, TursoStore};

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

#[cfg(feature = "postgres")]
mod postgres {
    use std::time::Duration;

    use crystalline_index::{DomainKind, PostgresStore, Store};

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
}
