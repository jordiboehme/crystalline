//! The background embedding pass holds back while its provider is down and
//! after it: a failed batch pauses the pass instead of sending the rest of the
//! backlog, a write during the pause starts no pass, the pause ends on a timer
//! and a capped rate spreads the catch-up. Search queries never wait for the
//! cap; while the pass is paused, or when a query takes longer than its
//! limit, a search answers as text.
//!
//! Time is tokio's paused clock, so a ten minute pause takes no real time.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::support::{TopicEmbedder, capture_logs};
use crystalline_core::config::{DomainEntry, EmbeddingsConfig, GlobalConfig};
use crystalline_index::{
    EmbedErrorKind, EmbeddingProvider, IndexError, Store, StoreLock, TursoStore,
};
use crystalline_service::engine::{EmbedOutcome, Engine, run_embed_worker};
use crystalline_service::params::*;
use crystalline_service::{Scope, SimilarProbe};

/// What a [`Scripted`] call answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Answer {
    Vectors,
    Unavailable,
    Refused,
    Input,
}

/// A provider whose document calls answer what the test says, one call at a
/// time, recording when each call came (on tokio's clock). Queries always
/// embed.
struct Scripted {
    answer: std::sync::Mutex<Answer>,
    calls: std::sync::Mutex<Vec<tokio::time::Instant>>,
    queries: AtomicUsize,
    /// When set, a query embedding never answers.
    hang_queries: std::sync::atomic::AtomicBool,
    batch: usize,
}

impl Scripted {
    fn new(answer: Answer, batch: usize) -> Arc<Scripted> {
        Arc::new(Scripted {
            answer: std::sync::Mutex::new(answer),
            calls: std::sync::Mutex::new(Vec::new()),
            queries: AtomicUsize::new(0),
            hang_queries: std::sync::atomic::AtomicBool::new(false),
            batch,
        })
    }

    fn answer(&self, answer: Answer) {
        *self.answer.lock().unwrap() = answer;
    }

    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn call_times(&self) -> Vec<tokio::time::Instant> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl EmbeddingProvider for Scripted {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        self.calls.lock().unwrap().push(tokio::time::Instant::now());
        match *self.answer.lock().unwrap() {
            Answer::Vectors => Ok(texts.iter().map(|t| TopicEmbedder::embed_one(t)).collect()),
            Answer::Unavailable => Err(IndexError::RemoteUnavailable(
                "Bedrock is busy or unreachable (throttled), the batch is tried again in the next pass."
                    .into(),
            )),
            Answer::Refused => Err(IndexError::RemoteRefused(
                "Bedrock refused access: the role needs bedrock:InvokeModel.".into(),
            )),
            Answer::Input => Err(IndexError::Remote(
                "Bedrock rejected the request: Malformed input request.".into(),
            )),
        }
    }

    async fn embed_queries(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        self.queries.fetch_add(1, Ordering::SeqCst);
        if self.hang_queries.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        Ok(texts.iter().map(|t| TopicEmbedder::embed_one(t)).collect())
    }

    fn model_id(&self) -> &str {
        "topic-model"
    }

    fn dims(&self) -> usize {
        4
    }

    fn max_input_tokens(&self) -> usize {
        512
    }

    fn batch_size(&self) -> usize {
        self.batch
    }
}

/// An engine over one virtual domain `notes`, with an `openai-compatible`
/// provider config (or `provider`) capped at `per_minute`.
async fn engine_with(provider: &str, per_minute: Option<u32>) -> Engine {
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    cfg.embeddings = Some(EmbeddingsConfig {
        provider: provider.to_string(),
        model: "topic-model".to_string(),
        endpoint: None,
        api_key_env: None,
        region: None,
        dimensions: None,
        background_requests_per_minute: per_minute,
        acceleration: Default::default(),
    });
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

/// Write `n` one-chunk engrams.
async fn write_notes(engine: &Engine, n: usize) {
    for i in 0..n {
        engine
            .write_engram(&write_params(
                &format!("Note {i:04}"),
                &format!("the retry queue body of note number {i:04}"),
            ))
            .await
            .unwrap();
    }
}

fn paused(outcome: EmbedOutcome) -> (usize, Duration, EmbedErrorKind) {
    match outcome {
        EmbedOutcome::Paused {
            chunks,
            retry_in,
            kind,
        } => (chunks, retry_in, kind),
        other => panic!("expected a paused pass, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn an_unavailable_batch_ends_the_walk_and_sends_nothing_after_it() {
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 6).await;
    let provider = Scripted::new(Answer::Unavailable, 1);
    engine.set_provider(provider.clone());

    let (chunks, retry_in, kind) = paused(engine.embed_pending_outcome().await.unwrap());

    assert_eq!(
        provider.calls(),
        1,
        "nothing is sent after the failed batch"
    );
    assert_eq!(chunks, 0);
    assert_eq!(kind, EmbedErrorKind::Unavailable);
    assert_eq!(retry_in, Duration::from_secs(30));
    assert_eq!(engine.embedding_backlog().await.unwrap(), 6);
    assert!(engine.embed_paused().is_some());
}

#[tokio::test(start_paused = true)]
async fn a_write_during_the_pause_starts_no_pass() {
    let engine = engine_with("openai-compatible", None).await;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Arc::new(engine.with_embed_channel(tx));
    let provider = Scripted::new(Answer::Unavailable, 1);
    engine.set_provider(provider.clone());
    let worker = tokio::spawn(run_embed_worker(engine.clone(), rx));

    // The first write's pass fails and opens the breaker.
    write_notes(&engine, 1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(provider.calls(), 1, "the first pass probes once");
    assert!(engine.embed_paused().is_some());

    // Writes during the pause only mark work pending.
    provider.answer(Answer::Vectors);
    for i in 0..3 {
        engine
            .write_engram(&write_params(&format!("Later {i}"), "more retry text"))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    assert_eq!(provider.calls(), 1, "no pass starts during the pause");
    // A direct request in the pause is held back too.
    let (chunks, _, _) = paused(engine.embed_pending_outcome().await.unwrap());
    assert_eq!(chunks, 0);
    assert_eq!(provider.calls(), 1);

    // When the pause ends a pass starts on its own, with no new write.
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert!(provider.calls() > 1, "the pass runs when the pause ends");
    assert_eq!(engine.embedding_backlog().await.unwrap(), 0);
    assert!(engine.embed_paused().is_none());
    worker.abort();
}

#[tokio::test(start_paused = true)]
async fn the_pause_doubles_to_ten_minutes_and_a_success_closes_it() {
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 2).await;
    let provider = Scripted::new(Answer::Unavailable, 1);
    engine.set_provider(provider.clone());

    let mut pauses = Vec::new();
    for _ in 0..7 {
        let (_, retry_in, _) = paused(engine.embed_pending_outcome().await.unwrap());
        pauses.push(retry_in.as_secs());
        tokio::time::sleep(retry_in).await;
    }
    assert_eq!(pauses, [30, 60, 120, 240, 480, 600, 600]);
    assert_eq!(provider.calls(), 7, "one probe per pause");

    provider.answer(Answer::Vectors);
    let outcome = engine.embed_pending_outcome().await.unwrap();
    assert!(
        matches!(outcome, EmbedOutcome::Embedded { chunks: 2, .. }),
        "{outcome:?}"
    );
    assert!(engine.embed_paused().is_none(), "a success closes it");

    // The next outage starts at 30 seconds again.
    provider.answer(Answer::Unavailable);
    engine
        .write_engram(&write_params("Extra", "one more retry note"))
        .await
        .unwrap();
    let (_, retry_in, _) = paused(engine.embed_pending_outcome().await.unwrap());
    assert_eq!(retry_in, Duration::from_secs(30));
}

#[tokio::test(start_paused = true)]
async fn a_pause_tripped_outside_the_worker_still_ends_on_its_timer() {
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 3).await;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Arc::new(engine.with_embed_channel(tx));
    let provider = Scripted::new(Answer::Unavailable, 1);
    engine.set_provider(provider.clone());
    let worker = tokio::spawn(run_embed_worker(engine.clone(), rx));

    // A direct request trips the breaker, with no write and no worker pass.
    paused(engine.embed_pending_outcome().await.unwrap());
    assert_eq!(provider.calls(), 1);
    provider.answer(Answer::Vectors);

    // Over while the probe is due, the breaker is still open in status.
    tokio::time::sleep(Duration::from_secs(30)).await;
    tokio::task::yield_now().await;
    assert!(provider.calls() > 1, "the worker's timer started the pass");
    assert_eq!(engine.embedding_backlog().await.unwrap(), 0);
    let status = engine.status_report().await.unwrap();
    assert!(status["embeddings"].get("paused").is_none(), "{status}");
    assert_eq!(status["embeddings"]["backlog"], 0, "{status}");
    worker.abort();
}

#[tokio::test(start_paused = true)]
async fn status_shows_the_pause_while_the_breaker_is_open() {
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 2).await;
    let provider = Scripted::new(Answer::Unavailable, 1);
    engine.set_provider(provider.clone());

    let (_, retry_in, _) = paused(engine.embed_pending_outcome().await.unwrap());
    let status = engine.status_report().await.unwrap();
    assert_eq!(
        status["embeddings"]["paused"]["kind"], "unavailable",
        "{status}"
    );
    assert_eq!(status["embeddings"]["backlog"], 2, "{status}");

    // The pause is over and the probe is due: the breaker is still open.
    tokio::time::sleep(retry_in).await;
    let status = engine.status_report().await.unwrap();
    assert!(
        status["embeddings"]["paused"]["until"].is_string(),
        "{status}"
    );
}

/// A body long enough for the similar probe to run.
const PROBE_BODY: &str = "The retry queue doubles its backoff on every failure.\nA dead-letter ttl bounds how long a retry waits.\nRaising the ttl fixed the stuck retries last time.";

#[tokio::test(start_paused = true)]
async fn a_write_during_a_pause_does_not_wait_for_the_similar_probe() {
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 2).await;
    // A wired channel with nobody reading it: the probe would wait for a
    // worker that clears the backlog.
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = engine.with_embed_channel(tx);
    let provider = Scripted::new(Answer::Unavailable, 1);
    engine.set_provider(provider.clone());
    paused(engine.embed_pending_outcome().await.unwrap());

    engine
        .write_engram(&write_params("During", PROBE_BODY))
        .await
        .unwrap();
    // The receipt's similar probe, which every write's answer runs.
    let mut receipt = serde_json::json!({ "domain": "notes", "permalink": "during" });
    let started = tokio::time::Instant::now();
    engine
        .attach_similar(
            &mut receipt,
            SimilarProbe::Write {
                title: "During",
                description: None,
                body: PROBE_BODY,
            },
            &Scope::Unrestricted,
        )
        .await;
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "the probe waited {:?} for a backlog that cannot move",
        started.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn a_refused_batch_pauses_ten_minutes() {
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 3).await;
    let provider = Scripted::new(Answer::Refused, 1);
    engine.set_provider(provider.clone());

    let (_, retry_in, kind) = paused(engine.embed_pending_outcome().await.unwrap());
    assert_eq!(kind, EmbedErrorKind::Refused);
    assert_eq!(retry_in, Duration::from_secs(600));
    assert_eq!(provider.calls(), 1);

    tokio::time::sleep(Duration::from_secs(599)).await;
    paused(engine.embed_pending_outcome().await.unwrap());
    assert_eq!(provider.calls(), 1, "still paused after 9 minutes 59");

    tokio::time::sleep(Duration::from_secs(1)).await;
    let (_, retry_in, _) = paused(engine.embed_pending_outcome().await.unwrap());
    assert_eq!(provider.calls(), 2, "the probe");
    assert_eq!(
        retry_in,
        Duration::from_secs(600),
        "refused stays at 10 minutes"
    );
}

#[tokio::test(start_paused = true)]
async fn an_input_batch_is_skipped_and_does_not_pause() {
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 4).await;
    let provider = Scripted::new(Answer::Input, 1);
    engine.set_provider(provider.clone());

    let outcome = engine.embed_pending_outcome().await.unwrap();
    assert!(
        matches!(outcome, EmbedOutcome::Embedded { chunks: 0, .. }),
        "{outcome:?}"
    );
    assert_eq!(provider.calls(), 4, "every batch was tried");
    assert!(engine.embed_paused().is_none());

    // The next pass starts at once.
    engine.embed_pending_outcome().await.unwrap();
    assert_eq!(provider.calls(), 8);
}

/// A body of `paragraphs` paragraphs, each too long to share a chunk.
fn long_body(paragraphs: usize) -> String {
    (0..paragraphs)
        .map(|p| format!("Paragraph {p}. {}", "retry queue backoff ".repeat(80)))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[tokio::test(start_paused = true)]
async fn a_backlog_drains_at_the_configured_rate() {
    let engine = engine_with("openai-compatible", Some(30)).await;
    for i in 0..60 {
        engine
            .write_engram(&write_params(&format!("Long {i:02}"), &long_body(50)))
            .await
            .unwrap();
    }
    let backlog = engine.embedding_backlog().await.unwrap();
    assert!(backlog >= 3000, "a 3000-chunk backlog, got {backlog}");
    let provider = Scripted::new(Answer::Vectors, 16);
    engine.set_provider(provider.clone());

    let started = tokio::time::Instant::now();
    let embedded = engine.embed_pending().await.unwrap();
    assert_eq!(embedded, backlog);

    let times = provider.call_times();
    let burst = 5;
    for i in burst..times.len().saturating_sub(30) {
        assert!(
            times[i + 30] - times[i] >= Duration::from_secs(60),
            "calls {i} and {} are less than a minute apart",
            i + 30
        );
    }
    // 189 calls at 30 a minute after a burst of 5 take about six minutes.
    let calls = times.len() as u64;
    let floor = Duration::from_secs(2 * (calls - burst as u64));
    assert!(
        started.elapsed() >= floor,
        "{calls} calls took {:?}",
        started.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn bedrock_without_the_key_is_capped_at_thirty() {
    let engine = engine_with("bedrock", None).await;
    write_notes(&engine, 40).await;
    let provider = Scripted::new(Answer::Vectors, 1);
    engine.set_provider(provider.clone());

    let started = tokio::time::Instant::now();
    assert_eq!(engine.embed_pending().await.unwrap(), 40);
    // A burst of 5, then one call every 2 seconds.
    assert_eq!(started.elapsed(), Duration::from_secs(70));
}

fn hybrid(query: &str) -> SearchParams {
    SearchParams {
        query: Some(query.to_string()),
        domains: vec!["notes".to_string()],
        search_type: Some("hybrid".to_string()),
        ..SearchParams::default()
    }
}

#[tokio::test(start_paused = true)]
async fn a_query_embedding_is_not_held_by_the_cap() {
    let engine = engine_with("openai-compatible", Some(1)).await;
    write_notes(&engine, 2).await;
    let provider = Scripted::new(Answer::Vectors, 1);
    engine.set_provider(provider.clone());
    // One call a minute: the two notes spend the cap.
    assert_eq!(engine.embed_pending().await.unwrap(), 2);
    assert!(engine.embed_paused().is_none());

    let started = tokio::time::Instant::now();
    let found = engine
        .search_engrams(&hybrid("retry queue"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(
        started.elapsed(),
        Duration::ZERO,
        "the query waited for nothing"
    );
    assert_eq!(provider.queries.load(Ordering::SeqCst), 1);
    assert_eq!(found["mode"], "hybrid", "{found}");
}

/// While the pass is paused the provider is known to be down: a search
/// does not ask it and answers as text at once, with the notice.
#[tokio::test(start_paused = true)]
async fn a_search_during_a_pause_answers_as_text_without_asking_the_provider() {
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 2).await;
    let provider = Scripted::new(Answer::Vectors, 1);
    engine.set_provider(provider.clone());
    assert_eq!(engine.embed_pending().await.unwrap(), 2);
    engine
        .write_engram(&write_params("Extra", "one more retry note"))
        .await
        .unwrap();
    provider.answer(Answer::Unavailable);
    paused(engine.embed_pending_outcome().await.unwrap());
    assert!(engine.embed_paused().is_some());

    let started = tokio::time::Instant::now();
    let found = engine
        .search_engrams(&hybrid("retry queue"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(provider.queries.load(Ordering::SeqCst), 0, "not asked");
    assert_eq!(found["mode"], "text", "{found}");
    assert_eq!(
        found["notice"], "Semantic search is not available right now, so this is a text search.",
        "{found}"
    );
}

/// A query embedding that does not answer is cut after ten seconds, and
/// the search answers as text, so no search hangs while the provider does.
#[tokio::test(start_paused = true)]
async fn a_query_embedding_that_hangs_falls_back_to_text_after_ten_seconds() {
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 2).await;
    let provider = Scripted::new(Answer::Vectors, 1);
    engine.set_provider(provider.clone());
    assert_eq!(engine.embed_pending().await.unwrap(), 2);
    provider.hang_queries.store(true, Ordering::SeqCst);

    let started = tokio::time::Instant::now();
    let found = engine
        .search_engrams(&hybrid("retry queue"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(started.elapsed(), Duration::from_secs(10));
    assert_eq!(found["mode"], "text", "{found}");
    assert!(found["notice"].is_string(), "{found}");
}

#[tokio::test(start_paused = true)]
async fn the_breaker_logs_paused_then_resumed_once_each() {
    let (logs, _guard) = capture_logs();
    let engine = engine_with("openai-compatible", None).await;
    write_notes(&engine, 5).await;
    let provider = Scripted::new(Answer::Unavailable, 1);
    engine.set_provider(provider.clone());

    paused(engine.embed_pending_outcome().await.unwrap());
    tokio::time::sleep(Duration::from_secs(30)).await;
    paused(engine.embed_pending_outcome().await.unwrap());
    tokio::time::sleep(Duration::from_secs(60)).await;
    provider.answer(Answer::Vectors);
    engine.embed_pending_outcome().await.unwrap();

    let lines = logs.lines();
    let paused_lines: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("WARN embedding paused "))
        .collect();
    let resumed: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("INFO embedding resumed "))
        .collect();
    assert_eq!(paused_lines.len(), 1, "{lines:#?}");
    assert_eq!(resumed.len(), 1, "{lines:#?}");
    let p = paused_lines[0];
    assert!(p.starts_with("WARN"), "{p}");
    for field in [
        "provider=",
        "model=",
        "kind=",
        "pending=5",
        "retry_in=",
        "error=",
    ] {
        assert!(p.contains(field), "{field} in {p}");
    }
    assert!(p.contains("Bedrock is busy or unreachable"), "{p}");
    let r = resumed[0];
    assert!(r.starts_with("INFO"), "{r}");
    assert!(r.contains("paused_for="), "{r}");
    assert!(r.contains("pending="), "{r}");
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("WARN") && l.contains("skipping an embed batch")),
        "the per-batch warning is gone: {lines:#?}"
    );
}
