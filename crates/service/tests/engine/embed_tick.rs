//! The daemon's embed self-heal tick. The embed worker is event-driven: a
//! transient provider failure consumes its signal and strands the backlog until
//! the next write. This periodic tick re-fires the worker while a backlog
//! remains and stays silent when there is none, and exits on shutdown. The
//! engine's own pass is covered here too: it pages the backlog and skips a
//! batch the provider rejects instead of stranding the rest.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::support::CountingEmbedder;
use crystalline_core::config::{DomainEntry, GlobalConfig};
use crystalline_core::metrics;
use crystalline_index::{EmbeddingProvider, Store, StoreLock, TursoStore};
use crystalline_service::daemon::run_embed_tick;
use crystalline_service::engine::Engine;
use crystalline_service::params::*;

/// An engine over a config with a single virtual domain named `notes`.
fn virtual_engine(store: Arc<StoreLock<dyn Store>>) -> Engine {
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    Engine::new(store, cfg, None, None)
}

fn write_params(title: &str, content: &str) -> WriteParams {
    WriteParams {
        path: None,
        base64: None,
        domain: "notes".to_string(),
        title: title.to_string(),
        content: Some(content.to_string()),
        folder: None,
        engram_type: None,
        tags: Vec::new(),
        status: None,
        metadata: None,
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

#[tokio::test]
async fn tick_refires_the_worker_while_a_backlog_remains() {
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let (embed_tx, mut embed_rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Arc::new(virtual_engine(store).with_embed_channel(embed_tx));

    // A written engram is chunked but, with no provider, never embedded, so the
    // backlog is non-empty. The write itself schedules one pass on the wired
    // channel; drain that so only a tick-driven signal is left to observe.
    engine
        .write_engram(&write_params(
            "Note",
            "the body of a note that produces a chunk",
        ))
        .await
        .unwrap();
    while embed_rx.try_recv().is_ok() {}
    assert!(
        engine.embedding_backlog().await.unwrap() > 0,
        "the write left an unembedded backlog"
    );

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(run_embed_tick(
        engine.clone(),
        Duration::from_millis(25),
        shutdown_rx,
    ));

    // The tick must re-fire the worker within the window.
    let signal = tokio::time::timeout(Duration::from_secs(1), embed_rx.recv()).await;
    assert!(
        signal.is_ok_and(|v| v.is_some()),
        "a tick re-fires the worker while a backlog remains"
    );

    // Shutdown mirrors the other periodic tasks: the task exits promptly.
    shutdown_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("the tick task exits when shutdown is signaled")
        .unwrap();
}

#[tokio::test]
async fn tick_stays_silent_with_no_backlog() {
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let (embed_tx, mut embed_rx) = tokio::sync::mpsc::unbounded_channel();
    // Nothing is written, so nothing is chunked and the backlog is empty.
    let engine = Arc::new(virtual_engine(store).with_embed_channel(embed_tx));
    assert_eq!(
        engine.embedding_backlog().await.unwrap(),
        0,
        "an empty index has an empty backlog"
    );

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(run_embed_tick(
        engine.clone(),
        Duration::from_millis(25),
        shutdown_rx,
    ));

    // Several tick periods pass with an empty backlog; the worker is never fired.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        embed_rx.try_recv().is_err(),
        "an empty backlog fires no tick signal"
    );

    shutdown_tx.send(true).unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
}

// --- WAL hygiene -------------------------------------------------------------

/// The WAL sidecar path turso writes next to a local db file. Mirrors the CLI
/// test helpers in crates/cli/tests/knowledge/data.rs.
fn wal_path(db: &Path) -> PathBuf {
    let mut s = db.as_os_str().to_os_string();
    s.push("-wal");
    PathBuf::from(s)
}

/// True when the WAL sidecar is either absent or truncated to 0 bytes - the
/// two shapes `PRAGMA wal_checkpoint(TRUNCATE)` can leave behind.
fn wal_is_truncated(db: &Path) -> bool {
    match std::fs::metadata(wal_path(db)) {
        Ok(meta) => meta.len() == 0,
        Err(_) => true,
    }
}

#[tokio::test]
async fn checkpoint_wal_truncates_the_sidecar() {
    // A real file-backed db: the sidecar this test asserts on does not exist
    // for an in-memory store.
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let store = TursoStore::open(&db).await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = virtual_engine(store);

    engine
        .write_engram(&write_params(
            "Note",
            "a body long enough to leave a non-empty WAL sidecar before the checkpoint",
        ))
        .await
        .unwrap();
    assert!(
        !wal_is_truncated(&db),
        "the write left the WAL non-empty: {:?}",
        std::fs::metadata(wal_path(&db)).map(|m| m.len())
    );

    engine.checkpoint_wal().await;
    assert!(
        wal_is_truncated(&db),
        "checkpoint_wal truncates the sidecar: {:?}",
        std::fs::metadata(wal_path(&db)).map(|m| m.len())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn embed_worker_checkpoints_the_wal_after_a_pass() {
    // A real file-backed db, driven through the same run_embed_worker loop the
    // daemon spawns, so this exercises the post-embed-pass checkpoint call
    // site, not just Engine::checkpoint_wal in isolation.
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let store = TursoStore::open(&db).await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let (embed_tx, embed_rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Arc::new(virtual_engine(store).with_embed_channel(embed_tx));
    let embedder = Arc::new(CountingEmbedder::new());
    engine.set_provider(embedder.clone());

    tokio::spawn(crystalline_service::engine::run_embed_worker(
        engine.clone(),
        embed_rx,
    ));

    // write_engram indexes and chunks synchronously and nudges the wired
    // channel once it has; the explicit request below is kept anyway, so this
    // test observes the checkpoint whether the pass it watches is the write's
    // or its own. The spawned worker consumes the signal, embeds via the
    // provider and, per the change under test, checkpoints the WAL once the
    // pass embeds a non-zero count.
    engine
        .write_engram(&write_params(
            "Note",
            "the body of a note that produces a chunk for the worker to embed",
        ))
        .await
        .unwrap();
    assert!(
        engine.request_embed(),
        "the wired channel accepts the request"
    );

    for _ in 0..200 {
        if embedder.calls.load(std::sync::atomic::Ordering::SeqCst) > 0 && wal_is_truncated(&db) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "the embed worker never checkpointed the WAL after its pass: embed calls={}, wal={:?}",
        embedder.calls.load(std::sync::atomic::Ordering::SeqCst),
        std::fs::metadata(wal_path(&db)).map(|m| m.len())
    );
}

#[tokio::test]
async fn embed_pending_pages_the_backlog_and_embeds_each_chunk_once() {
    // Ten one-chunk engrams driven with a page size of three, so the pass spans
    // several full pages and ends on a short one. The backlog is walked by
    // keyset cursor, so a paged pass must embed every chunk exactly once.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = Arc::new(virtual_engine(store));
    let embedder = Arc::new(CountingEmbedder::new());
    engine.set_provider(embedder.clone());

    for i in 0..10 {
        engine
            .write_engram(&write_params(
                &format!("Note {i:02}"),
                &format!("the body of note number {i:02}"),
            ))
            .await
            .unwrap();
    }
    let backlog = engine.embedding_backlog().await.unwrap();
    assert_eq!(backlog, 10, "one chunk per note is outstanding");

    let embedded = engine.embed_pending_with_page(3).await.unwrap();
    assert_eq!(embedded, backlog, "every chunk embedded exactly once");
    assert_eq!(
        engine.embedding_backlog().await.unwrap(),
        0,
        "the paged pass drains the backlog"
    );
    // One provider call per page (a page is well under the batch size), so the
    // pass really did span four pages rather than one snapshot.
    assert_eq!(
        embedder.calls.load(std::sync::atomic::Ordering::SeqCst),
        4,
        "ten chunks at a page size of three is four pages"
    );
    // A second pass has nothing left to do.
    assert_eq!(engine.embed_pending_with_page(3).await.unwrap(), 0);
}

/// An embedder that takes three texts per call and records each call's size.
struct ThreeAtATime {
    sizes: std::sync::Mutex<Vec<usize>>,
}

#[async_trait::async_trait]
impl crystalline_index::EmbeddingProvider for ThreeAtATime {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        self.sizes.lock().unwrap().push(texts.len());
        Ok(vec![vec![0.1_f32; 4]; texts.len()])
    }

    fn model_id(&self) -> &str {
        "test-model"
    }

    fn dims(&self) -> usize {
        4
    }

    fn max_input_tokens(&self) -> usize {
        512
    }

    fn batch_size(&self) -> usize {
        3
    }
}

#[tokio::test]
async fn embed_pending_sends_batches_of_the_providers_size() {
    // Ten one-chunk engrams on one page: the engine's pass splits the page by
    // the provider's batch size, not by a fixed size of its own.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = Arc::new(virtual_engine(store));
    let embedder = Arc::new(ThreeAtATime {
        sizes: std::sync::Mutex::new(Vec::new()),
    });
    engine.set_provider(embedder.clone());

    for i in 0..10 {
        engine
            .write_engram(&write_params(
                &format!("Note {i:02}"),
                &format!("the body of note number {i:02}"),
            ))
            .await
            .unwrap();
    }

    assert_eq!(engine.embed_pending_with_page(100).await.unwrap(), 10);
    assert_eq!(*embedder.sizes.lock().unwrap(), vec![3, 3, 3, 1]);
}

/// Takes two texts per call. Each call says that it came, then waits until it
/// may answer.
struct HeldEmbedder {
    asked: tokio::sync::mpsc::UnboundedSender<usize>,
    answer: tokio::sync::Semaphore,
}

#[async_trait::async_trait]
impl EmbeddingProvider for HeldEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        self.asked.send(texts.len()).unwrap();
        self.answer.acquire().await.unwrap().forget();
        Ok(vec![vec![0.1_f32; 4]; texts.len()])
    }

    fn model_id(&self) -> &str {
        "test-model"
    }

    fn dims(&self) -> usize {
        4
    }

    fn max_input_tokens(&self) -> usize {
        512
    }

    fn batch_size(&self) -> usize {
        2
    }
}

/// The backlog metric now, by its kind.
fn backlog_metric(recording: &metrics::testing::Recording) -> Vec<(String, f64)> {
    recording
        .points("crystalline.embedding.backlog")
        .into_iter()
        .map(|point| (point.tags[0].1.clone(), point.value))
        .collect()
}

/// Index `pages` Reflection pages of the domain `notes`, one chunk each.
async fn index_reflection_pages(store: &StoreLock<dyn Store>, pages: usize) {
    let store = store.lock().await;
    let did = store.domain_id("notes").await.unwrap().unwrap();
    for i in 0..pages {
        let content = format!("## S\n<!-- r:aaaa111{i} -->\n\npage body {i}\n");
        let row = crystalline_index::ReflectionRow {
            path: format!("p{i}.md"),
            title: format!("P{i}"),
            sha256: String::new(),
            size: content.len() as u64,
            modified: String::new(),
            content,
        };
        crystalline_index::reflection::index_reflection_row(
            &*store,
            did,
            &row,
            &crystalline_index::ChunkParams::default(),
        )
        .await
        .unwrap();
    }
}

/// The pass takes each batch off the number it read at its start and never
/// asks the store again: the engram written during the last batch of engrams
/// is in the store's count, and only the next read brings it into the metric.
/// The Reflection pages count down on their own, after the engrams.
#[tokio::test]
async fn an_embed_pass_counts_its_backlog_down_without_asking_the_store() {
    let recording = metrics::testing::record_all(metrics::Options { domains: false });
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = virtual_engine(store.clone());
    for i in 0..3 {
        engine
            .write_engram(&write_params(
                &format!("Note {i}"),
                &format!("the body of note number {i}"),
            ))
            .await
            .unwrap();
    }
    index_reflection_pages(&store, 3).await;
    let (asked, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let provider = Arc::new(HeldEmbedder {
        asked,
        answer: tokio::sync::Semaphore::new(0),
    });
    engine.set_provider(provider.clone());
    let left = |engrams: f64, reflections: f64| {
        [
            ("engram".to_string(), engrams),
            ("reflection".to_string(), reflections),
        ]
    };

    let (embedded, ()) = tokio::join!(engine.embed_pending(), async {
        assert_eq!(calls.recv().await, Some(2));
        assert_eq!(backlog_metric(&recording), left(3.0, 3.0));
        provider.answer.add_permits(1);
        assert_eq!(calls.recv().await, Some(1));
        assert_eq!(backlog_metric(&recording), left(1.0, 3.0));
        let late = write_params("Late", "a note written while the pass runs");
        engine.write_engram(&late).await.unwrap();
        provider.answer.add_permits(1);
        assert_eq!(calls.recv().await, Some(2));
        assert_eq!(backlog_metric(&recording), left(0.0, 3.0));
        provider.answer.add_permits(1);
        assert_eq!(calls.recv().await, Some(1));
        assert_eq!(backlog_metric(&recording), left(0.0, 1.0));
        provider.answer.add_permits(1);
    });
    assert_eq!(embedded.unwrap(), 6);
    assert_eq!(backlog_metric(&recording), left(0.0, 0.0));
    assert_eq!(engine.embedding_backlog().await.unwrap(), 1);
    assert_eq!(backlog_metric(&recording), left(1.0, 0.0));
}

/// Out of reach for its first call, then like [`PoisonEmbedder`].
struct ComesBackEmbedder {
    down: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl EmbeddingProvider for ComesBackEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        if self.down.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(crystalline_index::IndexError::RemoteUnavailable(
                "down".into(),
            ));
        }
        PoisonEmbedder.embed(texts).await
    }
    fn model_id(&self) -> &str {
        PoisonEmbedder.model_id()
    }
    fn dims(&self) -> usize {
        PoisonEmbedder.dims()
    }
    fn max_input_tokens(&self) -> usize {
        PoisonEmbedder.max_input_tokens()
    }
}

/// What was not embedded stays in the metric: everything while the provider
/// is down, later the batch it rejects. The first good batch after a pause is
/// taken off once, though the pass reads the backlog again after it.
#[tokio::test(start_paused = true)]
async fn a_batch_that_fails_stays_in_the_embedding_backlog_metric() {
    let recording = metrics::testing::record_all(metrics::Options { domains: false });
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = virtual_engine(Arc::new(StoreLock::new(store)));
    engine.set_provider(Arc::new(ComesBackEmbedder { down: true.into() }));
    for (i, body) in ["a good body", "a fine body", "a POISON body"]
        .into_iter()
        .enumerate()
    {
        engine
            .write_engram(&write_params(&format!("Note {i}"), body))
            .await
            .unwrap();
    }
    let engrams = |left: f64| ("engram".to_string(), left);

    assert_eq!(engine.embed_pending_with_page(1).await.unwrap(), 0);
    assert_eq!(backlog_metric(&recording)[0], engrams(3.0));

    let (pause, _) = engine.embed_paused().expect("the provider was down");
    tokio::time::advance(pause).await;
    assert_eq!(engine.embed_pending_with_page(1).await.unwrap(), 2);
    assert_eq!(backlog_metric(&recording)[0], engrams(1.0));
}

#[tokio::test]
async fn embed_pending_walks_each_chunk_table_with_its_own_cursor() {
    // Ten one-chunk engrams and three one-chunk reflection pages, paged at
    // three. The engram walk ends with its cursor at the last engram id; a
    // cursor carried into the reflection table would skip every reflection
    // chunk whose own id sits below it, which is all of them here.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = Arc::new(virtual_engine(store.clone()));
    let embedder = Arc::new(CountingEmbedder::new());
    engine.set_provider(embedder.clone());

    for i in 0..10 {
        engine
            .write_engram(&write_params(
                &format!("Note {i:02}"),
                &format!("the body of note number {i:02}"),
            ))
            .await
            .unwrap();
    }
    index_reflection_pages(&store, 3).await;

    let embedded = engine.embed_pending_with_page(3).await.unwrap();
    assert_eq!(
        embedded, 13,
        "ten engram chunks and three reflection chunks"
    );
    let store = store.lock().await;
    for table in crystalline_index::ChunkTable::ALL {
        let cov = store.embedding_coverage_of(*table).await.unwrap();
        assert_eq!(cov.embedded_chunks, cov.total_chunks, "{table:?}: {cov:?}");
    }
}

/// An embedder that rejects any batch holding a text with the poison marker,
/// the shape of a chunk the real provider chokes on.
struct PoisonEmbedder;

#[async_trait::async_trait]
impl crystalline_index::EmbeddingProvider for PoisonEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        if texts.iter().any(|t| t.contains("POISON")) {
            return Err(crystalline_index::IndexError::Embedding(
                "this batch is poisoned".into(),
            ));
        }
        Ok(vec![vec![0.1_f32; 4]; texts.len()])
    }
    fn model_id(&self) -> &str {
        "test-model"
    }
    fn dims(&self) -> usize {
        4
    }
    fn max_input_tokens(&self) -> usize {
        512
    }
}

#[tokio::test]
async fn a_rejected_batch_never_starves_the_backlog() {
    // A chunk the provider chokes on must not strand everything queued behind
    // it: the field symptom this guards is a backlog stuck at a handful of
    // chunks for days. A page size of one makes every batch a single chunk, so
    // exactly the poisoned chunk survives the pass unembedded.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = Arc::new(virtual_engine(store));
    engine.set_provider(Arc::new(PoisonEmbedder));

    for i in 0..6 {
        let body = if i == 3 {
            "a POISON body the provider rejects".to_string()
        } else {
            format!("the body of note number {i:02}")
        };
        engine
            .write_engram(&write_params(&format!("Note {i:02}"), &body))
            .await
            .unwrap();
    }

    let embedded = engine.embed_pending_with_page(1).await.unwrap();
    assert_eq!(embedded, 5, "every healthy chunk embedded");
    assert_eq!(
        engine.embedding_backlog().await.unwrap(),
        1,
        "the poisoned chunk stays in the backlog, visible for a later pass"
    );
}

#[tokio::test]
async fn the_prune_runs_only_once_the_active_model_covers_every_chunk() {
    // Below full coverage the pass must not clear anything: the chunks it has
    // not reached yet still carry the previous model's vectors, and they are
    // what search and the neighbours are answering from until it does.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = Arc::new(virtual_engine(store));
    engine.set_provider(Arc::new(PoisonEmbedder));

    for i in 0..4 {
        let body = if i == 2 {
            "a POISON body the provider rejects".to_string()
        } else {
            format!("the body of note number {i:02}")
        };
        engine
            .write_engram(&write_params(&format!("Note {i:02}"), &body))
            .await
            .unwrap();
    }
    engine.embed_pending_with_page(1).await.unwrap();
    assert_eq!(
        engine.embedding_backlog().await.unwrap(),
        1,
        "the poisoned chunk keeps coverage short of complete"
    );
    assert_eq!(
        engine.prune_stale_embeddings_if_complete().await.unwrap(),
        None,
        "the trigger does not fire below full coverage"
    );
}

#[tokio::test]
async fn a_pass_that_completes_coverage_reaches_the_prune_and_reports_it() {
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = Arc::new(virtual_engine(store));
    engine.set_provider(Arc::new(CountingEmbedder::new()));

    for i in 0..3 {
        engine
            .write_engram(&write_params(
                &format!("Note {i:02}"),
                &format!("the body of note number {i:02}"),
            ))
            .await
            .unwrap();
    }
    let outcome = engine.embed_pending_outcome().await.unwrap();
    match outcome {
        crystalline_service::engine::EmbedOutcome::Embedded { chunks, pruned } => {
            assert_eq!(chunks, 3);
            // Nothing stale was there to clear; what this pins is that the
            // pass reached the prune and carried its count out.
            assert_eq!(pruned, 0);
        }
        other => panic!("expected an Embedded outcome, got {other:?}"),
    }
    assert_eq!(
        engine.prune_stale_embeddings_if_complete().await.unwrap(),
        Some(0),
        "at full coverage the trigger fires and finds nothing left of another model"
    );

    // Seeded stale state, the shape a scoped pass in a shared database leaves:
    // the trigger clears it and says how much.
    {
        let store = engine.store();
        let store = store.lock().await;
        let jobs = store
            .chunks_needing_embedding("some-other-model", None, 64, None)
            .await
            .unwrap();
        let rows: Vec<crystalline_index::EmbeddingRow> = jobs
            .iter()
            .take(1)
            .map(|j| crystalline_index::EmbeddingRow {
                chunk_id: j.chunk_id,
                dims: 4,
                embedding: vec![0.5_f32; 4],
            })
            .collect();
        store
            .store_embeddings(&rows, "some-other-model")
            .await
            .unwrap();
    }
    // One chunk now belongs to another model, so coverage is short again.
    assert_eq!(
        engine.prune_stale_embeddings_if_complete().await.unwrap(),
        None,
        "a chunk taken by another model puts the active model below full coverage"
    );
    assert_eq!(
        engine.embed_pending().await.unwrap(),
        1,
        "and back in the backlog"
    );
    assert_eq!(
        engine.prune_stale_embeddings_if_complete().await.unwrap(),
        Some(0)
    );
}

#[tokio::test]
async fn a_single_model_index_at_full_coverage_issues_no_prune_statement() {
    // The statement is a scan of the chunk table, and under the full-coverage
    // gate a single-model index has already proved there is nothing for it to
    // match: every chunk carries the active model. A pass runs on every write,
    // so issuing it anyway is a scan per write for nothing.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = Arc::new(virtual_engine(store));
    engine.set_provider(Arc::new(CountingEmbedder::new()));

    for i in 0..3 {
        engine
            .write_engram(&write_params(
                &format!("Note {i:02}"),
                &format!("the body of note number {i:02}"),
            ))
            .await
            .unwrap();
    }
    engine.embed_pending().await.unwrap();
    assert_eq!(
        engine.prune_stale_embeddings_if_complete().await.unwrap(),
        Some(0),
        "the trigger still fires and still reports nothing cleared"
    );
    assert_eq!(
        engine.prune_statements_issued(),
        0,
        "and no statement was sent to the store"
    );
}

#[tokio::test]
async fn an_index_with_a_second_embedding_group_still_issues_the_prune() {
    // The one shape that reaches the gate with the snapshot showing more than
    // one group: the active model at two widths, which is what a dims change
    // leaves behind. The snapshot no longer proves the index is clean, so the
    // statement runs.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = Arc::new(virtual_engine(store));
    engine.set_provider(Arc::new(CountingEmbedder::new()));

    for i in 0..3 {
        engine
            .write_engram(&write_params(
                &format!("Note {i:02}"),
                &format!("the body of note number {i:02}"),
            ))
            .await
            .unwrap();
    }
    engine.embed_pending().await.unwrap();
    assert_eq!(engine.prune_statements_issued(), 0, "the clean case first");

    // One chunk re-embedded at another width under the same model.
    let model = engine.model_id().to_string();
    {
        let store = engine.store();
        let store = store.lock().await;
        let chunk = store
            .chunks_needing_embedding("another-model", None, 64, None)
            .await
            .unwrap()
            .remove(0)
            .chunk_id;
        store
            .store_embeddings(
                &[crystalline_index::EmbeddingRow {
                    chunk_id: chunk,
                    dims: 8,
                    embedding: vec![0.25_f32; 8],
                }],
                &model,
            )
            .await
            .unwrap();
    }

    assert_eq!(
        engine.prune_stale_embeddings_if_complete().await.unwrap(),
        Some(0),
        "nothing of another model is there to clear"
    );
    assert_eq!(
        engine.prune_statements_issued(),
        1,
        "but the statement was sent, because the snapshot no longer rules it out"
    );
}

// --- one pass at a time ------------------------------------------------------

/// An embedder that holds every batch until the test opens the gate, says when
/// a batch has arrived and records each text it was handed.
///
/// The arrival signal is what makes these tests exact rather than
/// timing-tolerant: a batch in the provider's hands means a pass has claimed
/// the gate and is inside it, so a second caller made after that signal is
/// provably racing a running pass. The recorded texts are what prove no chunk
/// was embedded twice.
struct GatedEmbedder {
    arrived: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
    seen: std::sync::Mutex<Vec<String>>,
}

impl GatedEmbedder {
    fn closed() -> Self {
        Self {
            arrived: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Wait until a pass is inside the provider, holding a batch.
    async fn wait_for_a_batch(&self) {
        self.arrived.acquire().await.unwrap().forget();
    }

    /// Let every held batch through, and every later one.
    fn open(&self) {
        self.release.close();
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl crystalline_index::EmbeddingProvider for GatedEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        self.arrived.add_permits(1);
        // Err once the test closes the semaphore, which is the open gate.
        let _ = self.release.acquire().await;
        self.seen.lock().unwrap().extend(texts.iter().cloned());
        Ok(vec![vec![0.1_f32; 4]; texts.len()])
    }
    fn model_id(&self) -> &str {
        "test-model"
    }
    fn dims(&self) -> usize {
        4
    }
    fn max_input_tokens(&self) -> usize {
        512
    }
}

/// The live `embed` entries in a status report.
fn embed_activities(report: &serde_json::Value) -> usize {
    report["activity"]["now"]
        .as_array()
        .map(|now| now.iter().filter(|e| e["kind"] == "embed").count())
        .unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_embed_requests_during_a_pass_run_one_activity_and_then_none() {
    // The shape of the scale-run finding: the daemon's startup task ran a pass
    // inline while the worker ran another, so two passes walked one backlog
    // with independent cursors, each re-embedding what the other had in flight.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let (embed_tx, embed_rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Arc::new(virtual_engine(store).with_embed_channel(embed_tx));
    let embedder = Arc::new(GatedEmbedder::closed());
    engine.set_provider(embedder.clone());

    // Distinct bodies so a text identifies its chunk.
    for i in 0..6 {
        engine
            .write_engram(&write_params(
                &format!("Note {i:02}"),
                &format!("the body of note number {i:02}"),
            ))
            .await
            .unwrap();
    }
    let backlog = engine.embedding_backlog().await.unwrap();
    assert_eq!(backlog, 6, "one chunk per note is outstanding");

    // The worker takes the queued signals and starts a pass, which the
    // provider then holds. Waiting on that arrival is what makes the race
    // below exact: from here the gate is provably claimed.
    tokio::spawn(crystalline_service::engine::run_embed_worker(
        engine.clone(),
        embed_rx,
    ));
    embedder.wait_for_a_batch().await;
    assert!(engine.embed_in_flight(), "the worker's pass holds the gate");

    // Now the two triggers the daemon had beside the worker: more requests on
    // the channel, and a caller going straight to the engine the way the
    // startup task did. The direct caller is turned away rather than starting
    // a second walk of the same backlog.
    assert!(engine.request_embed(), "the wired channel takes a request");
    assert!(engine.request_embed(), "and a second one");
    assert_eq!(
        engine.embed_pending().await.unwrap(),
        0,
        "a caller that races the running pass does not walk the backlog too"
    );
    assert_eq!(
        embed_activities(&engine.status_report().await.unwrap()),
        1,
        "exactly one embed activity runs, whatever asks"
    );

    // Drain.
    embedder.open();
    let mut drained = false;
    for _ in 0..500 {
        if engine.embedding_backlog().await.unwrap() == 0
            && embed_activities(&engine.status_report().await.unwrap()) == 0
        {
            drained = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(drained, "the backlog drains and the activity closes");
    let report = engine.status_report().await.unwrap();
    assert_eq!(
        report["activity"]["last"]["kind"], "embed",
        "the finished pass is the last recorded operation"
    );

    // Every chunk was handed to the provider exactly once.
    let mut seen = embedder.seen();
    let handed = seen.len();
    seen.sort();
    seen.dedup();
    assert_eq!(
        seen.len(),
        backlog,
        "the provider saw every chunk in the backlog"
    );
    assert_eq!(handed, seen.len(), "and saw no chunk twice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tick_stays_silent_while_a_pass_is_in_flight() {
    // "backlog non-empty" is true for the whole life of a long pass, so that
    // predicate alone fires the worker into a second one every cadence.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let (embed_tx, mut embed_rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Arc::new(virtual_engine(store).with_embed_channel(embed_tx));
    let embedder = Arc::new(GatedEmbedder::closed());
    engine.set_provider(embedder.clone());

    engine
        .write_engram(&write_params(
            "Note",
            "the body of a note that produces a chunk",
        ))
        .await
        .unwrap();
    while embed_rx.try_recv().is_ok() {}

    // No worker: the pass is this task, so nothing but the tick can signal.
    let pass = tokio::spawn({
        let e = engine.clone();
        async move { e.embed_pending().await }
    });
    embedder.wait_for_a_batch().await;
    assert!(engine.embed_in_flight(), "a pass is in flight");
    assert!(
        engine.embedding_backlog().await.unwrap() > 0,
        "and the backlog it is working on is non-empty"
    );

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(run_embed_tick(
        engine.clone(),
        Duration::from_millis(25),
        shutdown_rx,
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        embed_rx.try_recv().is_err(),
        "the tick never fires a second pass into a running one"
    );

    embedder.open();
    let _ = tokio::time::timeout(Duration::from_secs(5), pass).await;
    shutdown_tx.send(true).unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_made_during_a_pass_is_served_by_a_follow_up_walk() {
    // The other half of one-pass-at-a-time: a caller that loses the gate must
    // not lose its work with it. No worker and no tick are wired here, so the
    // only thing that can embed the note written mid-pass is the running pass
    // walking the backlog once more.
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = Arc::new(virtual_engine(store));
    let embedder = Arc::new(GatedEmbedder::closed());
    engine.set_provider(embedder.clone());

    for i in 0..6 {
        engine
            .write_engram(&write_params(
                &format!("Note {i:02}"),
                &format!("the body of note number {i:02}"),
            ))
            .await
            .unwrap();
    }
    let pass = tokio::spawn({
        let e = engine.clone();
        async move { e.embed_pending().await }
    });
    embedder.wait_for_a_batch().await;
    assert!(engine.embed_in_flight(), "a pass is in flight");

    // A write lands mid-pass, below or above the running walk's cursor, and
    // asks for an embed. The gate is held, so this caller is turned away.
    engine
        .write_engram(&write_params(
            "Note 06",
            "the body of note number 06, written while a pass was running",
        ))
        .await
        .unwrap();
    assert_eq!(
        engine.embed_pending().await.unwrap(),
        0,
        "a second caller is turned away rather than walking the backlog too"
    );

    embedder.open();
    let embedded = tokio::time::timeout(Duration::from_secs(10), pass)
        .await
        .expect("the pass finishes")
        .unwrap()
        .unwrap();
    assert_eq!(embedded, 7, "the pass embedded the note written during it");
    assert_eq!(
        engine.embedding_backlog().await.unwrap(),
        0,
        "nothing is left behind for a tick to find"
    );
    let mut seen = embedder.seen();
    let handed = seen.len();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 7, "every chunk reached the provider");
    assert_eq!(handed, seen.len(), "and none of them twice");
}
