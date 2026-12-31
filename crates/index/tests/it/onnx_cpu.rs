//! The real models through ONNX Runtime on the CPU, loaded the way the daemon
//! loads them on a machine whose card may not be used. See `onnx_runner.rs`
//! for where it runs. `CRYSTALLINE_MODELS_DIR` can name a folder with models;
//! what is missing there is downloaded, and without it everything is.

use std::time::Duration;

use crystalline_core::config::{EmbeddingsConfig, models_dir};
use crystalline_index::embed::LOCAL_MODELS;
use crystalline_index::nli::local::LocalNli;
use crystalline_index::nli::{ContradictionScorer, NliProfile, nli_model};
use crystalline_index::onnx::card_checks;
use crystalline_index::onnx::guard::PLUGIN_DLL;
use crystalline_index::onnx::testing::count_as_the_daemon;
use crystalline_index::onnx::win::is_loaded;
use crystalline_index::{
    CpuReason, DeviceKind, DeviceReport, Engine, download_local_model, download_onnx_file,
    provider_from_config,
};
use serde::Deserialize;

use super::onnx_runner::{Child, DeveloperModeKeys, Home, case, on_the_runner};

const MODELS: &str = "CRYSTALLINE_MODELS_DIR";

#[derive(Deserialize)]
struct Texts {
    items: Vec<Text>,
}

#[derive(Deserialize)]
struct Text {
    label: String,
    text: String,
    vector: Vec<f32>,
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

#[track_caller]
fn assert_near(label: &str, numbers: &[f32], reference: &[f32], limit: f32) {
    assert_eq!(numbers.len(), reference.len(), "{label}");
    let differences = numbers.iter().zip(reference).map(|(a, b)| (a - b).abs());
    let largest = differences.fold(0f32, f32::max);
    println!("{label}: largest difference {largest:.2e}");
    assert!(largest <= limit, "{label}: {largest}");
    assert!(numbers.iter().all(|number| number.is_finite()), "{label}");
}

#[track_caller]
fn assert_on_the_cpu(report: &DeviceReport, why: impl Fn(&CpuReason) -> bool) {
    println!("device: {report}");
    assert_eq!(report.kind, DeviceKind::Cpu);
    assert_eq!(report.engine, Engine::OnnxRuntime, "{report}");
    assert!(report.reason.as_ref().is_some_and(why), "{report}");
}

/// The part of a child: the embedding model.
async fn embed(why: impl Fn(&CpuReason) -> bool) {
    count_as_the_daemon();
    let config = EmbeddingsConfig {
        provider: "local".to_string(),
        model: LOCAL_MODELS[0].id.to_string(),
        endpoint: None,
        api_key_env: None,
        region: None,
        dimensions: None,
        background_requests_per_minute: None,
        acceleration: Default::default(),
    };
    download_local_model(&config).await.unwrap();
    download_onnx_file(&models_dir().unwrap(), &LOCAL_MODELS[0])
        .await
        .unwrap();
    let provider = provider_from_config(&config).await.unwrap();
    assert_on_the_cpu(&provider.device().unwrap(), &why);
    let fixture: Texts =
        serde_json::from_str(include_str!("../fixtures/granite-parity.json")).unwrap();
    let texts: Vec<String> = fixture.items.iter().map(|item| item.text.clone()).collect();
    let vectors = provider.embed(&texts).await.unwrap();
    assert_eq!(vectors.len(), texts.len());
    for (item, vector) in fixture.items.iter().zip(&vectors) {
        assert_near(&item.label, vector, &item.vector, 1e-5);
    }
    // A failure moves the model to candle without a word.
    assert_on_the_cpu(&provider.device().unwrap(), &why);
    assert!(card_checks().is_empty());
}

/// The part of a child: the contradiction model.
async fn score(why: impl Fn(&CpuReason) -> bool) {
    let model = nli_model(NliProfile::Full);
    download_onnx_file(&models_dir().unwrap(), model)
        .await
        .unwrap();
    let nli = LocalNli::load(model).await.unwrap();
    assert_on_the_cpu(&nli.device().unwrap(), &why);
    let text = include_str!("../fixtures/nli-parity-mdeberta-v3-base-xnli-2mil7.json");
    let reference: Pairs = serde_json::from_str(text).unwrap();
    for batch in reference.pairs.chunks(8) {
        let pairs: Vec<(String, String)> = batch
            .iter()
            .map(|pair| (pair.premise.clone(), pair.hypothesis.clone()))
            .collect();
        let logits = nli.logits(&pairs).unwrap();
        assert_eq!(logits.len(), batch.len());
        for (pair, logits) in batch.iter().zip(&logits) {
            assert_near(&pair.label, logits, &pair.logits, 1e-3);
        }
    }
    assert_on_the_cpu(&nli.device().unwrap(), &why);
}

/// Runs the test `name` in a child without the software card.
fn in_child(name: &str) {
    let Some(add_on) = on_the_runner(name) else {
        return;
    };
    let home = Home::new(&add_on);
    let models = std::env::var_os(MODELS).unwrap_or_else(|| home.path().join("models").into());
    let mut child = Child::new(&home)
        .with(MODELS, models)
        .with("HF_XET_TELEMETRY_ENABLED", "false")
        .with("RUST_LOG", "info");
    child.limit = Duration::from_secs(900);
    child.run(&format!("onnx_cpu::{name}"), "cpu").well();
}

/// The machine lists its adapters, finds no card, and the add-on is of use
/// all the same.
#[tokio::test]
async fn without_a_card_the_embedding_model_runs_through_onnx_runtime() {
    if case().is_none() {
        return in_child("without_a_card_the_embedding_model_runs_through_onnx_runtime");
    }
    embed(|why| matches!(why, CpuReason::NoCard(_))).await;
    assert!(is_loaded(PLUGIN_DLL));
}

/// The plug-in ends the process when it opens a card with Developer Mode on.
/// The library alone does not, and the plug-in is not even loaded.
#[tokio::test]
async fn with_developer_mode_on_both_models_run_and_the_plug_in_stays_away() {
    let name = "with_developer_mode_on_both_models_run_and_the_plug_in_stays_away";
    if case().is_none() {
        let _on = on_the_runner(name).map(|_| DeveloperModeKeys::set(1, None));
        return in_child(name);
    }
    let developer_mode = |why: &CpuReason| matches!(why, CpuReason::DeveloperMode(_));
    embed(developer_mode).await;
    score(developer_mode).await;
    assert!(!is_loaded(PLUGIN_DLL));
}
