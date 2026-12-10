//! The dismissals of a Reflection's unreflected folders: one row per folder,
//! kept in the index only (an optimization, not knowledge). A set replaces
//! the folder's row, a delete takes it, and it goes with the domain row and
//! with a wipe. A domain rename keeps it.

use crystalline_index::{DomainId, DomainKind, ReflectionDismissal, Store, TursoStore};

/// Run a body against Turso (always) and Postgres (when configured).
macro_rules! parity {
    ($name:ident, $body:path) => {
        #[tokio::test]
        async fn $name() {
            {
                let store = TursoStore::open_in_memory().await.unwrap();
                $body(&store).await;
            }
            #[cfg(feature = "postgres")]
            {
                if let Some(scratch) = crate::pg::scratch("dm") {
                    let store = crystalline_index::PostgresStore::open_in_schema(
                        scratch.url(),
                        scratch.name(),
                    )
                    .await
                    .expect("open the postgres test schema");
                    $body(&store).await;
                }
            }
        }
    };
}

async fn domain(store: &dyn Store, name: &str) -> DomainId {
    store
        .upsert_domain(name, Some(&format!("/k/{name}")), DomainKind::File)
        .await
        .unwrap()
}

fn dismissal(folder: &str, version: &str) -> ReflectionDismissal {
    ReflectionDismissal {
        folder: folder.to_string(),
        version: version.to_string(),
        by: "ada".to_string(),
        at: "2026-12-10T10:00:00Z".to_string(),
    }
}

async fn set_replace_read_and_delete(store: &dyn Store) {
    let eng = domain(store, "eng").await;
    let ops = domain(store, "ops").await;
    assert!(store.reflection_dismissals(eng).await.unwrap().is_empty());

    let tools = dismissal("tools", "v1");
    // The folder of root-level engrams is the empty name.
    let root = dismissal("", "v-root");
    store.set_reflection_dismissal(eng, &tools).await.unwrap();
    store.set_reflection_dismissal(eng, &root).await.unwrap();
    store
        .set_reflection_dismissal(ops, &dismissal("tools", "v-ops"))
        .await
        .unwrap();
    // A second set replaces the folder's row.
    let tools2 = ReflectionDismissal {
        by: "grace".to_string(),
        ..dismissal("tools", "v2")
    };
    store.set_reflection_dismissal(eng, &tools2).await.unwrap();
    assert_eq!(
        store.reflection_dismissals(eng).await.unwrap(),
        vec![root.clone(), tools2.clone()],
        "sorted by folder, the newest set of each folder"
    );
    assert_eq!(
        store.reflection_dismissals(ops).await.unwrap(),
        vec![dismissal("tools", "v-ops")],
        "each domain keeps its own"
    );

    assert!(
        store
            .delete_reflection_dismissal(eng, "tools")
            .await
            .unwrap()
    );
    assert!(
        !store
            .delete_reflection_dismissal(eng, "tools")
            .await
            .unwrap(),
        "nothing left to delete"
    );
    assert!(store.delete_reflection_dismissal(eng, "").await.unwrap());
    assert!(store.reflection_dismissals(eng).await.unwrap().is_empty());
    assert_eq!(store.reflection_dismissals(ops).await.unwrap().len(), 1);
}

parity!(
    a_dismissal_is_set_replaced_read_and_deleted,
    set_replace_read_and_delete
);

async fn domain_rename_and_drop(store: &dyn Store) {
    let eng = domain(store, "eng").await;
    let tools = dismissal("tools", "v1");
    store.set_reflection_dismissal(eng, &tools).await.unwrap();
    store.rename_domain_row("eng", "platform").await.unwrap();
    let platform = store.domain_id("platform").await.unwrap().unwrap();
    assert_eq!(
        store.reflection_dismissals(platform).await.unwrap(),
        vec![tools],
        "the dismissal is the domain row's, so a rename keeps it"
    );
    store.clear_domain(platform).await.unwrap();
    assert!(store.drop_empty_domain_row("platform").await.unwrap());
    // The id may come back for the next registration of the name: nothing
    // of the dropped row's dismissals may come with it.
    let again = domain(store, "platform").await;
    assert!(store.reflection_dismissals(again).await.unwrap().is_empty());
}

parity!(
    a_rename_keeps_a_dismissal_and_a_dropped_domain_takes_it,
    domain_rename_and_drop
);

async fn wiped(store: &dyn Store) {
    let eng = domain(store, "eng").await;
    store
        .set_reflection_dismissal(eng, &dismissal("tools", "v1"))
        .await
        .unwrap();
    store.wipe().await.unwrap();
    let eng = domain(store, "eng").await;
    assert!(store.reflection_dismissals(eng).await.unwrap().is_empty());
}

parity!(a_wipe_takes_the_dismissals, wiped);
