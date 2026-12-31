//! The real models through the GPU add-on on the software adapter of Windows,
//! loaded the way the daemon loads them. See `onnx_runner.rs` for where it
//! runs. `CRYSTALLINE_MODELS_DIR` names a folder that the job keeps between
//! runs; what is missing there is downloaded.

use std::sync::Arc;
use std::time::Duration;

use crystalline_core::config::{EmbeddingsConfig, models_dir};
use crystalline_index::embed::LOCAL_MODELS;
use crystalline_index::nli::local::LocalNli;
use crystalline_index::nli::{ContradictionScorer, NliProfile, nli_model};
use crystalline_index::onnx::card_checks;
use crystalline_index::onnx::testing::{LOGIT_LIMIT, count_as_the_daemon};
use crystalline_index::{
    CpuReason, DeviceKind, EmbeddingProvider, download_local_model, download_onnx_file,
    provider_from_config,
};
use serde::Deserialize;

use super::onnx_runner::{Child, DeveloperModeKeys, Ended, Home, case, on_the_runner};
use super::onnx_telemetry::{LINGER, watch};

const MODELS: &str = "CRYSTALLINE_MODELS_DIR";

#[derive(Deserialize)]
struct Fixture {
    items: Vec<Item>,
    long_items: Vec<Item>,
    padded_batch: Vec<Item>,
    edge_items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    label: String,
    text: String,
    vector: Vec<f32>,
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("../fixtures/granite-parity.json")).unwrap()
}

/// Every text of the call gives its vector.
async fn compare(provider: &dyn EmbeddingProvider, call: &[Item]) {
    let texts: Vec<String> = call.iter().map(|item| item.text.clone()).collect();
    let vectors = provider.embed(&texts).await.unwrap();
    assert_eq!(vectors.len(), call.len());
    for (item, vector) in call.iter().zip(&vectors) {
        assert_eq!(vector.len(), item.vector.len());
        let difference = vector
            .iter()
            .zip(&item.vector)
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        println!("{}: largest difference {difference:.2e}", item.label);
        assert!(difference <= 1e-5, "{}: {difference}", item.label);
        assert!(vector.iter().all(|number| number.is_finite()));
    }
}

fn granite() -> EmbeddingsConfig {
    EmbeddingsConfig {
        provider: "local".to_string(),
        model: LOCAL_MODELS[0].id.to_string(),
        endpoint: None,
        api_key_env: None,
        region: None,
        dimensions: None,
        background_requests_per_minute: None,
        acceleration: Default::default(),
    }
}

/// The part of a child: loads the embedding model as the daemon does and says
/// what runs it.
async fn embed(case: &str) {
    count_as_the_daemon();
    download_local_model(&granite()).await.unwrap();
    download_onnx_file(&models_dir().unwrap(), &LOCAL_MODELS[0])
        .await
        .unwrap();
    let provider = provider_from_config(&granite()).await.unwrap();
    let report = provider.device().unwrap();
    println!("device: {report}");
    println!("checks: {:#?}", card_checks());
    let fixture = fixture();
    compare(provider.as_ref(), &fixture.items).await;
    match case {
        "card" => {
            assert_eq!(report.kind, DeviceKind::WebGpu);
            for item in fixture.long_items.chunks(1) {
                compare(provider.as_ref(), item).await;
            }
            compare(provider.as_ref(), &fixture.padded_batch).await;
            compare(provider.as_ref(), &fixture.edge_items).await;
            // A failure on the card moves the model to the CPU without a word.
            assert_eq!(provider.device().unwrap().kind, DeviceKind::WebGpu);
        }
        "not proven" => {
            assert_eq!(report.kind, DeviceKind::Cpu);
            assert!(matches!(report.reason, Some(CpuReason::NotProven(_))));
        }
        "developer mode" => {
            assert_eq!(report.kind, DeviceKind::Cpu);
            assert!(matches!(report.reason, Some(CpuReason::DeveloperMode(_))));
            assert!(card_checks().is_empty());
        }
        other => panic!("{other}"),
    }
}

/// A child that loads the real models on the software card.
fn with_the_models(home: &Home) -> Child<'_> {
    let mut child = Child::new(home)
        .with_the_software_card()
        .with(MODELS, std::env::var_os(MODELS).expect(MODELS))
        .with("HF_XET_TELEMETRY_ENABLED", "false")
        // Without the counted memory in the log nobody sees why a card was
        // not proven.
        .with("RUST_LOG", "info");
    // The first one downloads 600 MB or more.
    child.limit = Duration::from_secs(900);
    child
}

/// Runs the case in a child with the software card, `None` in the child.
async fn embed_in_child(name: &str, case_name: &str, trust: bool) -> Option<Ended> {
    if let Some(case) = case() {
        embed(&case).await;
        return None;
    }
    let home = Home::new(&on_the_runner(name)?);
    let mut child = with_the_models(&home);
    if !trust {
        child = child.without("CRYSTALLINE_GPU_TRUST_PICK");
    }
    Some(child.run(&format!("onnx_models::{name}"), case_name).well())
}

/// The load compares the reference texts itself, and this the rest of the
/// fixture, ten times closer.
#[tokio::test]
async fn the_embedding_model_gives_its_vectors_on_the_software_card() {
    let name = "the_embedding_model_gives_its_vectors_on_the_software_card";
    embed_in_child(name, "card", true).await;
}

#[tokio::test]
async fn the_embedding_model_leaves_a_card_that_nothing_proves() {
    let name = "the_embedding_model_leaves_a_card_that_nothing_proves";
    if let Some(ended) = embed_in_child(name, "not proven", false).await {
        let reason = "could not confirm which graphics card ran";
        assert!(ended.said.contains(reason));
    }
}

#[tokio::test]
async fn with_developer_mode_on_the_embedding_model_runs_on_the_cpu() {
    let name = "with_developer_mode_on_the_embedding_model_runs_on_the_cpu";
    let _on = (case().is_none() && on_the_runner(name).is_some())
        .then(|| DeveloperModeKeys::set(1, None));
    embed_in_child(name, "developer mode", true).await;
}

#[derive(Deserialize)]
struct Pairs {
    pairs: Vec<Pair>,
}

#[derive(Deserialize)]
struct Pair {
    label: String,
    premise: String,
    hypothesis: String,
    logits: Vec<f32>,
}

/// The part of the child: both models on the card at once.
async fn both_models() {
    count_as_the_daemon();
    let models = models_dir().unwrap();
    let model = nli_model(NliProfile::Full);
    download_local_model(&granite()).await.unwrap();
    download_onnx_file(&models, &LOCAL_MODELS[0]).await.unwrap();
    download_onnx_file(&models, model).await.unwrap();

    let embedding = provider_from_config(&granite()).await.unwrap();
    let nli = Arc::new(LocalNli::load(model).await.unwrap());
    let on_the_card = || {
        let devices = [embedding.device().unwrap(), nli.device().unwrap()];
        println!("devices: {}, {}", devices[0], devices[1]);
        devices.iter().all(|on| on.kind == DeviceKind::WebGpu)
    };
    assert!(on_the_card());
    let checks = card_checks();
    println!("checks: {checks:#?}");
    let checked: Vec<&str> = checks.iter().map(|check| check.what.as_str()).collect();
    assert_eq!(checked, ["embedding model", "contradiction model"]);

    // Both ask for the card at the same time.
    let text = include_str!("../fixtures/nli-parity-mdeberta-v3-base-xnli-2mil7.json");
    let reference: Pairs = serde_json::from_str(text).unwrap();
    let pairs: Vec<(String, String)> = reference
        .pairs
        .iter()
        .map(|pair| (pair.premise.clone(), pair.hypothesis.clone()))
        .collect();
    let scoring = {
        let (nli, pairs) = (Arc::clone(&nli), pairs.clone());
        tokio::task::spawn_blocking(move || {
            // The batches of the product, or less.
            pairs
                .chunks(8)
                .flat_map(|batch| nli.logits(batch).unwrap())
                .collect::<Vec<_>>()
        })
    };
    let fixture = fixture();
    compare(embedding.as_ref(), &fixture.items).await;
    let logits = scoring.await.unwrap();
    compare(embedding.as_ref(), &fixture.items).await;

    assert_eq!(logits.len(), reference.pairs.len());
    for (pair, logits) in reference.pairs.iter().zip(&logits) {
        assert_near(&pair.label, logits, &pair.logits);
    }
    // A failure on the card moves a model to the CPU without a word.
    assert!(on_the_card());

    // The same pairs on the CPU of this machine, short ones: that is candle
    // without optimization here.
    let short = &pairs[..2];
    let on_card = nli.score(short).unwrap();
    std::thread::sleep(LINGER);
    nli.inject_runtime_failure(1);
    let on_cpu = nli.score(short).unwrap();
    assert_eq!(nli.device().unwrap().kind, DeviceKind::Cpu);
    assert_near("card and CPU", &on_card, &on_cpu);
}

#[track_caller]
fn assert_near(label: &str, numbers: &[f32], reference: &[f32]) {
    assert_eq!(numbers.len(), reference.len(), "{label}");
    let near = |(a, b): (&f32, &f32)| (a - b).abs() <= LOGIT_LIMIT;
    println!("{label}: {numbers:?} against {reference:?}");
    assert!(numbers.iter().zip(reference).all(near), "{label}");
}

/// The contradiction model beside the embedding model, through the loaders of
/// the product, and neither tells Microsoft anything.
///
/// The software adapter names no video memory, and such a card counts as large
/// enough. So this does not show that a small card is refused, that both fit
/// into 6 GB, or which card holds them.
#[tokio::test]
async fn both_models_run_on_the_software_card_at_once_and_upload_nothing() {
    let name = "both_models_run_on_the_software_card_at_once_and_upload_nothing";
    if case().is_some() {
        return both_models().await;
    }
    let Some(add_on) = on_the_runner(name) else {
        return;
    };
    let home = Home::new(&add_on);
    let seen = watch(&home, || {
        with_the_models(&home)
            .run(&format!("onnx_models::{name}"), "both")
            .well()
    });
    seen.assert_nothing();
}
