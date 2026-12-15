//! No-network tests for the embedding pipeline: chunking, and a deterministic
//! fake provider driving storage, semantic and hybrid search, the staleness
//! path, the min-similarity cutoff and the unchanged-file zero-rework guarantee.

use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use crystalline_index::ReadStore;
use crystalline_index::embed::estimate_tokens;
use crystalline_index::{
    ChunkJob, ChunkParams, EMBED_PAGE_SIZE, EmbeddingProvider, IndexError, Result, SearchMode,
    SearchQuery, TursoStore, chunk_engram, order_jobs_for_batching, run_embedding_pass,
    run_embedding_pass_with_page, sync_domain_with,
};

// --- chunking (no store) -----------------------------------------------------

#[test]
fn packs_paragraphs_up_to_the_budget() {
    // Five one-token-ish paragraphs, a tiny budget: they pack into a few chunks
    // rather than one per paragraph or one giant chunk.
    let body = "alpha\n\nbeta\n\ngamma\n\ndelta\n\nepsilon\n";
    let params = ChunkParams {
        model_id: "m".into(),
        max_tokens: 3,
    };
    let chunks = chunk_engram("", None, body, &params);
    assert!(
        chunks.len() > 1 && chunks.len() < 5,
        "packed into {} chunks",
        chunks.len()
    );
    // Sequences are contiguous from zero.
    for (i, c) in chunks.iter().enumerate() {
        assert_eq!(c.seq, i as i64);
    }
}

#[test]
fn a_title_only_engram_still_yields_one_chunk() {
    let chunks = chunk_engram(
        "Only a title",
        Some("and a note"),
        "",
        &ChunkParams::default(),
    );
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].text, "Only a title\n\nand a note");
    assert!(chunk_engram("", None, "", &ChunkParams::default()).is_empty());
}

#[test]
fn code_fence_stays_one_unit() {
    // A fenced block with a blank line inside must not be split, even though the
    // blank line would otherwise be a paragraph boundary.
    let body = "intro paragraph\n\n```\nline one\n\nline two after a blank\n```\n\nafter fence\n";
    let params = ChunkParams {
        model_id: "m".into(),
        max_tokens: 10_000,
    };
    let chunks = chunk_engram("", None, body, &params);
    // With a huge budget everything packs into one chunk, and the fence survives
    // intact with its inner blank line.
    let joined = chunks.iter().map(|c| c.text.as_str()).collect::<String>();
    assert!(joined.contains("line one"));
    assert!(joined.contains("line two after a blank"));

    // A budget too small to hold the fence is the one case that cuts it: the
    // pieces stay within the budget and every line survives, because one
    // unbounded chunk is worse than an embedded fragment of a code block.
    let small = ChunkParams {
        model_id: "m".into(),
        max_tokens: 4,
    };
    let chunks = chunk_engram("", None, body, &small);
    for c in &chunks {
        assert!(
            estimate_tokens(&c.text) <= 4,
            "every chunk fits the budget: {:?}",
            c.text
        );
    }
    let joined = chunks
        .iter()
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(squeezed(&joined), squeezed(body));
}

#[test]
fn first_chunk_gets_title_and_description() {
    let params = ChunkParams::default();
    let chunks = chunk_engram(
        "Auth Flow",
        Some("How login works"),
        "The service issues a token.\n",
        &params,
    );
    assert!(chunks[0].text.contains("Auth Flow"));
    assert!(chunks[0].text.contains("How login works"));
    assert!(chunks[0].text.contains("issues a token"));
}

#[test]
fn fingerprints_are_stable_and_model_scoped() {
    let a = ChunkParams::for_model("model-a");
    let b = ChunkParams::for_model("model-b");
    let body = "same body text\n";
    let ca1 = chunk_engram("T", None, body, &a);
    let ca2 = chunk_engram("T", None, body, &a);
    let cb = chunk_engram("T", None, body, &b);
    assert_eq!(ca1[0].text_hash, ca2[0].text_hash, "stable across calls");
    assert_ne!(
        ca1[0].text_hash, cb[0].text_hash,
        "the model id namespaces the fingerprint"
    );
}

/// The text with runs of whitespace collapsed to one space, so a chunk set can
/// be compared against its source without caring where the cuts fell. Words
/// survive the comparison only if no cut landed inside one.
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn an_oversized_paragraph_is_split_within_the_budget() {
    // A body with no blank line anywhere (a log dump, a minified export) is one
    // paragraph: without the cap it became a single chunk of the file's whole
    // size and everything past the model's input limit went unembedded.
    let body = "alpha bravo charlie delta ".repeat(400);
    let params = ChunkParams {
        model_id: "m".into(),
        max_tokens: 50,
    };
    let chunks = chunk_engram("", None, &body, &params);
    assert!(
        chunks.len() > 10,
        "the paragraph is cut into pieces: {}",
        chunks.len()
    );
    for c in &chunks {
        assert!(
            estimate_tokens(&c.text) <= 50,
            "every chunk fits the budget: {} tokens",
            estimate_tokens(&c.text)
        );
    }
    // Every word survives, in order and whole: the cuts prefer whitespace.
    let joined = chunks
        .iter()
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(squeezed(&joined), squeezed(&body));
}

#[test]
fn an_oversized_fence_is_split_within_the_budget() {
    // A fence is kept whole only up to the budget: embedding parts of a huge
    // code block beats holding it all in one chunk.
    let inner = "let value = compute(alpha, bravo);\n".repeat(300);
    let body = format!("intro paragraph\n\n```rust\n{inner}```\n");
    let params = ChunkParams {
        model_id: "m".into(),
        max_tokens: 40,
    };
    let chunks = chunk_engram("", None, &body, &params);
    assert!(chunks.len() > 10, "the fence is cut into pieces");
    for c in &chunks {
        assert!(
            estimate_tokens(&c.text) <= 40,
            "every chunk fits the budget: {} tokens",
            estimate_tokens(&c.text)
        );
    }
    let joined = chunks
        .iter()
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(squeezed(&joined), squeezed(&body));
}

#[test]
fn a_cut_never_lands_inside_a_character() {
    // Multi-byte text with no whitespace at all: the whitespace preference
    // cannot apply, so every cut is a raw char-boundary cut. Slicing a byte
    // index inside a character would panic, and the round trip proves nothing
    // was dropped either.
    let body = "漢字テスト".repeat(1000);
    let params = ChunkParams {
        model_id: "m".into(),
        max_tokens: 30,
    };
    let chunks = chunk_engram("", None, &body, &params);
    assert!(chunks.len() > 10, "the paragraph is cut into pieces");
    for c in &chunks {
        assert!(estimate_tokens(&c.text) <= 30);
    }
    let rejoined: String = chunks
        .iter()
        .flat_map(|c| c.text.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    assert_eq!(rejoined, body);
}

#[test]
fn an_ordinary_document_chunks_exactly_as_it_always_has() {
    // Pins the packing of a body whose every paragraph fits the budget: the
    // oversize cut must not perturb it. Expected texts are spelled out rather
    // than derived, so a change in packing fails here.
    let body =
        "alpha beta gamma\n\ndelta epsilon\n\n```\nfn main() {}\n```\n\nzeta eta theta iota\n";
    let params = ChunkParams {
        model_id: "m".into(),
        max_tokens: 6,
    };
    let texts: Vec<String> = chunk_engram("", None, body, &params)
        .into_iter()
        .map(|c| c.text)
        .collect();
    assert_eq!(
        texts,
        vec![
            "alpha beta gamma".to_string(),
            "delta epsilon".to_string(),
            "```\nfn main() {}\n```".to_string(),
            "zeta eta theta iota".to_string(),
        ]
    );
}

// --- batch ordering (no store) ------------------------------------------------

fn job(chunk_id: i64, text: &str) -> ChunkJob {
    ChunkJob {
        chunk_id,
        engram_id: 1,
        seq: 0,
        text: text.to_string(),
        text_hash: "h".to_string(),
    }
}

#[test]
fn order_jobs_for_batching_sorts_ascending_and_keeps_ties_stable() {
    // Four jobs: two tie at the shortest length, one is medium, one is the
    // longest. The two tied jobs start out separated by the longer ones so a
    // non-stable sort could plausibly swap them.
    let mut jobs = vec![
        job(1, &"b".repeat(40)), // 10 tokens, longest
        job(2, &"a".repeat(4)),  // 1 token, tie group, appears first
        job(3, &"d".repeat(20)), // 5 tokens, medium
        job(4, &"c".repeat(4)),  // 1 token, tie group, appears second
    ];
    order_jobs_for_batching(&mut jobs);
    let ids: Vec<i64> = jobs.iter().map(|j| j.chunk_id).collect();
    assert_eq!(
        ids,
        vec![2, 4, 3, 1],
        "ascending by estimated tokens, ties (2 before 4) keep their original order"
    );
    let tokens: Vec<usize> = jobs.iter().map(|j| estimate_tokens(&j.text)).collect();
    for w in tokens.windows(2) {
        assert!(w[0] <= w[1], "non-decreasing token counts: {tokens:?}");
    }
}

// --- fake provider -----------------------------------------------------------

/// A deterministic, network-free provider. It hashes each word into one of eight
/// buckets and L2-normalizes, so texts that share vocabulary get similar
/// vectors: enough structure to exercise ranking, dedupe, filters and cutoffs.
struct FakeProvider {
    model: String,
}

impl FakeProvider {
    fn new(model: &str) -> FakeProvider {
        FakeProvider {
            model: model.to_string(),
        }
    }
}

fn embed_one(text: &str) -> Vec<f32> {
    let mut v = [0f32; 8];
    for tok in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
    {
        let mut h: u64 = 0;
        for byte in tok.to_lowercase().bytes() {
            h = h.wrapping_mul(31).wrapping_add(byte as u64);
        }
        v[(h % 8) as usize] += 1.0;
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 {
        let mut z = [0f32; 8];
        z[0] = 1.0;
        return z.to_vec();
    }
    v.iter().map(|x| x / norm).collect()
}

#[async_trait]
impl EmbeddingProvider for FakeProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| embed_one(t)).collect())
    }
    fn model_id(&self) -> &str {
        &self.model
    }
    fn dims(&self) -> usize {
        8
    }
    fn max_input_tokens(&self) -> usize {
        512
    }
}

// --- helpers -----------------------------------------------------------------

fn write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

fn engram(title: &str, permalink: &str, extra_fm: &str, body: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n{extra_fm}---\n\n{body}\n"
    )
}

async fn open() -> TursoStore {
    TursoStore::open_in_memory().await.unwrap()
}

/// Sync the corpus fingerprinting for the fake model, then embed everything.
async fn sync_and_embed(store: &TursoStore, name: &str, root: &Path, provider: &FakeProvider) {
    let params = ChunkParams::for_model(provider.model_id());
    sync_domain_with(store, name, root, &params).await.unwrap();
    run_embedding_pass(store, provider, |_, _| {})
        .await
        .unwrap();
}

fn semantic_query(provider: &FakeProvider, text: &str, min_similarity: Option<f32>) -> SearchQuery {
    let qvec = embed_one(text);
    SearchQuery {
        text: Some(text.to_string()),
        mode: SearchMode::Semantic,
        query_embedding: Some(qvec),
        active_model: Some(provider.model_id().to_string()),
        min_similarity,
        limit: 10,
        page: 1,
        ..SearchQuery::default()
    }
}

// --- store and search tests --------------------------------------------------

#[tokio::test]
async fn store_and_retrieve_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "a.md",
        &engram("Alpha", "a", "", "postgres index query"),
    );
    write(
        root,
        "b.md",
        &engram("Beta", "b", "", "recipe kitchen food"),
    );
    let store = open().await;
    let fake = FakeProvider::new("fake-8");
    sync_and_embed(&store, "d", root, &fake).await;

    let coverage = store.embedding_coverage().await.unwrap();
    assert!(coverage.total_chunks >= 2);
    assert_eq!(
        coverage.embedded_chunks, coverage.total_chunks,
        "every chunk embedded"
    );
    assert_eq!(coverage.embedded_for("fake-8"), coverage.total_chunks);
    assert!(coverage.has_active_embeddings("fake-8"));
    // Nothing left to embed.
    assert!(
        store
            .chunks_needing_embedding("fake-8", None, EMBED_PAGE_SIZE, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn semantic_ranking_orders_by_similarity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "db.md",
        &engram(
            "Databases",
            "databases",
            "",
            "postgres postgres index index query query",
        ),
    );
    write(
        root,
        "cook.md",
        &engram(
            "Cooking",
            "cooking",
            "",
            "recipe recipe kitchen kitchen food food",
        ),
    );
    write(
        root,
        "sport.md",
        &engram(
            "Sports",
            "sports",
            "",
            "soccer soccer team team match match",
        ),
    );
    let store = open().await;
    let fake = FakeProvider::new("fake-8");
    sync_and_embed(&store, "d", root, &fake).await;

    let page = store
        .search(&semantic_query(&fake, "postgres index query", Some(0.0)))
        .await
        .unwrap();
    assert_eq!(
        page.items[0].permalink, "databases",
        "the database engram ranks first for a database query"
    );
    // One hit per engram (chunks collapsed to their owning engram).
    let mut perms: Vec<&str> = page.items.iter().map(|h| h.permalink.as_str()).collect();
    perms.sort();
    perms.dedup();
    assert_eq!(perms.len(), page.items.len(), "deduplicated per engram");
}

#[tokio::test]
async fn min_similarity_cutoff_drops_weak_hits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "db.md",
        &engram(
            "Databases",
            "databases",
            "",
            "postgres postgres index index query query",
        ),
    );
    write(
        root,
        "cook.md",
        &engram(
            "Cooking",
            "cooking",
            "",
            "recipe recipe kitchen kitchen food food",
        ),
    );
    let store = open().await;
    let fake = FakeProvider::new("fake-8");
    sync_and_embed(&store, "d", root, &fake).await;

    let permissive = store
        .search(&semantic_query(&fake, "postgres index query", Some(0.0)))
        .await
        .unwrap();
    let strict = store
        .search(&semantic_query(&fake, "postgres index query", Some(0.5)))
        .await
        .unwrap();
    assert!(
        strict.total < permissive.total,
        "raising the cutoff drops weakly related hits ({} < {})",
        strict.total,
        permissive.total
    );
    assert!(
        strict.items.iter().all(|h| h.permalink != "cooking"),
        "the unrelated engram is below the cutoff"
    );
    assert!(strict.items.iter().any(|h| h.permalink == "databases"));
}

#[tokio::test]
async fn hybrid_merges_dedupes_and_pushes_filters_down() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Two engrams share the query vocabulary; one is current, one is a draft.
    write(
        root,
        "current.md",
        &engram(
            "Current Auth",
            "current-auth",
            "",
            "token session token session login",
        ),
    );
    write(
        root,
        "draft.md",
        "---\ntype: engram\ntitle: Draft Auth\npermalink: draft-auth\ntags:\n  - t\nstatus: draft\nrecorded_at: 2026-01-01\n---\n\ntoken session token session login\n",
    );
    let store = open().await;
    let fake = FakeProvider::new("fake-8");
    sync_and_embed(&store, "d", root, &fake).await;

    let qvec = embed_one("token session login");
    let base = SearchQuery {
        text: Some("token session login".into()),
        mode: SearchMode::Hybrid,
        query_embedding: Some(qvec.clone()),
        active_model: Some("fake-8".into()),
        limit: 10,
        page: 1,
        ..SearchQuery::default()
    };

    // Unfiltered: both engrams hit, each exactly once (dedupe across the lexical
    // and semantic halves).
    let both = store.search(&base).await.unwrap();
    let mut perms: Vec<&str> = both.items.iter().map(|h| h.permalink.as_str()).collect();
    perms.sort();
    assert_eq!(perms, vec!["current-auth", "draft-auth"], "both, once each");

    // Status filter pushed into the SQL of both halves: the draft is gone even
    // though it is a strong lexical and semantic match.
    let filtered = SearchQuery {
        status: Some("current".into()),
        ..base.clone()
    };
    let page = store.search(&filtered).await.unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].permalink, "current-auth");
}

#[tokio::test]
async fn model_swap_returns_stale_embeddings_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "a.md",
        &engram("Alpha", "a", "", "postgres index query"),
    );
    let store = open().await;
    let fake = FakeProvider::new("fake-8");
    sync_and_embed(&store, "d", root, &fake).await;

    // Search with a different active model: the stored embeddings are in the
    // wrong space, so semantic search refuses with a typed staleness error.
    let query = SearchQuery {
        text: Some("postgres".into()),
        mode: SearchMode::Semantic,
        query_embedding: Some(embed_one("postgres")),
        active_model: Some("other-model".into()),
        limit: 10,
        page: 1,
        ..SearchQuery::default()
    };
    let err = store.search(&query).await.unwrap_err();
    match err {
        IndexError::StaleEmbeddings {
            stored_model,
            active_model,
            embedded,
            total,
        } => {
            assert_eq!(stored_model, "fake-8");
            assert_eq!(active_model, "other-model");
            assert_eq!(embedded, 0, "nothing embedded for the active model");
            assert!(total >= 1);
        }
        other => panic!("expected StaleEmbeddings, got {other:?}"),
    }

    // Text search is unaffected by the model swap.
    let text = store.search(&SearchQuery::text("postgres")).await.unwrap();
    assert_eq!(text.total, 1);
}

#[tokio::test]
async fn unchanged_files_do_zero_reembedding_work() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for i in 0..5 {
        write(
            root,
            &format!("e{i}.md"),
            &engram(
                &format!("E{i}"),
                &format!("e{i}"),
                "",
                &format!("body words {i} shared"),
            ),
        );
    }
    let store = open().await;
    let fake = FakeProvider::new("fake-8");
    let params = ChunkParams::for_model("fake-8");

    sync_domain_with(&store, "d", root, &params).await.unwrap();
    let first = run_embedding_pass(&store, &fake, |_, _| {}).await.unwrap();
    assert!(first.chunks >= 5, "first pass embeds every chunk");

    // A warm resync touches nothing on disk, so no chunk needs re-embedding.
    let report = sync_domain_with(&store, "d", root, &params).await.unwrap();
    assert_eq!(report.unchanged, 5);
    assert!(
        store
            .chunks_needing_embedding("fake-8", None, EMBED_PAGE_SIZE, None)
            .await
            .unwrap()
            .is_empty(),
        "unchanged files leave no embedding work"
    );
    let second = run_embedding_pass(&store, &fake, |_, _| {}).await.unwrap();
    assert_eq!(second.chunks, 0, "zero re-embeds on a warm resync");
}

#[tokio::test]
async fn editing_one_paragraph_only_reembeds_that_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // A body with several paragraphs, chunked small so each paragraph is a chunk.
    let body = "para one alpha\n\npara two beta\n\npara three gamma\n\npara four delta";
    write(root, "a.md", &engram("A", "a", "", body));
    let store = open().await;
    let fake = FakeProvider::new("fake-8");
    let params = ChunkParams {
        model_id: "fake-8".into(),
        max_tokens: 6,
    };
    sync_domain_with(&store, "d", root, &params).await.unwrap();
    run_embedding_pass(&store, &fake, |_, _| {}).await.unwrap();
    assert!(
        store
            .chunks_needing_embedding("fake-8", None, EMBED_PAGE_SIZE, None)
            .await
            .unwrap()
            .is_empty()
    );

    // Edit only the last paragraph, keeping the rest byte-identical.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let edited = "para one alpha\n\npara two beta\n\npara three gamma\n\npara four EDITED";
    write(root, "a.md", &engram("A", "a", "", edited));
    let report = sync_domain_with(&store, "d", root, &params).await.unwrap();
    assert_eq!(report.updated, 1);

    // Only the changed chunk (and the title-bearing first chunk if it moved) lost
    // its embedding; the fingerprint carry-over kept the untouched ones.
    let pending = store
        .chunks_needing_embedding("fake-8", None, EMBED_PAGE_SIZE, None)
        .await
        .unwrap();
    assert!(
        !pending.is_empty(),
        "the edited paragraph needs re-embedding"
    );
    let coverage = store.embedding_coverage().await.unwrap();
    assert!(
        coverage.embedded_chunks >= coverage.total_chunks.saturating_sub(2),
        "most chunks kept their embedding across the edit ({} of {})",
        coverage.embedded_chunks,
        coverage.total_chunks
    );
}

// --- batch ordering (store) ---------------------------------------------------

/// A [`FakeProvider`] that also records every `embed` call's input texts, so a
/// test can inspect batch composition after the fact.
struct RecordingProvider {
    model: String,
    calls: Mutex<Vec<Vec<String>>>,
}

impl RecordingProvider {
    fn new(model: &str) -> RecordingProvider {
        RecordingProvider {
            model: model.to_string(),
            calls: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl EmbeddingProvider for RecordingProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.calls.lock().unwrap().push(texts.to_vec());
        Ok(texts.iter().map(|t| embed_one(t)).collect())
    }
    fn model_id(&self) -> &str {
        &self.model
    }
    fn dims(&self) -> usize {
        8
    }
    fn max_input_tokens(&self) -> usize {
        512
    }
}

#[tokio::test]
async fn run_embedding_pass_batches_jobs_length_ordered() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Forty single-paragraph engrams (well over one 16-chunk batch) with
    // strictly increasing body lengths, so each becomes exactly one chunk with
    // a distinct estimated token count. Filesystem walk order does not sort
    // these by length, so a monotonic embed order can only come from
    // `order_jobs_for_batching`.
    for i in 0..40 {
        let body = "word ".repeat(i + 1);
        write(
            root,
            &format!("e{i}.md"),
            &engram(&format!("E{i}"), &format!("e{i}"), "", &body),
        );
    }
    let store = open().await;
    let provider = RecordingProvider::new("fake-8");
    let params = ChunkParams::for_model(provider.model_id());
    sync_domain_with(&store, "d", root, &params).await.unwrap();
    run_embedding_pass(&store, &provider, |_, _| {})
        .await
        .unwrap();

    let calls = provider.calls.lock().unwrap();
    assert!(
        calls.len() > 1,
        "the corpus spans more than one embed batch"
    );
    let flattened: Vec<usize> = calls.iter().flatten().map(|t| estimate_tokens(t)).collect();
    assert!(flattened.len() >= 40, "one chunk per engram");
    for w in flattened.windows(2) {
        assert!(
            w[0] <= w[1],
            "batches are length-ordered across the whole pass: {flattened:?}"
        );
    }
}

#[tokio::test]
async fn a_paged_embed_pass_embeds_every_chunk_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Twenty-five one-chunk engrams driven with a page size of four, so the
    // pass spans several full pages and ends on a short one.
    for i in 0..25 {
        write(
            root,
            &format!("e{i:02}.md"),
            &engram(
                &format!("E{i:02}"),
                &format!("e{i:02}"),
                "",
                &format!("body of engram number {i:02}"),
            ),
        );
    }
    let store = open().await;
    let provider = RecordingProvider::new("fake-8");
    let params = ChunkParams::for_model(provider.model_id());
    sync_domain_with(&store, "d", root, &params).await.unwrap();

    let mut last_progress = (0usize, 0usize);
    let report = run_embedding_pass_with_page(&store, &provider, 4, |done, total| {
        last_progress = (done, total);
    })
    .await
    .unwrap();

    assert_eq!(report.chunks, 25, "every chunk embedded");
    assert_eq!(
        last_progress,
        (25, 25),
        "the final progress call reports the true total"
    );
    // Every text went to the provider exactly once: paging neither skips a job
    // nor hands one back on a later page.
    let mut seen: Vec<String> = provider
        .calls
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .cloned()
        .collect();
    assert_eq!(seen.len(), 25);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 25, "no chunk was embedded twice");
    assert!(
        store
            .chunks_needing_embedding("fake-8", None, EMBED_PAGE_SIZE, None)
            .await
            .unwrap()
            .is_empty(),
        "the paged pass drains the backlog"
    );
}

/// A provider that rejects any batch holding a text with the poison marker, the
/// shape of a chunk the real provider chokes on.
struct PoisonProvider {
    model: String,
}

#[async_trait]
impl EmbeddingProvider for PoisonProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.iter().any(|t| t.contains("POISON")) {
            return Err(IndexError::Embedding("this batch is poisoned".into()));
        }
        Ok(texts.iter().map(|t| embed_one(t)).collect())
    }
    fn model_id(&self) -> &str {
        &self.model
    }
    fn dims(&self) -> usize {
        8
    }
    fn max_input_tokens(&self) -> usize {
        512
    }
}

#[tokio::test]
async fn a_rejected_batch_is_skipped_and_the_pass_continues() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Ten one-chunk engrams, one of them poisoned. A page size of one makes
    // every batch a single chunk, so exactly the poisoned chunk is skipped.
    for i in 0..10 {
        let body = if i == 7 {
            "body of engram POISON seven".to_string()
        } else {
            format!("body of engram number {i:02}")
        };
        write(
            root,
            &format!("e{i:02}.md"),
            &engram(&format!("E{i:02}"), &format!("e{i:02}"), "", &body),
        );
    }
    let store = open().await;
    let provider = PoisonProvider {
        model: "fake-8".to_string(),
    };
    let params = ChunkParams::for_model(provider.model_id());
    sync_domain_with(&store, "d", root, &params).await.unwrap();

    let report = run_embedding_pass_with_page(&store, &provider, 1, |_, _| {})
        .await
        .unwrap();
    assert_eq!(report.chunks, 9, "every healthy chunk embedded");

    // The poisoned chunk kept no embedding, so it stays in the backlog for a
    // later pass rather than blocking the nine behind it.
    let pending = store
        .chunks_needing_embedding("fake-8", None, EMBED_PAGE_SIZE, None)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1, "exactly the poisoned chunk is left");
    assert!(pending[0].text.contains("POISON"));
}

/// A provider with its own batch size that records the size of every `embed`
/// call and fails the call numbered `fail_call` (zero based), if one is set.
struct SizedProvider {
    size: usize,
    fail_call: Option<usize>,
    sizes: Mutex<Vec<usize>>,
}

impl SizedProvider {
    fn new(size: usize, fail_call: Option<usize>) -> SizedProvider {
        SizedProvider {
            size,
            fail_call,
            sizes: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl EmbeddingProvider for SizedProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let call = {
            let mut sizes = self.sizes.lock().unwrap();
            sizes.push(texts.len());
            sizes.len() - 1
        };
        if self.fail_call == Some(call) {
            return Err(IndexError::Embedding("this batch is refused".into()));
        }
        Ok(texts.iter().map(|t| embed_one(t)).collect())
    }
    fn model_id(&self) -> &str {
        "sized-8"
    }
    fn dims(&self) -> usize {
        8
    }
    fn max_input_tokens(&self) -> usize {
        512
    }
    fn batch_size(&self) -> usize {
        self.size
    }
}

/// Write 200 one-chunk engrams and sync them, ready for an embed pass.
async fn two_hundred_chunks(root: &Path) -> TursoStore {
    for i in 0..200 {
        write(
            root,
            &format!("e{i:03}.md"),
            &engram(
                &format!("E{i:03}"),
                &format!("e{i:03}"),
                "",
                &format!("body of engram number {i:03}"),
            ),
        );
    }
    let store = open().await;
    let params = ChunkParams::for_model("sized-8");
    sync_domain_with(&store, "d", root, &params).await.unwrap();
    store
}

/// A provider that says 96 gets batches of 96 from a 200-chunk backlog:
/// 96, 96, 8 (within one 512 page), in that order.
#[tokio::test]
async fn the_pass_sends_batches_of_the_providers_size() {
    let dir = tempfile::tempdir().unwrap();
    let store = two_hundred_chunks(dir.path()).await;
    let provider = SizedProvider::new(96, None);

    let report = run_embedding_pass(&store, &provider, |_, _| {})
        .await
        .unwrap();

    assert_eq!(report.chunks, 200);
    assert_eq!(*provider.sizes.lock().unwrap(), vec![96, 96, 8]);
}

/// A batch that fails (the provider returns Err) is skipped and the next one
/// still runs; the failed chunks stay in the backlog for the next pass.
#[tokio::test]
async fn a_failed_large_batch_leaves_its_chunks_for_the_next_pass() {
    let dir = tempfile::tempdir().unwrap();
    let store = two_hundred_chunks(dir.path()).await;
    let provider = SizedProvider::new(96, Some(1));

    let report = run_embedding_pass(&store, &provider, |_, _| {})
        .await
        .unwrap();

    assert_eq!(*provider.sizes.lock().unwrap(), vec![96, 96, 8]);
    assert_eq!(
        report.chunks, 104,
        "the first and third batches were stored"
    );
    let pending = store
        .chunks_needing_embedding("sized-8", None, EMBED_PAGE_SIZE, None)
        .await
        .unwrap();
    assert_eq!(pending.len(), 96, "the failed batch stays in the backlog");
}
