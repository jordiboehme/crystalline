//! Real-model tests for the local granite provider. They download the model
//! (about 220 MB on a cold cache), so they are `#[ignore]`d; no CI job runs
//! them, they are run by hand.
//!
//! `CRYSTALLINE_MODELS_DIR` must point at a directory of its own, and the
//! tests refuse to run without it: the default is the user's real model
//! cache, where a running daemon prunes models its setting does not name
//! (possibly mid-test) and 220 MB would land unasked. Run them
//! single-threaded so they do not race on the first-download file lock, and
//! with the Xet client's telemetry off, which the binary's `main` does for
//! every other download (`keep_xet_telemetry_off`):
//!
//! ```text
//! HF_XET_TELEMETRY_ENABLED=false CRYSTALLINE_MODELS_DIR=/path/to/scratch/models \
//!   cargo test -p crystalline-index --test it -- embed_model:: --ignored --nocapture --test-threads=1
//! ```
//!
//! Add `--features cuda` to run them on an NVIDIA GPU: the reference vectors
//! and the batch comparison then hold the GPU to the same tolerances, and
//! `the_model_loads_on_the_device_this_build_is_for` fails if it fell back.

#![cfg(feature = "local-embeddings")]

use std::path::Path;
use std::time::Instant;

use crystalline_core::config::EmbeddingsConfig;
use crystalline_index::ReadStore;
use crystalline_index::{
    ACCELERATION_ENV, ChunkParams, DeviceKind, EMBED_PAGE_SIZE, SearchMode, SearchQuery,
    TursoStore, download_local_model, provider_from_config, run_embedding_pass, sync_domain_with,
};

fn write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

fn engram(title: &str, permalink: &str, body: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n{body}\n"
    )
}

fn local_config() -> EmbeddingsConfig {
    EmbeddingsConfig {
        provider: "local".to_string(),
        model: "granite-embedding-97m-multilingual-r2".to_string(),
        endpoint: None,
        api_key_env: None,
        region: None,
        dimensions: None,
        background_requests_per_minute: None,
    }
}

/// Refuses to run against the user's real model cache: every test here
/// downloads into whatever `CRYSTALLINE_MODELS_DIR` names, and without it that
/// is `~/.cache/crystalline/models`. Asked first in every test, before any
/// download can start.
fn require_dedicated_models_dir() {
    assert!(
        crystalline_core::config::models_dir_is_user_provided(),
        "the embed_model tests need CRYSTALLINE_MODELS_DIR set to a directory of its own: \
         the default is your real model cache, which a running daemon prunes"
    );
}

#[tokio::test]
#[ignore = "downloads the real granite model"]
async fn model_download_reports_path_and_size() {
    require_dedicated_models_dir();
    let dl = download_local_model(&local_config()).await.unwrap();
    eprintln!(
        "model download: {} ({:.1} MB)",
        dl.path.display(),
        dl.bytes as f64 / (1024.0 * 1024.0)
    );
    assert!(dl.bytes > 1_000_000, "the weights are a real download");
    assert!(dl.path.exists());
}

#[tokio::test]
#[ignore = "downloads the real granite model"]
async fn semantic_query_without_term_overlap_ranks_related_engram_top_three() {
    require_dedicated_models_dir();
    let cfg = local_config();
    let provider = provider_from_config(&cfg).await.unwrap();
    assert_eq!(
        provider.dims(),
        384,
        "granite-embedding-97m-multilingual-r2 is 384 dimensional"
    );

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // Target: about authentication, but avoiding the query's surface words
    // (no "authentication", "login", "flow" or "user").
    write(
        root,
        "signing-in.md",
        &engram(
            "Signing in",
            "signing-in",
            "When someone proves who they are, the server hands back a signed session \
             credential that the browser keeps and presents on each later visit so they \
             stay recognized without typing their password again.",
        ),
    );
    // Decoy: shares the query's surface words but is about irrigation.
    write(
        root,
        "canal.md",
        &engram(
            "Canal control",
            "canal",
            "The authentication flow in the irrigation user manual explains how login \
             valves and flow meters regulate water across the canal network.",
        ),
    );
    // Filler engrams so top-3 is a real ranking.
    write(
        root,
        "pasta.md",
        &engram(
            "Pasta",
            "pasta",
            "Boil the pasta in salted water then toss it with olive oil, garlic and basil.",
        ),
    );
    write(
        root,
        "weather.md",
        &engram(
            "Weather",
            "weather",
            "A cold front will bring rain and gusty winds to the coast overnight.",
        ),
    );
    write(
        root,
        "cycling.md",
        &engram(
            "Cycling",
            "cycling",
            "Keep a steady cadence on the climb and shift down early before the gradient steepens.",
        ),
    );

    let store = TursoStore::open_in_memory().await.unwrap();
    let params = ChunkParams::for_model(provider.model_id());
    sync_domain_with(&store, "d", root, &params).await.unwrap();

    let started = Instant::now();
    let report = run_embedding_pass(&store, provider.as_ref(), |done, total| {
        eprintln!("  embedded {done}/{total}");
    })
    .await
    .unwrap();
    let secs = started.elapsed().as_secs_f64();
    eprintln!(
        "embedded {} chunks in {:.2}s ({:.1} chunks/s)",
        report.chunks,
        secs,
        report.chunks as f64 / secs.max(1e-6)
    );

    // A query with no term overlap with the target, embedded through
    // embed_queries so the model's own query convention applies.
    let qtext = "how do users authenticate and log in";
    let qvec = provider
        .embed_queries(&[qtext.to_string()])
        .await
        .unwrap()
        .remove(0);
    let page = store
        .search(&SearchQuery {
            text: Some(qtext.to_string()),
            mode: SearchMode::Semantic,
            query_embedding: Some(qvec),
            active_model: Some(provider.model_id().to_string()),
            min_similarity: Some(0.0),
            limit: 10,
            page: 1,
            ..SearchQuery::default()
        })
        .await
        .unwrap();

    let top3: Vec<&str> = page
        .items
        .iter()
        .take(3)
        .map(|h| h.permalink.as_str())
        .collect();
    eprintln!("top 3: {top3:?}");
    assert!(
        top3.contains(&"signing-in"),
        "the semantically related engram is in the top 3 despite no term overlap: {top3:?}"
    );

    // Re-syncing the unchanged corpus embeds nothing.
    sync_domain_with(&store, "d", root, &params).await.unwrap();
    let pending = store
        .chunks_needing_embedding(provider.model_id(), None, EMBED_PAGE_SIZE, None)
        .await
        .unwrap();
    assert!(pending.is_empty(), "a warm resync re-embeds nothing");
    eprintln!("warm resync: 0 re-embeds");
}

/// What makes the other tests here count for a GPU build: a model that fell
/// back to the CPU would pass every one of them.
#[tokio::test]
#[ignore = "downloads the real granite model"]
async fn the_model_loads_on_the_device_this_build_is_for() {
    require_dedicated_models_dir();
    let provider = provider_from_config(&local_config()).await.unwrap();
    let expected =
        if std::env::var(ACCELERATION_ENV).is_ok_and(|v| v.trim().eq_ignore_ascii_case("off")) {
            DeviceKind::Cpu
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            DeviceKind::Metal
        } else if cfg!(feature = "cuda") {
            DeviceKind::Cuda
        } else {
            DeviceKind::Cpu
        };
    let device = provider
        .device()
        .expect("the local model reports its device");
    assert_eq!(device.kind, expected, "{device}");
}

/// The point of the model swap: one fact said in two languages has to sit
/// closer together than either does to an unrelated fact in the same language.
#[tokio::test]
#[ignore = "downloads the real granite model"]
async fn a_german_statement_is_closer_to_its_english_twin_than_to_an_unrelated_one() {
    require_dedicated_models_dir();
    let provider = provider_from_config(&local_config()).await.unwrap();
    let vectors = provider
        .embed(&[
            "Der Build nutzt Node 18".to_string(),
            "The build uses Node 18".to_string(),
            "Deployments run on Fridays".to_string(),
        ])
        .await
        .unwrap();
    let twin = cosine(&vectors[0], &vectors[1]);
    let unrelated = cosine(&vectors[0], &vectors[2]);
    eprintln!("cosine: de/en twin {twin:.4}, unrelated {unrelated:.4}");
    assert!(
        twin > unrelated,
        "the German sentence is closer to its English twin ({twin:.4}) than to an unrelated English one ({unrelated:.4})"
    );
}

/// Gate 1 of the granite ruling (spec section 10): the vendored, patched
/// ModernBERT module reproduces the vendor's own ONNX export. A wrong
/// activation lands at cosine 0.78 to 0.88 and never trips a shape error, so
/// this is the only thing that proves the vectors are right. One text per
/// call first (no padding can differ), then the five as one padded batch,
/// which is the pad-id and mask check.
#[tokio::test]
#[ignore = "downloads the real granite model"]
async fn the_vendored_modernbert_reproduces_the_onnx_reference_vectors() {
    require_dedicated_models_dir();
    #[derive(serde::Deserialize)]
    struct Fixture {
        tolerance: Tolerance,
        items: Vec<Item>,
    }
    #[derive(serde::Deserialize)]
    struct Tolerance {
        min_cosine: f32,
        max_abs_diff: f32,
    }
    #[derive(serde::Deserialize)]
    struct Item {
        label: String,
        text: String,
        vector: Vec<f32>,
    }
    let fixture: Fixture =
        serde_json::from_str(include_str!("../fixtures/granite-parity.json")).unwrap();
    let provider = provider_from_config(&local_config()).await.unwrap();

    let mut single = Vec::new();
    for item in &fixture.items {
        let v = provider
            .embed(std::slice::from_ref(&item.text))
            .await
            .unwrap()
            .remove(0);
        let cos = cosine(&v, &item.vector);
        let diff = v
            .iter()
            .zip(&item.vector)
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        eprintln!("{}: cosine {cos:.9}, max abs diff {diff:.2e}", item.label);
        assert!(
            cos >= fixture.tolerance.min_cosine,
            "{}: cosine {cos}",
            item.label
        );
        assert!(
            diff <= fixture.tolerance.max_abs_diff,
            "{}: max abs diff {diff}",
            item.label
        );
        single.push(v);
    }

    let texts: Vec<String> = fixture.items.iter().map(|i| i.text.clone()).collect();
    let batched = provider.embed(&texts).await.unwrap();
    for ((item, one), many) in fixture.items.iter().zip(&single).zip(&batched) {
        let diff = one
            .iter()
            .zip(many)
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        eprintln!(
            "{}: padded batch vs single call, max abs diff {diff:.2e}",
            item.label
        );
        assert!(
            diff <= fixture.tolerance.max_abs_diff,
            "{}: the padded batch differs from the single call by {diff}",
            item.label
        );
    }
}

/// The provider cuts a batch into passes under an attention budget, shortest
/// rows first, and puts the vectors back in input order. A mixed batch, in no
/// particular order and with six rows at the 512-token cap (more than one pass
/// can hold), has to give every text the vector it gets alone, where nothing
/// is padded and a full-length text is a pass of one.
#[tokio::test]
#[ignore = "downloads the real granite model"]
async fn a_mixed_batch_split_into_passes_matches_one_text_at_a_time() {
    require_dedicated_models_dir();
    let provider = provider_from_config(&local_config()).await.unwrap();
    let words = [
        "river", "Zeitung", "ledger", "orbit", "Kaffee", "signal", "harbour", "Wolke", "kernel",
        "meadow", "Brücke", "lantern", "quarry", "Fenster", "pixel", "thunder",
    ];
    // Long enough that the tokenizer truncates it at 512 tokens.
    let long = |seed: usize| -> String {
        (0..900)
            .map(|i| words[(i * 7 + seed * 5 + i / 3) % words.len()])
            .collect::<Vec<_>>()
            .join(" ")
    };
    let texts: Vec<String> = vec![
        long(1),
        "short one".to_string(),
        long(2),
        "The build uses Node 18 and runs on every push.".to_string(),
        long(3),
        long(4),
        words.join(" ").repeat(6),
        "Ein kurzer deutscher Satz.".to_string(),
        long(5),
        long(6),
        words.join(", ").repeat(2),
        "x".to_string(),
    ];
    let batched = provider.embed(&texts).await.unwrap();
    assert_eq!(batched.len(), texts.len());
    for (i, (text, many)) in texts.iter().zip(&batched).enumerate() {
        let one = provider
            .embed(std::slice::from_ref(text))
            .await
            .unwrap()
            .remove(0);
        let diff = one
            .iter()
            .zip(many)
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        eprintln!("input {i}: batch vs alone, max abs diff {diff:.2e}");
        assert!(
            diff <= 1e-5,
            "input {i}: the batch differs from the single call by {diff}"
        );
    }
}

/// Unit vectors, so the dot product is the cosine.
fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
