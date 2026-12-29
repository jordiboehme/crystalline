//! The engine's read connections: which verbs read beside the writer, what
//! they see while the writer holds a transaction open, and the debug check
//! that keeps a reader out of one.
//!
//! The stores here are opened with read connections explicitly
//! (`TursoStore::open_with_readers`), so the suite says the same thing with
//! `CRYSTALLINE_READ_CONNECTIONS=0` set.

use std::sync::Arc;
use std::time::Duration;

use crystalline_core::config::{DomainEntry, GlobalConfig, ResponseFormat, ServiceConfig};
use crystalline_index::{DomainKind, Store, StoreLock, TursoStore};
use crystalline_service::params::{ReadParams, SearchParams, WriteParams};
use crystalline_service::{Engine, Scope};
use serde_json::Value;

/// How long a read may take beside a held writer before the test calls it
/// waiting. Generous: a waiting read waits for good.
const ANSWER: Duration = Duration::from_secs(10);

/// An engine over a file store with `readers` read connections and one
/// virtual domain, `open`.
async fn engine(readers: usize) -> (tempfile::TempDir, Arc<Engine>) {
    let tmp = tempfile::tempdir().unwrap();
    let store = TursoStore::open_with_readers(&tmp.path().join("index.db"), readers)
        .await
        .unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("open".to_string(), DomainEntry::virtual_domain());
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    let config_path = tmp.path().join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let engine = Arc::new(Engine::new(store, cfg, None, Some(config_path)));
    (tmp, engine)
}

fn write(title: &str, content: &str) -> WriteParams {
    WriteParams {
        path: None,
        base64: None,
        domain: "open".to_string(),
        title: title.to_string(),
        content: Some(content.to_string()),
        folder: None,
        engram_type: None,
        tags: vec!["t".to_string()],
        status: None,
        metadata: None,
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

async fn search(engine: &Engine, query: &str) -> Vec<String> {
    let out = engine
        .search_engrams(
            &SearchParams {
                query: Some(query.to_string()),
                search_type: Some("text".to_string()),
                ..SearchParams::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    out["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["permalink"].as_str().unwrap().to_string())
        .collect()
}

async fn read(engine: &Engine, identifier: &str) -> Value {
    engine
        .read_engram(
            &ReadParams {
                identifier: identifier.to_string(),
                domain: Some("open".to_string()),
                ..ReadParams::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap()
}

/// Run `f` on another task while this one holds the writer with a write
/// transaction open and an uncommitted domain row in it, then roll it back.
/// The answer must come while the writer is held.
async fn beside_held_writer<T, F>(engine: &Arc<Engine>, f: F) -> T
where
    T: Send + 'static,
    F: std::future::Future<Output = T> + Send + 'static,
{
    let store = engine.store();
    let writer = store.lock().await;
    let writer_tx = writer.begin().await.unwrap();
    writer
        .upsert_domain("uncommitted", None, DomainKind::Virtual)
        .await
        .unwrap();
    let answer = tokio::time::timeout(ANSWER, tokio::spawn(f)).await;
    writer_tx.rollback().await.unwrap();
    drop(writer);
    answer
        .expect("the read answered while the writer was held")
        .unwrap()
}

/// The status counts through the read connections: it answers while the
/// writer is held, without the rows of the open transaction, and the status
/// after a write holds what was written.
async fn the_status_waits_for_no_writer(engine: Arc<Engine>) {
    let counted = |status: &Value| {
        let open = status["domains"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "open")
            .unwrap_or_else(|| panic!("{status}"));
        (
            open["engrams"].as_i64().unwrap(),
            open["relations"].as_i64().unwrap(),
            status["embeddings"]["total_chunks"].as_i64().unwrap(),
            status["embeddings"]["backlog"].as_i64().unwrap(),
        )
    };
    for n in 1..=3 {
        engine
            .write_engram(&write(
                &format!("Note {n}"),
                "One paragraph.\n\n- relates_to [[nowhere]]",
            ))
            .await
            .unwrap();
        let before = engine.status_report().await.unwrap();
        assert_eq!(counted(&before), (n, n, n, n), "{before}");
        let during = {
            let engine = engine.clone();
            beside_held_writer(&engine.clone(), async move {
                engine.status_report().await.unwrap()
            })
            .await
        };
        assert_eq!(during["domains"], before["domains"]);
        assert_eq!(during["embeddings"], before["embeddings"]);
    }
}

#[tokio::test]
async fn the_status_answers_beside_a_held_writer_on_turso() {
    let (_tmp, engine) = engine(2).await;
    the_status_waits_for_no_writer(engine).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn the_status_answers_beside_a_held_writer_on_postgres() {
    let Some(scratch) = crate::support::scratch_schema("cs") else {
        return;
    };
    let store = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("open".to_string(), DomainEntry::virtual_domain());
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        None,
    ));
    the_status_waits_for_no_writer(engine).await;
}

#[tokio::test]
async fn the_reader_of_a_store_without_read_connections_reads_through_the_writer() {
    let (_tmp, engine) = engine(0).await;
    engine
        .store()
        .lock()
        .await
        .upsert_domain("one", None, DomainKind::Virtual)
        .await
        .unwrap();
    assert_eq!(
        engine.reader().domain_names().await.unwrap(),
        vec!["one".to_string()]
    );
}

/// The engine finds the lock of a store that was just opened free and takes
/// its read connections, so a read waits for nothing. Without them the read
/// takes the lock like a write.
#[tokio::test]
async fn a_read_takes_the_store_lock_only_without_read_connections() {
    use crystalline_core::metrics::{Options, testing};

    let recording = testing::record_all(Options { domains: false });
    let counts = || {
        ["wait", "hold"].map(|what| {
            let name = format!("crystalline.store.lock.{what}");
            recording.points(&name).len()
        })
    };
    for (readers, taken) in [(1, 0), (0, 1)] {
        let (_tmp, engine) = engine(readers).await;
        let [waits, holds] = counts();
        engine.reader().domain_names().await.unwrap();
        assert_eq!(counts(), [waits + taken, holds + taken], "{readers}");
    }
}

#[cfg(debug_assertions)]
#[tokio::test]
#[should_panic(expected = "a reader was used inside an open write transaction")]
async fn a_reader_asked_for_inside_an_open_write_transaction_panics_in_a_debug_build() {
    let (_tmp, engine) = engine(0).await;
    // On a task of its own, as every daemon request runs: the check knows
    // a transaction by the task that opened it.
    let outcome = tokio::spawn(async move {
        let store = engine.store();
        let writer = store.lock().await;
        let _tx = writer.begin().await.unwrap();
        let _ = engine.reader();
    })
    .await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_answers_while_the_writer_holds_an_open_transaction() {
    let (_tmp, engine) = engine(4).await;
    engine
        .write_engram(&write(
            "Docking clamps",
            "The clamps misread below eight degrees.",
        ))
        .await
        .unwrap();
    let hits = {
        let engine = engine.clone();
        beside_held_writer(
            &engine.clone(),
            async move { search(&engine, "clamps").await },
        )
        .await
    };
    assert_eq!(hits, vec!["docking-clamps".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_then_a_search_in_one_caller_finds_the_new_engram() {
    let (_tmp, engine) = engine(4).await;
    for i in 0..10 {
        let title = format!("Note {i} quokka");
        engine
            .write_engram(&write(&title, &format!("body {i} quokka")))
            .await
            .unwrap();
        let hits = search(&engine, "quokka").await;
        assert_eq!(hits.len(), i + 1, "the write before is found: {hits:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_answers_while_the_writer_holds_an_open_transaction() {
    let (_tmp, engine) = engine(4).await;
    engine
        .write_engram(&write(
            "Docking clamps",
            "The clamps misread below eight degrees.",
        ))
        .await
        .unwrap();
    let out = {
        let engine = engine.clone();
        beside_held_writer(&engine.clone(), async move {
            read(&engine, "docking-clamps").await
        })
        .await
    };
    assert_eq!(out["title"], "Docking clamps");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_context_answers_while_the_writer_holds_an_open_transaction() {
    let (_tmp, engine) = engine(4).await;
    engine
        .write_engram(&write("Docking clamps", "Clamp notes. See [[Thrust cut]]."))
        .await
        .unwrap();
    engine
        .write_engram(&write("Thrust cut", "Cut thrust on the green tone."))
        .await
        .unwrap();
    let out = {
        let engine = engine.clone();
        beside_held_writer(&engine.clone(), async move {
            engine
                .build_context(
                    &crystalline_service::params::ContextParams {
                        anchor: "crystalline://open/docking-clamps".to_string(),
                        depth: None,
                        domains: Vec::new(),
                        timeframe: None,
                        max_related: None,
                    },
                    &Scope::Unrestricted,
                )
                .await
                .unwrap()
        })
        .await
    };
    let text = out.to_string();
    assert!(text.contains("thrust-cut"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_references_after_a_move_are_current() {
    let (_tmp, engine) = engine(4).await;
    engine
        .write_engram(&write("Thrust cut", "Cut thrust on the green tone."))
        .await
        .unwrap();
    engine
        .write_engram(&write("Docking clamps", "Clamp notes. See [[thrust-cut]]."))
        .await
        .unwrap();
    engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                identifier: "docking-clamps".to_string(),
                domain: "open".to_string(),
                destination: "ops/docking-clamps".to_string(),
                destination_domain: None,
                permalink: None,
                update_links: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let out = read(&engine, "thrust-cut").await;
    let text = out.to_string();
    assert!(
        text.contains("ops/docking-clamps"),
        "the reader sees the moved source at once: {text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_listing_verbs_answer_while_the_writer_holds_an_open_transaction() {
    use crystalline_service::params::{
        BrowseParams, ListDomainsParams, RecentParams, VocabularyParams,
    };
    let (_tmp, engine) = engine(4).await;
    engine
        .write_engram(&write(
            "Docking clamps",
            "The clamps misread below eight degrees.",
        ))
        .await
        .unwrap();
    let out = {
        let engine = engine.clone();
        beside_held_writer(&engine.clone(), async move {
            let scope = Scope::Unrestricted;
            let browse = engine
                .browse_domain(
                    &BrowseParams {
                        domain: "open".to_string(),
                        path: None,
                        depth: None,
                        glob: None,
                    },
                    &scope,
                )
                .await
                .unwrap();
            let recent = engine
                .recent_activity(
                    &RecentParams {
                        domains: Vec::new(),
                        timeframe: None,
                        types: Vec::new(),
                    },
                    &scope,
                )
                .await
                .unwrap();
            let vocabulary = engine
                .vocabulary(&VocabularyParams::default(), &scope)
                .await
                .unwrap();
            let domains = engine
                .list_domains(&ListDomainsParams::default(), &scope)
                .await
                .unwrap();
            [browse, recent, vocabulary, domains].map(|v| v.to_string())
        })
        .await
    };
    for (verb, text) in ["browse", "recent", "vocabulary"].iter().zip(&out) {
        assert!(
            text.contains("docking-clamps") || text.contains("\"t\""),
            "{verb}: {text}"
        );
    }
    assert!(out[3].contains("open"), "list_domains: {}", out[3]);
}
