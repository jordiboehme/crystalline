//! The local embedding provider: one of the models in [`crate::embed::models`]
//! via candle, on the Metal GPU of an Apple Silicon Mac or on the CPU, or
//! through ONNX Runtime when the optional GPU add-on for Windows is installed
//! and the model has a file for it ([`super::models::OnnxFile`]).
//!
//! The model files are fetched with hf-hub into Crystalline's own model cache
//! on first use (not hf-hub's default location). Which encoder the weights load
//! into and what a search query is prefixed with come from the model's table
//! entry: bge runs through candle's stock `bert` and wants a short instruction
//! in front of a query, granite runs through the vendored [`super::modernbert`]
//! and wants nothing in front of anything. Both produce a sentence embedding
//! from the `[CLS]` position followed by L2 normalization, and documents are
//! embedded bare under either. Inference runs on the device [`crate::device`]
//! picks (Metal on an Apple Silicon Mac when usable, the CPU otherwise), and
//! a GPU that fails after the load moves the model to the CPU for the rest of
//! the process ([`ModelSlot`]), with the failed call retried there. A graphics
//! card that the contradiction model lost too gets one more try. Both
//! inference and the weight load run on a blocking thread so neither stalls
//! the async runtime; the download itself is async and is awaited before that
//! thread starts. A load
//! failure of the pinned snapshot self-heals: that snapshot is removed and
//! fetched once more before giving up. The move to the CPU after a GPU failure
//! does the same, because it reads weights that a load on a graphics card
//! never opened.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config as BertConfig};
use crystalline_core::config::{self, EmbeddingsConfig};
use hf_hub::HFClient;
use tokenizers::{
    Encoding, PaddingDirection, PaddingParams, PaddingStrategy, Tokenizer, TruncationParams,
};

use super::models::{
    Architecture, LocalModel, SnapshotChoice, choose_snapshot, lookup_local_model,
    note_loaded_snapshot, older_snapshot_warning, remove_failed_pinned_snapshot,
};
use super::modernbert::{Config as ModernBertConfig, ModernBert};
use super::{DEFAULT_MODEL_ID, EmbeddingProvider};
use crate::device::{
    Candidate, CpuReason, DeviceReport, EMBEDDING_MODEL, Engine, ModelSlot, candle_candidate,
    load_on_best,
};
use crate::error::{IndexError, Result};
use crate::heal::{Heal, build_or_heal};
use crate::hub::{HubFiles, HubRepo, cache_client, ensure_files, models_cache_dir, pad_id, read};

/// The model's maximum input length in tokens. Both table entries truncate
/// here: the chunker never produces more, and granite's 32k positions
/// notwithstanding the cap is what bounds the tokenizer's own allocation.
const MAX_INPUT_TOKENS: usize = 512;
/// The hard character cap applied to every input before tokenization. The
/// tokenizer materializes the full `Encoding` (ids, tokens, offsets and masks,
/// tens of bytes per token) and only then truncates to [`MAX_INPUT_TOKENS`], so
/// an oversized input costs memory proportional to its length. Six characters
/// per token is well above any real ratio, so this never cuts a chunk the
/// chunker produced; it only bounds a caller that skipped chunking.
const MAX_INPUT_CHARS: usize = MAX_INPUT_TOKENS * 6;
/// How much attention one forward pass may hold, in rows times the square of
/// the padded length. The encoder builds a full `seq x seq` score matrix per
/// head for every row, in f32, and up to three of them are alive at once per
/// layer, so a pass costs about 144 bytes per unit of this budget on top of
/// its linear part. Two rows at the 512-token cap is the most one pass may
/// hold; shorter rows fit more to a pass. A caller's batch is split into
/// passes under this budget, see [`plan_passes`].
///
/// Measured on 512-token chunks (2026-11-13). Memory, Linux container with 2
/// CPUs: the whole 16-row batch in one pass held about 1.1 GiB on top of the
/// idle process, four rows about 0.3 GiB, two rows about 0.25 GiB.
/// Throughput, one process with the pass sizes interleaved: on Linux (2 CPUs)
/// 16 rows 2.81 to 2.86 chunks/s, four rows 3.27 to 3.35, two rows 3.28 to
/// 3.41; on Metal 16 rows 5.80 to 6.32, four rows 8.02 to 8.63, two rows 8.76
/// to 9.37. Only a Mac's CPU preferred four rows (2.17 against 1.60 for two).
const ATTENTION_BUDGET: usize = 2 * MAX_INPUT_TOKENS * MAX_INPUT_TOKENS;

/// A locally hosted provider, running the model its configuration named.
pub struct LocalProvider {
    inner: Arc<ModelSlot<Encoder>>,
    model: &'static LocalModel,
}

/// The loaded model, tokenizer and device, shared into the blocking inference
/// task through its [`ModelSlot`], which also holds the device report.
struct Encoder {
    loaded: Loaded,
    tokenizer: Tokenizer,
    /// Where candle has the model. ONNX Runtime does not read it.
    device: Device,
    /// How much attention one forward pass may hold, see [`ATTENTION_BUDGET`].
    pass_budget: usize,
}

/// The encoders behind one seam. All return `(batch, seq, hidden)`.
enum Loaded {
    Bert(Box<BertModel>),
    ModernBert(ModernBert),
    /// Through ONNX Runtime, and whether on the graphics card, where its calls
    /// go before those of the contradiction check.
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
    Onnx(Box<dyn crate::onnx::gpu::TokenModel>, bool),
}

/// Who waits for an embedding call.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// Somebody who searches.
    Search,
    /// Nobody: texts for the index, or a test of the model.
    Documents,
}

impl LocalProvider {
    /// Load the provider, downloading the model on first use. The fetch is
    /// awaited; the weight load runs on a blocking thread because it mmaps and
    /// parses the weights.
    pub async fn load(cfg: &EmbeddingsConfig) -> Result<LocalProvider> {
        // Refused here rather than guessed: a model whose architecture and
        // prefix the code does not know produces vectors that are quietly
        // wrong.
        let model = lookup_local_model(configured_or_default(cfg))?;
        let cache_dir = models_cache_dir()?;
        let encoder = load_encoder(&cache_dir, model).await?;
        Ok(LocalProvider {
            inner: Arc::new(encoder),
            model,
        })
    }

    /// The batch path both entry points share: already prefixed and capped.
    async fn run(&self, texts: Vec<String>, purpose: Purpose) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let inner = self.inner.clone();
        // A GPU failure here moves the model to the CPU and serves this same
        // batch there, so a query embedding never fails a search because of it.
        tokio::task::spawn_blocking(move || {
            inner.run(|encoder| embed_texts(encoder, &texts, purpose))
        })
        .await
        .map_err(|e| IndexError::Embedding(format!("embedding task failed: {e}")))?
    }
}

#[async_trait]
impl EmbeddingProvider for LocalProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        // Documents are embedded bare under both models. The character cap is
        // applied here, where the batch is first copied for the blocking task,
        // so an oversized chunk row bounds every copy downstream. See
        // MAX_INPUT_CHARS.
        let prepared: Vec<String> = texts
            .iter()
            .map(|t| cap_chars(t, MAX_INPUT_CHARS).to_string())
            .collect();
        self.run(prepared, Purpose::Documents).await
    }

    async fn embed_queries(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        // The table entry's query prefix: bge's instruction, granite's nothing.
        // Capped before the prefix so the prefix always survives the cap.
        let prepared: Vec<String> = texts
            .iter()
            .map(|t| self.model.query_text(cap_chars(t, MAX_INPUT_CHARS)))
            .collect();
        self.run(prepared, Purpose::Search).await
    }

    fn model_id(&self) -> &str {
        self.model.id
    }

    fn dims(&self) -> usize {
        self.model.dims
    }

    fn max_input_tokens(&self) -> usize {
        MAX_INPUT_TOKENS
    }

    fn device(&self) -> Option<DeviceReport> {
        Some(self.inner.report())
    }
}

/// The model a configuration names, or the default when it names none.
fn configured_or_default(cfg: &EmbeddingsConfig) -> &str {
    let requested = cfg.model.trim();
    if requested.is_empty() {
        DEFAULT_MODEL_ID
    } else {
        requested
    }
}

/// Pre-fetch the model files and report the cache location and size. Always
/// the pinned commit, whatever older snapshot the cache holds: after this, the
/// next start loads the pinned one.
pub async fn download(cfg: &EmbeddingsConfig) -> Result<super::ModelDownload> {
    fetch_pinned(cfg, true).await
}

/// [`download`] without the first-use notice or a progress line, for a daemon
/// fetching the pinned commit in the background while it serves on an older
/// snapshot.
pub async fn update(cfg: &EmbeddingsConfig) -> Result<super::ModelDownload> {
    fetch_pinned(cfg, false).await
}

async fn fetch_pinned(cfg: &EmbeddingsConfig, announce: bool) -> Result<super::ModelDownload> {
    let model = lookup_local_model(configured_or_default(cfg))?;
    let cache_dir = models_cache_dir()?;
    let files = ensure_files(&cache_dir, &hub_repo(model), announce).await?;
    // Metadata sizing only: a handful of stat calls, which no blocking task
    // has to carry now that the fetch itself is async.
    let bytes = files
        .paths()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    let path = files
        .weights()?
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or(cache_dir);
    Ok(super::ModelDownload { path, bytes })
}

/// What the shared hub fetch needs to know about an embedding model.
fn hub_repo(model: &'static LocalModel) -> HubRepo<'static> {
    HubRepo {
        repo: model.repo,
        revision: model.revision,
        files: model.files,
        download_mb: model.download_mb,
        what: "embedding model",
    }
}

/// The files a start loads: the snapshot [`choose_snapshot`] picks from the
/// cache alone. The pinned commit goes through [`ensure_files_with`] as
/// before (no network call when it is complete); an older complete snapshot
/// is used as it is, with no network call and one warning; only when the cache
/// holds no complete snapshot at all is the pinned commit downloaded.
async fn load_files_with(
    client: &HFClient,
    cache_dir: &Path,
    model: &'static LocalModel,
) -> Result<(HubFiles, SnapshotChoice)> {
    // A blocking thread: comparing a copied pre-seed with the pinned commit
    // hashes both weight files.
    let dir = cache_dir.to_path_buf();
    let choice = tokio::task::spawn_blocking(move || choose_snapshot(&dir, model))
        .await
        .map_err(|e| IndexError::Embedding(format!("model cache check failed: {e}")))?;
    if let SnapshotChoice::Older { commit, .. } = &choice {
        if let Some(warning) = older_snapshot_warning(model, &choice) {
            tracing::warn!(
                model = model.id,
                commit = %commit,
                pinned = model.revision,
                "{warning}"
            );
        }
        let files = HubFiles::from_snapshot(cache_dir, &hub_repo(model), commit);
        return Ok((files, choice));
    }
    let files = ensure_files_with(client, cache_dir, model, true).await?;
    Ok((files, choice))
}

/// [`crate::hub::ensure_files_with`] for an embedding model, so a test can
/// point the network side at a listener it controls. Every request names
/// `model.revision`.
async fn ensure_files_with(
    client: &HFClient,
    cache_dir: &Path,
    model: &'static LocalModel,
    announce: bool,
) -> Result<HubFiles> {
    crate::hub::ensure_files_with(
        client,
        cache_dir,
        &hub_repo(model),
        announce,
        &crate::hub::HubLimits::default(),
    )
    .await
}

/// [`crate::hub::cached_path`] for one of an embedding model's files at its
/// pinned commit, with no network call.
#[cfg(test)]
async fn cached_path(
    client: &HFClient,
    model: &'static LocalModel,
    name: &str,
) -> Result<Option<std::path::PathBuf>> {
    crate::hub::cached_path(client, &hub_repo(model), name).await
}

/// Load the model, self-healing once from a corrupt cache. The fetch is awaited
/// here; only the weight load goes to a blocking thread.
async fn load_encoder(cache_dir: &Path, model: &'static LocalModel) -> Result<ModelSlot<Encoder>> {
    let client = cache_client(cache_dir)?;
    load_encoder_with(&client, cache_dir, model).await
}

/// [`load_encoder`] on a given client, so a test can point the network side
/// at a listener it controls.
///
/// An older snapshot that fails to build is never wiped: it may be the only
/// copy an air-gapped host has, or a pre-seed the user owns. It is logged and
/// left as it is. When the pinned commit is simply not cached yet, the start
/// falls through to the pinned path (download, then the self-heal below);
/// when the pinned commit is cached with other weights, the start fails
/// rather than load weights the index was not embedded with. The self-heal
/// is the pinned path's alone, and it removes only the pinned snapshot it
/// failed to build.
async fn load_encoder_with(
    client: &HFClient,
    cache_dir: &Path,
    model: &'static LocalModel,
) -> Result<ModelSlot<Encoder>> {
    let (files, choice) = load_files_with(client, cache_dir, model).await?;
    if let SnapshotChoice::Older {
        commit,
        pinned_differs,
    } = choice
    {
        let snapshot = files.snapshot_dir()?;
        match build_on_blocking(files, model, None).await {
            Ok(encoder) => {
                note_loaded_snapshot(&snapshot);
                return Ok(encoder);
            }
            Err(e) if pinned_differs => {
                return Err(IndexError::Embedding(format!(
                    "cached commit {commit} of embedding model {} failed to load ({e}), and \
                     the pinned commit {} is not used in its place because its weights or \
                     tokenizer differ from the ones the index was embedded with; the cache \
                     was left as it is",
                    model.id, model.revision
                )));
            }
            Err(e) => {
                tracing::warn!(
                    model = model.id,
                    commit = %commit,
                    pinned = model.revision,
                    "cached commit {commit} of the embedding model failed to load ({e}); \
                     leaving it in place and using the pinned commit {} instead",
                    model.revision
                );
                let files = ensure_files_with(client, cache_dir, model, true).await?;
                return load_pinned(client, cache_dir, model, files).await;
            }
        }
    }
    load_pinned(client, cache_dir, model, files).await
}

/// Build the pinned commit's files, self-healing once from a corrupt cache:
/// the pinned snapshot is removed and fetched again before the failure is
/// surfaced.
async fn load_pinned(
    client: &HFClient,
    cache_dir: &Path,
    model: &'static LocalModel,
    files: HubFiles,
) -> Result<ModelSlot<Encoder>> {
    let snapshot = files.snapshot_dir()?;
    let heal = Heal::new(client, cache_dir);
    match build_on_blocking(files, model, Some(heal)).await {
        Ok(encoder) => {
            note_loaded_snapshot(&snapshot);
            Ok(encoder)
        }
        Err(first) => {
            // A truncated or corrupt download: remove the pinned snapshot
            // (and, in Crystalline's own cache, the blobs only it used) and
            // fetch once more before surfacing the failure. Never another
            // snapshot, and never anything else in a folder the user provides.
            tracing::warn!(
                model = model.id,
                error = %first,
                "the embedding model failed to load; downloading it again once"
            );
            remove_failed_pinned_snapshot(cache_dir, model, config::models_dir_is_user_provided());
            let files = ensure_files_with(client, cache_dir, model, true).await?;
            let snapshot = files.snapshot_dir()?;
            // This was the one download, so the slot does not do another.
            let encoder = build_on_blocking(files, model, None).await?;
            note_loaded_snapshot(&snapshot);
            Ok(encoder)
        }
    }
}

/// The checks a build makes that need no device: `config.json` parses and
/// names this model. A cache that holds the wrong files, or files that are
/// not a model at all, fails here, by name, before a GPU is opened for it
/// and rather than deep inside candle on a missing tensor. Answers the
/// config text, so every build of this load reads the file once.
fn check_files(files: &HubFiles, model: &LocalModel) -> Result<String> {
    let config_text = read(files.config()?)?;
    check_model_type(&config_text, model)?;
    Ok(config_text)
}

/// [`build_encoder`] on a blocking thread: it mmaps and parses the weights.
/// The device is the best one that builds the model and embeds a warm-up
/// text: a graphics card through the GPU add-on, then ONNX Runtime from the
/// add-on on the CPU, then the GPU that is built in, then candle on the CPU.
/// Every failure falls back to candle on the CPU, so the error this returns,
/// and with it the self-heal in [`load_pinned`], is always the one of that
/// last way.
///
/// The slot keeps the files to build the model once more on the CPU when the
/// GPU fails after this load. That rebuild runs no warm-up. With `heal` it
/// may download the files again once, see [`rebuild`]; its error is returned
/// to the call that needed it.
async fn build_on_blocking(
    files: HubFiles,
    model: &'static LocalModel,
    heal: Option<Heal>,
) -> Result<ModelSlot<Encoder>> {
    tokio::task::spawn_blocking(move || {
        let config_text = check_files(&files, model)?;
        let build = |device: &Device| build_encoder(&files, &config_text, model, device);
        let candle = candle_candidate(EMBEDDING_MODEL, &build);
        let last = || build(&Device::Cpu);
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
        let loaded = onnx::load(
            EMBEDDING_MODEL,
            crate::onnx::runtime::for_a_load,
            &crate::onnx::gpu::CARD_GATE,
            onnx::Source {
                files: &files,
                config_text: &config_text,
                model,
                reference: &|| crate::onnx::parity::embedding_reference(),
            },
            candle,
            last,
        );
        #[cfg(not(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")))]
        let loaded = first_that_works(EMBEDDING_MODEL, candle, last);
        let (encoder, report) = loaded?;
        // Only a daemon gets this far, and its add-on works now.
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
        if report.engine == Engine::OnnxRuntime {
            crate::onnx::remove_older_add_ons();
        }
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
        if report.kind == crate::device::DeviceKind::WebGpu {
            let source = (files.clone(), config_text.clone());
            let slot = slot(encoder, report, files, config_text, model, heal);
            return Ok(onnx::with_a_way_back(
                slot,
                &crate::onnx::gpu::CARD_GATE,
                source,
                move |files, config_text| {
                    onnx::again(
                        EMBEDDING_MODEL,
                        crate::onnx::runtime::for_a_load,
                        &crate::onnx::gpu::CARD_GATE,
                        onnx::Source {
                            files,
                            config_text,
                            model,
                            reference: &|| crate::onnx::parity::embedding_reference(),
                        },
                    )
                },
            ));
        }
        Ok(slot(encoder, report, files, config_text, model, heal))
    })
    .await
    .map_err(|e| IndexError::Embedding(format!("model load task failed: {e}")))?
}

/// The loaded encoder, with [`rebuild`] for the time when its GPU fails.
fn slot(
    encoder: Encoder,
    report: DeviceReport,
    files: HubFiles,
    config_text: String,
    model: &'static LocalModel,
    heal: Option<Heal>,
) -> ModelSlot<Encoder> {
    ModelSlot::new(
        EMBEDDING_MODEL,
        encoder,
        report,
        IndexError::Embedding,
        move || rebuild(&files, &config_text, model, heal.as_ref()),
    )
}

/// The encoder on the CPU after its GPU failed. A graphics card has its own
/// file of the model, so nobody may have read these weights yet: with `heal`
/// damaged ones are downloaded again once, as in [`load_pinned`].
fn rebuild(
    files: &HubFiles,
    config_text: &str,
    model: &'static LocalModel,
    heal: Option<&Heal>,
) -> Result<Encoder> {
    build_or_heal(files, &model.pinned(), &hub_repo(model), heal, |files| {
        build_encoder(files, config_text, model, &Device::Cpu)
    })
}

/// The encoder from the first of these ways that works, or from `last`, and
/// what it runs on. A way works when it embeds a text. The ways through ONNX
/// Runtime have done far more than that before they give the encoder out.
fn first_that_works<'a>(
    what: &str,
    ways: impl IntoIterator<Item = std::result::Result<Candidate<'a, Encoder>, CpuReason>>,
    last: impl Fn() -> Result<Encoder>,
) -> Result<(Encoder, DeviceReport)> {
    load_on_best(what, ways.into_iter().collect(), last, |encoder, on| {
        if on.engine == Engine::OnnxRuntime {
            return Ok(());
        }
        embed_texts(encoder, &["warm-up".to_string()], Purpose::Documents).map(|_| ())
    })
}

/// The model's tokenizer, set up for [`embed_texts`]. `config_text` is the
/// `config.json` that [`check_files`] already read and checked.
fn load_tokenizer(files: &HubFiles, config_text: &str) -> Result<Tokenizer> {
    let mut tokenizer = Tokenizer::from_file(files.tokenizer()?)
        .map_err(|e| IndexError::Embedding(format!("loading tokenizer.json: {e}")))?;
    let tokenizer_config_text = match files.tokenizer_config() {
        Some(path) => read(path)?,
        None => "{}".to_string(),
    };
    let pad = pad_id(&tokenizer, &tokenizer_config_text, config_text)?;
    // Padding on the right is what lets `embed_texts` cut a shorter pass out
    // of the batch: the first `len` positions of every row are that row.
    tokenizer.with_padding(Some(PaddingParams {
        strategy: PaddingStrategy::BatchLongest,
        direction: PaddingDirection::Right,
        pad_id: pad,
        ..PaddingParams::default()
    }));
    tokenizer
        .with_truncation(Some(TruncationParams {
            max_length: MAX_INPUT_TOKENS,
            ..TruncationParams::default()
        }))
        .map_err(|e| IndexError::Embedding(format!("configuring truncation: {e}")))?;
    Ok(tokenizer)
}

/// Build the encoder with candle on `device`.
fn build_encoder(
    files: &HubFiles,
    config_text: &str,
    model: &LocalModel,
    device: &Device,
) -> Result<Encoder> {
    let tokenizer = load_tokenizer(files, config_text)?;
    let device = device.clone();
    // Safety: the file is a snapshot from the model cache, either the pinned
    // download or an older snapshot of the same repository a person placed
    // there; mmap is the standard candle load path, and a file changed under
    // the mapping is a corrupt cache, which the loader reports. BF16 weights (granite) become F32 here.
    let vb = unsafe {
        VarBuilder::from_mmaped_safetensors(
            std::slice::from_ref(files.weights()?),
            DType::F32,
            &device,
        )
        .map_err(|e| IndexError::Embedding(format!("loading weights: {e}")))?
    };
    let loaded = match model.architecture {
        Architecture::Bert => {
            let config: BertConfig = parse_config(config_text)?;
            Loaded::Bert(Box::new(BertModel::load(vb, &config).map_err(build_error)?))
        }
        Architecture::ModernBert => {
            let config: ModernBertConfig = parse_config(config_text)?;
            Loaded::ModernBert(ModernBert::load(vb, &config).map_err(build_error)?)
        }
    };

    Ok(Encoder {
        loaded,
        tokenizer,
        device,
        pass_budget: ATTENTION_BUDGET,
    })
}

fn parse_config<T: serde::de::DeserializeOwned>(config_json: &str) -> Result<T> {
    serde_json::from_str(config_json)
        .map_err(|e| IndexError::Embedding(format!("parsing config.json: {e}")))
}

fn build_error(e: candle_core::Error) -> IndexError {
    IndexError::Embedding(format!("building model: {e}"))
}

/// The `model_type` in `config.json` must be the table entry's.
fn check_model_type(config_json: &str, model: &LocalModel) -> Result<()> {
    let value: serde_json::Value = serde_json::from_str(config_json)
        .map_err(|e| IndexError::Embedding(format!("parsing config.json: {e}")))?;
    match value.get("model_type").and_then(|v| v.as_str()) {
        Some(found) if found == model.model_type() => Ok(()),
        found => Err(IndexError::Embedding(format!(
            "the cached config.json for {} declares model_type {:?}, expected \"{}\"; the model cache holds the wrong files",
            model.repo,
            found,
            model.model_type()
        ))),
    }
}

/// Truncate to at most `max_chars` characters on a char boundary.
fn cap_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

/// The vectors of these texts, in passes. `purpose` decides whose pass comes
/// first where ONNX Runtime runs the model. candle has no queue.
#[cfg_attr(
    not(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)),
    allow(unused_variables)
)]
fn embed_texts(encoder: &Encoder, texts: &[String], purpose: Purpose) -> Result<Vec<Vec<f32>>> {
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
    let (_first, behind) = onnx::turns(encoder, purpose);
    // The last line of defense before `encode_batch`, a no-op on a batch the
    // caller already capped. The batch is copied for `encode_batch` either way,
    // so the cap costs nothing on top.
    let inputs: Vec<String> = texts
        .iter()
        .map(|t| cap_chars(t, MAX_INPUT_CHARS).to_string())
        .collect();
    // `true` is what puts `<|startoftext|>` at position 0 for granite and
    // `[CLS]` there for bge, which is what the pooling below reads.
    let encodings = encoder
        .tokenizer
        .encode_batch(inputs, true)
        .map_err(|e| IndexError::Embedding(format!("tokenizing: {e}")))?;
    // Each row's real length: its attention mask is 1 up to there and 0 over
    // the right padding the tokenizer added to reach the batch's longest.
    let lengths: Vec<usize> = encodings
        .iter()
        .map(|e| e.get_attention_mask().iter().filter(|&&m| m != 0).count())
        .collect();
    embed_in_passes(&lengths, encoder.pass_budget, |rows, len| {
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
        let _turn = behind.map(crate::onnx::turns::Turns::behind);
        encode_pass(encoder, &encodings, rows, len)
            .map_err(|e| IndexError::Embedding(format!("inference: {e}")))
    })
}

/// Split a batch into forward passes that each stay under `budget` (rows
/// times the square of the pass's padded length), run `pass` on each with the
/// row indices it covers and the length to pad them to, and put the vectors
/// back in the order of the batch. The rows go to the passes shortest first,
/// so a pass pads its members to a length close to their own: less padding
/// is less work, and a long row no longer makes every short one in its batch
/// pay for the full length.
fn embed_in_passes<F>(lengths: &[usize], budget: usize, mut pass: F) -> Result<Vec<Vec<f32>>>
where
    F: FnMut(&[usize], usize) -> Result<Vec<Vec<f32>>>,
{
    let mut out: Vec<Option<Vec<f32>>> = vec![None; lengths.len()];
    for rows in plan_passes(lengths, budget) {
        let len = rows.iter().map(|&i| lengths[i]).max().unwrap_or(0);
        let vectors = pass(&rows, len)?;
        if vectors.len() != rows.len() {
            return Err(IndexError::Embedding(format!(
                "inference returned {} vectors for {} inputs",
                vectors.len(),
                rows.len()
            )));
        }
        for (&i, v) in rows.iter().zip(vectors) {
            out[i] = Some(v);
        }
    }
    out.into_iter()
        .map(|v| v.ok_or_else(|| IndexError::Embedding("an input was not embedded".to_string())))
        .collect()
}

/// The passes for rows of these `lengths`: row indices, shortest first, cut
/// greedily so that a pass's row count times the square of its longest row
/// stays within `budget`. A row that alone exceeds the budget (only possible
/// with a budget under one full-length row) gets a pass of its own, so every
/// row is embedded.
pub(crate) fn plan_passes(lengths: &[usize], budget: usize) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..lengths.len()).collect();
    order.sort_by_key(|&i| lengths[i]);
    let mut passes: Vec<Vec<usize>> = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    for i in order {
        // Sorted ascending, so the row being added is the pass's longest.
        let len = lengths[i].max(1);
        if !current.is_empty() && (current.len() + 1) * len * len > budget {
            passes.push(std::mem::take(&mut current));
        }
        current.push(i);
    }
    if !current.is_empty() {
        passes.push(current);
    }
    passes
}

/// One forward pass over the `rows` of a tokenized batch, each cut to its
/// first `len` positions (the batch is right padded, so that is the row plus
/// the padding this pass needs). Answers one L2-normalized vector per row, in
/// the order of `rows`.
fn encode_pass(
    encoder: &Encoder,
    encodings: &[Encoding],
    rows: &[usize],
    len: usize,
) -> std::result::Result<Vec<Vec<f32>>, String> {
    let batch = rows.len();
    let mut ids: Vec<u32> = Vec::with_capacity(batch * len);
    let mut mask: Vec<u32> = Vec::with_capacity(batch * len);
    for &row in rows {
        let enc = &encodings[row];
        ids.extend_from_slice(&enc.get_ids()[..len]);
        mask.extend_from_slice(&enc.get_attention_mask()[..len]);
    }
    match &encoder.loaded {
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
        Loaded::Onnx(model, _) => onnx::vectors(model.as_ref(), &ids, &mask, batch, len),
        candle => candle_vectors(candle, &encoder.device, ids, mask, (batch, len))
            .map_err(|e| e.to_string()),
    }
}

/// [`encode_pass`] with candle: `ids` and `mask` hold one row after the
/// other, `shape` is their number and length.
fn candle_vectors(
    loaded: &Loaded,
    device: &Device,
    ids: Vec<u32>,
    mask: Vec<u32>,
    shape: (usize, usize),
) -> candle_core::Result<Vec<Vec<f32>>> {
    let input_ids = Tensor::from_vec(ids, shape, device)?;
    let attention = Tensor::from_vec(mask, shape, device)?;
    let sequence = match loaded {
        Loaded::Bert(model) => {
            let token_type = input_ids.zeros_like()?;
            model.forward(&input_ids, &token_type, Some(&attention))?
        }
        // ModernBERT has no segment embeddings and takes the raw
        // (batch, seq) mask: it builds its own 4D additive mask and the
        // sliding-window band inside `forward`. Do not pre-expand it.
        Loaded::ModernBert(model) => model.forward(&input_ids, &attention)?,
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
        Loaded::Onnx(..) => candle_core::bail!("this model is not candle's"),
    };
    // (batch, seq, hidden) out of either encoder; the sentence vector is
    // the [CLS] position (both models' own pooling), then L2 norm.
    let pooled = cls_pool(&sequence)?;
    let normalized = normalize_l2(&pooled)?;
    normalized.to_vec2::<f32>()
}

/// The `[CLS]` position of every row: position 0, which the tokenizer's
/// post-processor guarantees is the start token for both table entries.
fn cls_pool(sequence: &Tensor) -> candle_core::Result<Tensor> {
    sequence.narrow(1, 0, 1)?.squeeze(1)
}

fn normalize_l2(v: &Tensor) -> candle_core::Result<Tensor> {
    v.broadcast_div(&v.sqr()?.sum_keepdim(1)?.sqrt()?)
}

/// The model through ONNX Runtime from the GPU add-on.
#[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
mod onnx {
    use super::*;
    use std::cell::OnceCell;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::device::Return;
    use crate::embed::OnnxFile;
    use crate::embed::onnx_file::onnx_file;
    use crate::onnx::candidate::Wanted;
    use crate::onnx::card::EMBEDDING_CARD_MEMORY_MB;
    use crate::onnx::gpu::{AddOn, Checked, Gate, TokenModel};
    use crate::onnx::parity::{
        CARD_VECTOR_LIMIT, CPU_VECTOR_LIMIT, Row, larger, largest_difference, wrong_vectors,
    };
    use crate::onnx::turns::{CARD_TURNS, CPU_TURNS, First, Turns};

    /// What depends on where ONNX Runtime runs the model.
    #[derive(Clone, Copy)]
    struct Way {
        /// What it is called in a reason.
        engine: &'static str,
        /// How much one pass may hold.
        pass_budget: usize,
        shares_card: bool,
        /// How far a number of a vector may be from the reference.
        limit: f32,
    }

    const ON_CARD: Way = Way {
        engine: "webgpu",
        pass_budget: CARD_ATTENTION_BUDGET,
        shares_card: true,
        limit: CARD_VECTOR_LIMIT,
    };

    const ON_CPU: Way = Way {
        engine: "onnx runtime",
        pass_budget: CPU_ATTENTION_BUDGET,
        shares_card: false,
        limit: CPU_VECTOR_LIMIT,
    };

    /// [`ATTENTION_BUDGET`] on a graphics card, which wants more work at once:
    /// 16 rows at the 512-token cap, a whole batch of the embedding pass.
    pub(super) const CARD_ATTENTION_BUDGET: usize = 16 * MAX_INPUT_TOKENS * MAX_INPUT_TOKENS;

    /// [`ATTENTION_BUDGET`] for ONNX Runtime on the CPU: one row at the
    /// 512-token cap, half of what candle gets. A search waits for the pass
    /// that runs, so a pass is short. Measured on a busy Mac (2026-12-31, the
    /// two budgets in turns): 1 to 16 percent slower with rows at the cap,
    /// about 5 percent with 250 words, no slower with mixed lengths.
    pub(super) const CPU_ATTENTION_BUDGET: usize = MAX_INPUT_TOKENS * MAX_INPUT_TOKENS;

    /// What a build of the model reads.
    #[derive(Clone, Copy)]
    pub(super) struct Source<'a> {
        pub(super) files: &'a HubFiles,
        pub(super) config_text: &'a str,
        pub(super) model: &'a LocalModel,
        /// What the model must give through ONNX Runtime, one list for each
        /// call. Read only for a session there.
        pub(super) reference: &'a dyn Fn() -> &'a [Vec<Row>],
    }

    /// [`first_that_works`] with the ways through the add-on before `candle`:
    /// the graphics card, then the CPU.
    pub(super) fn load<'a>(
        what: &'a str,
        addon: impl FnOnce() -> std::result::Result<&'a dyn AddOn, CpuReason>,
        gate: &'a Gate,
        source: Source<'a>,
        candle: Option<std::result::Result<Candidate<'a, Encoder>, CpuReason>>,
        last: impl Fn() -> Result<Encoder>,
    ) -> Result<(Encoder, DeviceReport)> {
        let Some(onnx) = &source.model.onnx else {
            return first_that_works(what, candle, last);
        };
        let addon = crate::onnx::candidate::asked(addon);
        // Read once, however many ways need it.
        let found = OnceCell::new();
        let file = || {
            let read = || onnx_file(source.files, source.model, onnx);
            found.get_or_init(read).clone()
        };
        let card = card(what, || addon.clone(), gate, source, |_| file());
        let cpu = crate::onnx::candidate::on_cpu(what, addon.clone(), file, move |session| {
            check(session, source, ON_CPU)
        });
        let ways = card.into_iter().chain(cpu).chain(candle);
        first_that_works(what, ways, last)
    }

    /// The model on the graphics card, or why there is no way to it, see
    /// [`candidate`](crate::onnx::candidate::candidate). Nothing at all for a
    /// model that is not for the add-on.
    pub(super) fn candidate<'a>(
        what: &'a str,
        addon: impl FnOnce() -> std::result::Result<&'a dyn AddOn, CpuReason>,
        gate: &'a Gate,
        source: Source<'a>,
    ) -> Option<std::result::Result<Candidate<'a, Encoder>, CpuReason>> {
        card(what, addon, gate, source, |onnx| {
            onnx_file(source.files, source.model, onnx)
        })
    }

    /// [`candidate`] with another way to find the file.
    fn card<'a>(
        what: &'a str,
        addon: impl FnOnce() -> std::result::Result<&'a dyn AddOn, CpuReason>,
        gate: &'a Gate,
        source: Source<'a>,
        file: impl FnOnce(&OnnxFile) -> std::result::Result<PathBuf, CpuReason>,
    ) -> Option<std::result::Result<Candidate<'a, Encoder>, CpuReason>> {
        let onnx = source.model.onnx.as_ref()?;
        let wanted = Wanted {
            what,
            need_mb: EMBEDDING_CARD_MEMORY_MB,
            file: || file(onnx),
        };
        crate::onnx::candidate::candidate(wanted, addon, gate, move |session| {
            check(session, source, ON_CARD)
        })
    }

    /// The slot of a model on the card, with one new load: `load` runs when
    /// the model gave the card up and the card was empty at least once since
    /// then. So every session on the lost device is gone, and one that came
    /// later has a new device.
    pub(super) fn with_a_way_back(
        slot: ModelSlot<Encoder>,
        gate: &'static Gate,
        (files, config_text): (HubFiles, String),
        load: impl FnOnce(&HubFiles, &str) -> Option<(Encoder, DeviceReport)> + Send + 'static,
    ) -> ModelSlot<Encoder> {
        let emptied = Arc::new(AtomicU64::new(u64::MAX));
        let since = emptied.clone();
        slot.losing(move || emptied.store(gate.lost(), Ordering::SeqCst))
            .returning(Return {
                may: Box::new(move || {
                    gate.emptied()
                        .is_some_and(|now| now > since.load(Ordering::SeqCst))
                }),
                load: Box::new(move || load(&files, &config_text)),
            })
    }

    /// The encoder on the card once more, proven like the first time, or
    /// nothing, with the reason in the log.
    pub(super) fn again<'a>(
        what: &'a str,
        addon: impl FnOnce() -> std::result::Result<&'a dyn AddOn, CpuReason>,
        gate: &'a Gate,
        source: Source<'a>,
    ) -> Option<(Encoder, DeviceReport)> {
        let loaded = match candidate(what, addon, gate, source)? {
            Ok(Candidate { report, build }) => build().map(|encoder| (encoder, report)),
            Err(reason) => Err(IndexError::Device(reason)),
        };
        loaded
            .inspect_err(|why| tracing::warn!("{what}: no new load on the graphics card: {why}"))
            .ok()
    }

    /// The place of a call among the others: what it holds when it goes
    /// first, or where each of its passes waits for those that do. On the card
    /// the contradiction check lets every call go first. On the CPU a call for
    /// documents holds the session as long as it has passes, so there only a
    /// search goes first.
    pub(super) fn turns(
        encoder: &Encoder,
        purpose: Purpose,
    ) -> (Option<First<'static>>, Option<&'static Turns>) {
        match (&encoder.loaded, purpose) {
            (Loaded::Onnx(_, true), _) => (Some(CARD_TURNS.first()), None),
            (Loaded::Onnx(_, false), Purpose::Search) => (Some(CPU_TURNS.first()), None),
            (Loaded::Onnx(_, false), Purpose::Documents) => (None, Some(&CPU_TURNS)),
            _ => (None, None),
        }
    }

    /// The encoder with this session, after it embedded the reference texts.
    fn check(
        session: Box<dyn TokenModel>,
        source: Source<'_>,
        way: Way,
    ) -> Result<Checked<Encoder>> {
        let encoder = Encoder {
            loaded: Loaded::Onnx(session, way.shares_card),
            tokenizer: load_tokenizer(source.files, source.config_text)?,
            device: Device::Cpu,
            pass_budget: way.pass_budget,
        };
        let mut difference = 0.0;
        for rows in (source.reference)() {
            let texts: Vec<String> = rows.iter().map(|row| row.text.clone()).collect();
            let vectors = embed_texts(&encoder, &texts, Purpose::Documents)?;
            difference = larger(largest_difference(&vectors, rows), difference);
        }
        Ok(Checked {
            model: encoder,
            difference,
            wrong: wrong_vectors(way.engine, difference, way.limit),
        })
    }

    /// One pass: the same ids and mask as candle gets, and the same vectors
    /// out of the model's output.
    pub(super) fn vectors(
        model: &dyn TokenModel,
        ids: &[u32],
        mask: &[u32],
        rows: usize,
        len: usize,
    ) -> std::result::Result<Vec<Vec<f32>>, String> {
        let wide = |list: &[u32]| -> Vec<i64> { list.iter().map(|&n| n.into()).collect() };
        let (shape, numbers) = model.run(&wide(ids), &wide(mask), None, rows, len)?;
        cls_vectors(&shape, &numbers, rows)
    }

    /// [`cls_pool`] and [`normalize_l2`] on plain numbers. Zeros and what is
    /// no number are an error, so that the model leaves the card and no such
    /// vector is stored.
    pub(super) fn cls_vectors(
        shape: &[usize],
        numbers: &[f32],
        rows: usize,
    ) -> std::result::Result<Vec<Vec<f32>>, String> {
        match shape {
            &[batch, len, hidden]
                if batch == rows && len * hidden > 0 && numbers.len() == batch * len * hidden =>
            {
                let normalized = |(row, tokens): (usize, &[f32])| {
                    let cls = &tokens[..hidden];
                    let norm = cls.iter().map(|x| x * x).sum::<f32>().sqrt();
                    if norm > 0.0 && norm.is_finite() {
                        Ok(cls.iter().map(|x| x / norm).collect())
                    } else {
                        Err(format!("row {row} of the output has no direction"))
                    }
                };
                numbers
                    .chunks_exact(len * hidden)
                    .enumerate()
                    .map(normalized)
                    .collect()
            }
            _ => Err(format!(
                "the output has the shape {shape:?} for {rows} rows"
            )),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use candle_core::{Device, Tensor};
    use hf_hub::HFClient;

    use super::{
        ATTENTION_BUDGET, HubFiles, MAX_INPUT_CHARS, MAX_INPUT_TOKENS, build_on_blocking,
        cached_path, cap_chars, check_files, check_model_type, cls_pool, embed_in_passes,
        ensure_files_with, hub_repo, load_encoder_with, load_files_with, plan_passes,
    };
    use crate::embed::models::{
        LocalModel, SnapshotChoice, choose_snapshot, lookup_local_model, older_snapshot_warning,
    };

    #[test]
    fn cls_pooling_takes_the_first_position_of_every_row() {
        let device = Device::Cpu;
        let sequence = Tensor::from_vec(
            vec![
                1.0f32, 2.0, 3.0, 4.0, 100.0, 100.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0,
            ],
            (2, 3, 2),
            &device,
        )
        .unwrap();
        let pooled = cls_pool(&sequence).unwrap().to_vec2::<f32>().unwrap();
        assert_eq!(pooled[0], vec![1.0, 2.0]);
        assert_eq!(pooled[1], vec![5.0, 6.0]);
    }

    /// A cache holding the wrong model's files would otherwise fail deep
    /// inside candle with a missing-tensor message; the refusal names both.
    #[test]
    fn a_config_whose_model_type_is_not_the_tables_is_refused() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        assert!(check_model_type(r#"{"model_type": "modernbert"}"#, granite).is_ok());
        let err = check_model_type(r#"{"model_type": "bert"}"#, granite)
            .unwrap_err()
            .to_string();
        assert!(err.contains("modernbert") && err.contains("bert"), "{err}");
        // bge's config.json declares "bert".
        let bge = lookup_local_model("bge-small-en-v1.5").unwrap();
        assert!(check_model_type(r#"{"model_type": "bert"}"#, bge).is_ok());
        // A config with no model_type at all is a refusal too, not a guess.
        assert!(check_model_type(r#"{}"#, granite).is_err());
    }

    /// Every pass stays within the budget, every row lands in exactly one
    /// pass, and a pass holds rows of close lengths (shortest first).
    #[test]
    fn a_batch_is_cut_into_passes_under_the_attention_budget() {
        let lengths = [512, 12, 300, 512, 40, 512, 512, 7, 512, 256, 128, 512];
        let passes = plan_passes(&lengths, ATTENTION_BUDGET);
        let mut seen: Vec<usize> = passes.iter().flatten().copied().collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..lengths.len()).collect::<Vec<_>>());
        for pass in &passes {
            let longest = pass.iter().map(|&i| lengths[i]).max().unwrap();
            assert!(
                pass.len() * longest * longest <= ATTENTION_BUDGET,
                "{pass:?} holds {} rows of up to {longest} tokens",
                pass.len()
            );
        }
        // Shortest first: no pass starts below where the one before ended.
        for pair in passes.windows(2) {
            let end = pair[0].iter().map(|&i| lengths[i]).max().unwrap();
            let start = pair[1].iter().map(|&i| lengths[i]).min().unwrap();
            assert!(end <= start, "{passes:?}");
        }
        // Six full-length rows at two per pass: the short ones share passes,
        // the long ones need three.
        assert!(passes.len() >= 3, "{passes:?}");
    }

    /// A budget below one full-length row still embeds it, in a pass of its
    /// own, rather than looping or dropping it.
    #[test]
    fn a_row_over_the_budget_gets_a_pass_of_its_own() {
        let full = MAX_INPUT_TOKENS;
        let passes = plan_passes(&[full, full, 3], full * full - 1);
        assert_eq!(passes, vec![vec![2], vec![0], vec![1]]);
        assert_eq!(plan_passes(&[full], ATTENTION_BUDGET), vec![vec![0]]);
        assert!(plan_passes(&[], ATTENTION_BUDGET).is_empty());
    }

    /// The vectors come back in the order of the inputs, whatever order the
    /// passes ran the rows in, and each pass is padded to its own longest row.
    #[test]
    fn vectors_come_back_in_the_order_of_the_inputs() {
        let lengths = [512, 5, 300, 512, 512, 512, 512, 20];
        let mut calls = Vec::new();
        let out = embed_in_passes(&lengths, ATTENTION_BUDGET, |rows, len| {
            assert_eq!(len, rows.iter().map(|&i| lengths[i]).max().unwrap());
            calls.push(rows.to_vec());
            Ok(rows.iter().map(|&i| vec![i as f32, len as f32]).collect())
        })
        .unwrap();
        assert!(calls.len() > 1, "the batch was split: {calls:?}");
        assert_eq!(out.len(), lengths.len());
        for (i, v) in out.iter().enumerate() {
            assert_eq!(v[0], i as f32, "row {i} is in its own place");
        }
    }

    /// A pass answering the wrong number of vectors is an error, not a
    /// silently shifted batch.
    #[test]
    fn a_pass_with_a_wrong_vector_count_fails_the_batch() {
        let err = embed_in_passes(&[10, 20], ATTENTION_BUDGET, |_, _| Ok(vec![vec![0.0]]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("1 vectors for 2 inputs"), "{err}");
    }

    #[test]
    fn cap_chars_bounds_input_on_a_char_boundary() {
        // Short input passes through untouched.
        assert_eq!(cap_chars("hello", MAX_INPUT_CHARS), "hello");
        // A long input is cut to the character count, not the byte count, and
        // never inside a multi-byte character.
        let text = "aé漢".repeat(10);
        let capped = cap_chars(&text, 5);
        assert_eq!(capped.chars().count(), 5);
        assert_eq!(capped, "aé漢aé");
        // The cap is generous enough that no chunk-sized text is ever cut.
        let chunk = "word ".repeat(crate::embed::DEFAULT_MAX_TOKENS);
        assert_eq!(cap_chars(&chunk, MAX_INPUT_CHARS), chunk.as_str());
    }

    /// An hf-hub client on `cache`, whose every network call goes to
    /// `endpoint`: a listener the test controls, so a request is seen rather
    /// than answered by the real Hub.
    pub(crate) fn test_client(cache: &Path, endpoint: &str) -> HFClient {
        HFClient::builder()
            .cache_dir(cache.to_path_buf())
            .endpoint(endpoint)
            .build()
            .unwrap()
    }

    /// The cache an earlier release left behind: the model's files under
    /// `snapshots/<commit>/` and `refs/main` naming that commit, which is
    /// what a download of the default branch writes.
    fn cache_from_main(cache: &Path, model: &LocalModel, commit: &str) {
        let dir = cache.join(model.cache_dir_name());
        let snap = dir.join("snapshots").join(commit);
        std::fs::create_dir_all(&snap).unwrap();
        for file in model.files {
            std::fs::write(snap.join(file), b"x").unwrap();
        }
        std::fs::create_dir_all(dir.join("refs")).unwrap();
        std::fs::write(dir.join("refs").join("main"), commit).unwrap();
    }

    /// What a pinned download writes: the files under `snapshots/<commit>/`
    /// and no `refs/` at all, because hf-hub records no ref for a commit.
    fn cache_at_pin(cache: &Path, model: &LocalModel) {
        let snap = cache
            .join(model.cache_dir_name())
            .join("snapshots")
            .join(model.revision);
        std::fs::create_dir_all(&snap).unwrap();
        for file in model.files {
            std::fs::write(snap.join(file), b"x").unwrap();
        }
    }

    /// The second start after a fresh pinned download finds every file in
    /// the cache. The lookup has to name the commit: without `refs/main` a
    /// lookup of the default branch would miss and dial out.
    #[tokio::test]
    async fn a_pinned_download_without_refs_is_found_in_the_cache() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        cache_at_pin(tmp.path(), granite);
        assert!(
            !tmp.path()
                .join(granite.cache_dir_name())
                .join("refs")
                .exists()
        );
        let client = test_client(tmp.path(), "http://127.0.0.1:9");

        for file in granite.files {
            let path = cached_path(&client, granite, file)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{file} is not found in a refs-less cache"));
            assert!(path.to_string_lossy().contains(granite.revision));
        }
    }

    /// An install that downloaded from main when main was the pinned commit
    /// keeps working with no network call at all: the air-gapped and
    /// prefetched-image paths depend on it.
    #[tokio::test]
    async fn a_cached_snapshot_at_the_pinned_commit_resolves_without_the_network() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        cache_from_main(tmp.path(), granite, granite.revision);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = test_client(
            tmp.path(),
            &format!("http://{}", listener.local_addr().unwrap()),
        );

        let files = tokio::time::timeout(
            Duration::from_secs(20),
            ensure_files_with(&client, tmp.path(), granite, true),
        )
        .await
        .expect("a warm cache must not wait on the network")
        .unwrap();

        for file in granite.files {
            let path = files.get(file).unwrap();
            assert!(
                path.to_string_lossy().contains(granite.revision),
                "{file} resolved to {}",
                path.display()
            );
        }
        match listener.accept() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("the warm cache dialled out: {other:?}"),
        }
    }

    /// A cache at another commit is not the pinned model, even though
    /// `refs/main` names it.
    #[tokio::test]
    async fn a_snapshot_at_another_commit_is_not_the_pinned_model() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let other = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, other);
        let client = test_client(tmp.path(), "http://127.0.0.1:9");

        assert!(
            cached_path(&client, granite, "model.safetensors")
                .await
                .unwrap()
                .is_none()
        );
        // Nothing of the other commit was touched by the lookup.
        assert!(
            tmp.path()
                .join(granite.cache_dir_name())
                .join("snapshots")
                .join(other)
                .join("model.safetensors")
                .is_file()
        );
    }

    /// A download asks the Hub for the pinned commit, not for main.
    #[tokio::test]
    async fn the_download_asks_for_the_pinned_commit() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
            }
            let first = String::from_utf8_lossy(&request)
                .lines()
                .next()
                .unwrap_or_default()
                .to_string();
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let _ = tx.send(first);
        });
        let client = test_client(tmp.path(), &endpoint);

        let result = tokio::time::timeout(
            Duration::from_secs(20),
            ensure_files_with(&client, tmp.path(), granite, true),
        )
        .await
        .expect("the stub answers at once");
        assert!(result.is_err(), "the stub has no files to give");

        let request_line = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let wanted = format!("/{}/resolve/{}/config.json", granite.repo, granite.revision);
        assert!(
            request_line.contains(&wanted),
            "expected a request for {wanted}, got {request_line}"
        );
    }

    /// A listener that answers every request with a 404 and reports the
    /// request line of the first one: the Hub has nothing to give, and the
    /// test sees what was asked for.
    fn stub_hub() -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n) = stream.read(&mut buf) else { break };
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                }
                let first = String::from_utf8_lossy(&request)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = tx.send(first);
            }
        });
        (endpoint, rx)
    }

    /// A cache holding only an older snapshot, with `refs/main` naming it (a
    /// pre-seeded copy from before the pin), starts on that snapshot with no
    /// network call, and the start says so.
    #[tokio::test]
    async fn an_older_cached_snapshot_loads_without_the_network_and_is_reported() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = test_client(
            tmp.path(),
            &format!("http://{}", listener.local_addr().unwrap()),
        );

        let files = tokio::time::timeout(
            Duration::from_secs(20),
            load_files_with(&client, tmp.path(), granite),
        )
        .await
        .expect("an older cached snapshot must not wait on the network")
        .unwrap()
        .0;
        for file in granite.files {
            let path = files.get(file).unwrap();
            assert!(
                path.to_string_lossy().contains(older),
                "{file} resolved to {}",
                path.display()
            );
        }
        match listener.accept() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("the older snapshot dialled out: {other:?}"),
        }

        let choice = choose_snapshot(tmp.path(), granite);
        assert_eq!(
            choice,
            SnapshotChoice::Older {
                commit: older.to_string(),
                pinned_differs: false
            }
        );
        let warning = older_snapshot_warning(granite, &choice).unwrap();
        assert!(warning.contains(granite.id), "{warning}");
        assert!(warning.contains(older), "{warning}");
        assert!(warning.contains(granite.revision), "{warning}");
        assert!(
            warning.contains("run `crystalline model download` to update"),
            "{warning}"
        );
    }

    /// An older snapshot missing a file the loader needs is not used: the
    /// start falls through to downloading the pinned commit.
    #[tokio::test]
    async fn an_incomplete_older_snapshot_falls_through_to_the_pinned_download() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        let weights = tmp
            .path()
            .join(granite.cache_dir_name())
            .join("snapshots")
            .join(older)
            .join("model.safetensors");
        std::fs::remove_file(&weights).unwrap();
        assert_eq!(
            choose_snapshot(tmp.path(), granite),
            SnapshotChoice::Missing
        );
        let (endpoint, rx) = stub_hub();
        let client = test_client(tmp.path(), &endpoint);

        let result = tokio::time::timeout(
            Duration::from_secs(20),
            load_files_with(&client, tmp.path(), granite),
        )
        .await
        .expect("the stub answers at once");
        assert!(result.is_err(), "the stub has no files to give");
        let request_line = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let wanted = format!("/{}/resolve/{}/config.json", granite.repo, granite.revision);
        assert!(
            request_line.contains(&wanted),
            "expected a request for {wanted}, got {request_line}"
        );
    }

    /// With both the pinned commit and an older one cached, and the weights
    /// and tokenizer alike, the pinned commit wins.
    #[tokio::test]
    async fn the_pinned_snapshot_wins_over_an_older_one_with_the_same_content() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        cache_at_pin(tmp.path(), granite);
        let client = test_client(tmp.path(), "http://127.0.0.1:9");

        assert_eq!(
            choose_snapshot(tmp.path(), granite),
            SnapshotChoice::Pinned {
                others: vec![older.to_string()]
            }
        );
        let (files, _) = load_files_with(&client, tmp.path(), granite).await.unwrap();
        for file in granite.files {
            assert!(
                files
                    .get(file)
                    .unwrap()
                    .to_string_lossy()
                    .contains(granite.revision),
                "{file}"
            );
        }
    }

    /// A pinned commit whose weights differ from the older snapshot the
    /// index was built with is not switched to: the start stays on the
    /// older one and says why.
    #[tokio::test]
    async fn a_pinned_snapshot_with_other_weights_leaves_the_start_on_the_older_one() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        cache_at_pin(tmp.path(), granite);
        std::fs::write(
            tmp.path()
                .join(granite.cache_dir_name())
                .join("snapshots")
                .join(granite.revision)
                .join("model.safetensors"),
            b"other weights",
        )
        .unwrap();
        let client = test_client(tmp.path(), "http://127.0.0.1:9");

        let choice = choose_snapshot(tmp.path(), granite);
        assert_eq!(
            choice,
            SnapshotChoice::Older {
                commit: older.to_string(),
                pinned_differs: true
            }
        );
        let warning = older_snapshot_warning(granite, &choice).unwrap();
        assert!(warning.contains("re-embedded"), "{warning}");
        let (files, _) = load_files_with(&client, tmp.path(), granite).await.unwrap();
        assert!(
            files
                .get("model.safetensors")
                .unwrap()
                .to_string_lossy()
                .contains(older)
        );
    }

    /// The daemon's background fetch of the pinned commit failing (offline,
    /// or a mirror without that commit) leaves the older snapshot exactly as
    /// it was, and the next start chooses it again.
    #[tokio::test]
    async fn a_failed_background_fetch_keeps_the_older_snapshot() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        let (endpoint, rx) = stub_hub();
        let client = test_client(tmp.path(), &endpoint);

        let result = tokio::time::timeout(
            Duration::from_secs(20),
            ensure_files_with(&client, tmp.path(), granite, false),
        )
        .await
        .expect("the stub answers at once");
        assert!(result.is_err());
        // The fetch asked for the pinned commit, not for main.
        let request_line = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(request_line.contains(granite.revision), "{request_line}");
        for file in granite.files {
            assert!(
                tmp.path()
                    .join(granite.cache_dir_name())
                    .join("snapshots")
                    .join(older)
                    .join(file)
                    .is_file(),
                "{file}"
            );
        }
        assert_eq!(
            choose_snapshot(tmp.path(), granite),
            SnapshotChoice::Older {
                commit: older.to_string(),
                pinned_differs: false
            }
        );
    }

    /// The whole blocking build of files that are not a model fails with the
    /// config's own reason.
    #[tokio::test]
    async fn a_build_of_files_that_are_not_a_model_fails_on_the_config() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        let files = HubFiles::from_snapshot(tmp.path(), &hub_repo(granite), older);
        let err = build_on_blocking(files, granite, None)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("parsing config.json"), "{err}");
    }

    /// Files that are not a model fail before any device is opened, with the
    /// config's own reason: the build never reaches the GPU.
    #[tokio::test]
    async fn files_that_are_not_a_model_fail_before_a_device_is_opened() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        let files = HubFiles::from_snapshot(tmp.path(), &hub_repo(granite), older);
        let err = check_files(&files, granite).unwrap_err().to_string();
        assert!(err.contains("parsing config.json"), "{err}");
    }

    /// An older snapshot that fails to build (here: files that are not a
    /// model at all) is left exactly as it is: the start falls through to the
    /// pinned download, which the stub refuses, and nothing in the cache is
    /// removed. An air-gapped pre-seed survives a bad start.
    #[tokio::test]
    async fn a_failed_build_of_an_older_snapshot_removes_nothing() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        let (endpoint, rx) = stub_hub();
        let client = test_client(tmp.path(), &endpoint);

        let result = tokio::time::timeout(
            Duration::from_secs(20),
            load_encoder_with(&client, tmp.path(), granite),
        )
        .await
        .expect("the stub answers at once");
        assert!(result.is_err());
        let request_line = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(request_line.contains(granite.revision), "{request_line}");
        let repo = tmp.path().join(granite.cache_dir_name());
        for file in granite.files {
            assert!(
                repo.join("snapshots").join(older).join(file).is_file(),
                "{file} of the older snapshot survives"
            );
        }
        assert!(repo.join("refs").join("main").is_file());
    }

    /// With the pinned commit cached under other weights, a failed build of
    /// the older snapshot fails the start: loading the pinned weights would
    /// leave the index embedded with others. Nothing is removed and nothing
    /// dials out.
    #[tokio::test]
    async fn a_failed_older_build_beside_other_pinned_weights_fails_and_keeps_both() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        cache_at_pin(tmp.path(), granite);
        let snaps = tmp.path().join(granite.cache_dir_name()).join("snapshots");
        std::fs::write(
            snaps.join(granite.revision).join("model.safetensors"),
            b"other weights",
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = test_client(
            tmp.path(),
            &format!("http://{}", listener.local_addr().unwrap()),
        );

        let err = load_encoder_with(&client, tmp.path(), granite)
            .await
            .err()
            .expect("the start fails")
            .to_string();
        assert!(err.contains(older), "{err}");
        assert!(err.contains("not used in its place"), "{err}");
        for file in granite.files {
            assert!(snaps.join(older).join(file).is_file(), "{file}");
            assert!(snaps.join(granite.revision).join(file).is_file(), "{file}");
        }
        match listener.accept() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("the failed start dialled out: {other:?}"),
        }
    }

    /// A listener that serves every file of `revision` as the single byte
    /// `x`, the way the Hub answers a download (HEAD with the etag and the
    /// commit, then GET with the bytes), and counts the GETs. What it serves
    /// is not a model, so every build of it fails.
    fn serving_hub(revision: &'static str) -> (String, Arc<AtomicU64>) {
        serving_hub_with(revision, |_| b"x".to_vec())
    }

    /// [`serving_hub`] with the content of each file by its name.
    pub(crate) fn serving_hub_with(
        revision: &'static str,
        content: impl Fn(&str) -> Vec<u8> + Send + 'static,
    ) -> (String, Arc<AtomicU64>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let gets = Arc::new(AtomicU64::new(0));
        let counter = gets.clone();
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n) = stream.read(&mut buf) else { break };
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                }
                let line = String::from_utf8_lossy(&request)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let path = line.split_whitespace().nth(1).unwrap_or_default();
                let file = path.rsplit('/').next().unwrap_or_default();
                let etag = {
                    use sha2::{Digest, Sha256};
                    crate::hex_lower(&Sha256::digest(file.as_bytes()))
                };
                let body = content(file);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nETag: \"{etag}\"\r\nX-Repo-Commit: {revision}\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                if line.starts_with("GET") {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(&body);
                }
            }
        });
        (endpoint, gets)
    }

    /// Both builds fail: the older snapshot (not a model), then the pinned
    /// download (not a model either). The self-heal removes and fetches the
    /// pinned snapshot once more, and the older snapshot, its ref and every
    /// file of it survive: the self-heal only ever removes the snapshot it
    /// failed to build.
    #[tokio::test]
    async fn a_double_build_failure_removes_only_the_pinned_snapshot() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let older = "1111111111111111111111111111111111111111";
        cache_from_main(tmp.path(), granite, older);
        let (endpoint, gets) = serving_hub(granite.revision);
        let client = test_client(tmp.path(), &endpoint);

        let result = tokio::time::timeout(
            Duration::from_secs(60),
            load_encoder_with(&client, tmp.path(), granite),
        )
        .await
        .expect("the stub answers at once");
        assert!(result.is_err(), "neither snapshot is a model");
        // On unix the failed snapshot's files are links, so the self-heal
        // removes the blobs only it used and the refetch downloads them all
        // again. On Windows hf-hub copies instead of linking, the blobs
        // cannot be told apart from the older snapshot's, they stay, and the
        // refetch reuses them (a HEAD, no GET). In a folder the user provides
        // no blob is removed either.
        let expected_gets =
            if cfg!(unix) && !crystalline_core::config::models_dir_is_user_provided() {
                2 * granite.files.len() as u64
            } else {
                granite.files.len() as u64
            };
        assert_eq!(
            gets.load(Ordering::SeqCst),
            expected_gets,
            "the pinned files were fetched and, after the self-heal, fetched again where they could be removed"
        );
        let repo = tmp.path().join(granite.cache_dir_name());
        for file in granite.files {
            assert!(
                repo.join("snapshots").join(older).join(file).is_file(),
                "{file} of the older snapshot survives"
            );
        }
        assert_eq!(
            std::fs::read_to_string(repo.join("refs").join("main")).unwrap(),
            older
        );
    }

    /// The plain self-heal case: no older snapshot, the pinned download does
    /// not build, the whole repository directory is cleared and every file
    /// is downloaded again, on every platform. Not in a folder the user
    /// provides, where the blobs stay.
    #[tokio::test]
    async fn a_failed_pinned_build_alone_in_the_cache_is_downloaded_again_in_full() {
        let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let (endpoint, gets) = serving_hub(granite.revision);
        let client = test_client(tmp.path(), &endpoint);

        let result = tokio::time::timeout(
            Duration::from_secs(60),
            load_encoder_with(&client, tmp.path(), granite),
        )
        .await
        .expect("the stub answers at once");
        assert!(result.is_err(), "what the stub serves is not a model");
        let times = if crystalline_core::config::models_dir_is_user_provided() {
            1
        } else {
            2
        };
        assert_eq!(
            gets.load(Ordering::SeqCst),
            times * granite.files.len() as u64,
            "the cleared cache fetched every file a second time"
        );
    }

    /// The model through the GPU add-on, with a test's own add-on.
    mod onnx_add_on {
        use std::cell::Cell;
        use std::path::Path;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{Arc, LazyLock};

        use candle_core::{DType, Device, Tensor};
        use candle_nn::VarBuilder;

        use super::super::onnx::{
            CARD_ATTENTION_BUDGET, CPU_ATTENTION_BUDGET, Source, again, candidate, cls_vectors,
            load, with_a_way_back,
        };
        use super::super::{
            ATTENTION_BUDGET, Encoder, Heal, Loaded, LocalProvider, MAX_INPUT_TOKENS, ModernBert,
            Purpose, build_encoder, cls_pool, embed_texts, hub_repo, normalize_l2, parse_config,
            plan_passes,
        };
        use super::{serving_hub, serving_hub_with, test_client};
        use crate::device::{
            Candidate, CpuReason, DeveloperModeWhy, DeviceReport, Engine, ModelSlot,
            failed_at_runtime, load_on_best,
        };
        use crate::embed::models::{LOCAL_MODELS, LocalModel, OnnxFile, lookup_local_model};
        use crate::error::{IndexError, Result};
        use crate::hub::HubFiles;
        use crate::onnx::gpu::tests::{FakeAddOn, Recorder, Took, is_free};
        use crate::onnx::gpu::{AddOn, Gate};
        use crate::onnx::guard::DeveloperMode;
        use crate::onnx::parity::Row;

        /// Whitespace between words, one id for each of three words.
        const TOKENIZER: &str = r#"{"version": "1.0", "truncation": null, "padding": null,
            "added_tokens": [], "normalizer": null, "pre_tokenizer": {"type": "WhitespaceSplit"},
            "post_processor": null, "decoder": null, "model": {"type": "WordLevel",
            "vocab": {"[PAD]": 0, "[UNK]": 1, "one": 2, "two": 3, "three": 4},
            "unk_token": "[UNK]"}}"#;
        const CONFIG: &str = r#"{"model_type": "modernbert", "pad_token_id": 0, "vocab_size": 5,
            "hidden_size": 8, "num_hidden_layers": 1, "num_attention_heads": 2,
            "intermediate_size": 16, "max_position_embeddings": 512, "layer_norm_eps": 1e-5,
            "global_attn_every_n_layers": 3, "global_rope_theta": 160000.0,
            "local_attention": 128, "local_rope_theta": 10000.0, "hidden_activation": "silu"}"#;

        /// A granite whose file for ONNX Runtime is the letter x.
        fn small_granite() -> &'static LocalModel {
            static GRANITE: LazyLock<LocalModel> = LazyLock::new(|| LocalModel {
                onnx: Some(OnnxFile {
                    path: "onnx/model.onnx",
                    sha256: "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881",
                    download_mb: 1,
                }),
                ..*lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap()
            });
            &GRANITE
        }

        /// The model's files in a cache at `root`, and `onnx` as the content
        /// of the file for ONNX Runtime.
        fn files(root: &Path, onnx: Option<&str>) -> HubFiles {
            let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
            let files = HubFiles::from_snapshot(root, &hub_repo(granite), granite.revision);
            let dir = files.snapshot_dir().unwrap();
            std::fs::create_dir_all(dir.join("onnx")).unwrap();
            std::fs::write(dir.join("tokenizer.json"), TOKENIZER).unwrap();
            std::fs::write(dir.join("tokenizer_config.json"), "{}").unwrap();
            if let Some(content) = onnx {
                std::fs::write(dir.join("onnx").join("model.onnx"), content).unwrap();
            }
            files
        }

        /// Weights for [`CONFIG`], random ones, so that candle can load these
        /// files too.
        fn write_weights(files: &HubFiles) {
            let weights = candle_nn::VarMap::new();
            let vb = VarBuilder::from_varmap(&weights, DType::F32, &Device::Cpu);
            ModernBert::load(vb, &parse_config(CONFIG).unwrap()).unwrap();
            weights.save(files.weights().unwrap()).unwrap();
        }

        /// The model of these files with candle on the CPU.
        fn on_candle(files: &HubFiles) -> Result<Encoder> {
            build_encoder(files, CONFIG, small_granite(), &Device::Cpu)
        }

        /// Two calls and what the stand-in gives for them: the id of the
        /// first word and a one, made one long.
        static REFERENCE: LazyLock<[Vec<Row>; 2]> = LazyLock::new(|| {
            let row = |text: &str, id: f32| Row {
                text: text.to_string(),
                vector: [id, 1.0].map(|x| x / id.hypot(1.0)).to_vec(),
            };
            [
                vec![row("one two three", 2.0), row("two", 3.0)],
                vec![row("three one", 4.0)],
            ]
        });

        fn source(files: &HubFiles) -> Source<'_> {
            Source {
                files,
                config_text: CONFIG,
                model: small_granite(),
                reference: &|| &*REFERENCE,
            }
        }

        type Found<'a> = Option<std::result::Result<Candidate<'a, Encoder>, CpuReason>>;

        fn found<'a>(
            what: &'a str,
            addon: &'a FakeAddOn,
            gate: &'a Gate,
            files: &'a HubFiles,
        ) -> Found<'a> {
            candidate(what, || Ok(addon as &dyn AddOn), gate, source(files))
        }

        /// The whole load as the process does it, with candle on the CPU as
        /// the only other way.
        fn loaded(
            what: &str,
            addon: &FakeAddOn,
            gate: &Gate,
            files: &HubFiles,
        ) -> (Encoder, DeviceReport) {
            let addon = || Ok(addon as &dyn AddOn);
            load(what, addon, gate, source(files), None, || on_candle(files)).unwrap()
        }

        /// The reason there is no way to the card.
        fn refused(found: Found<'_>) -> CpuReason {
            found.unwrap().err().unwrap()
        }

        #[test]
        fn the_card_budget_plans_sixteen_long_rows_in_one_pass() {
            let long = [MAX_INPUT_TOKENS; 17];
            assert_eq!(plan_passes(&long[..16], CARD_ATTENTION_BUDGET).len(), 1);
            assert_eq!(plan_passes(&long, CARD_ATTENTION_BUDGET).len(), 2);
        }

        #[test]
        fn a_long_row_is_a_pass_of_its_own_with_onnx_runtime_on_the_cpu() {
            let long = [MAX_INPUT_TOKENS; 16];
            assert_eq!(plan_passes(&long, CPU_ATTENTION_BUDGET).len(), 16);
        }

        #[test]
        fn the_budget_of_candle_is_unchanged() {
            assert_eq!(ATTENTION_BUDGET, 2 * 512 * 512);
            let long = [MAX_INPUT_TOKENS; 16];
            assert_eq!(plan_passes(&long, ATTENTION_BUDGET).len(), 8);
        }

        #[test]
        fn an_onnx_encoder_takes_the_same_token_ids_as_candle() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            let found = found("onnx test ids", &addon, &gate, &files);
            let (encoder, report) = load_on_best(
                "onnx test ids",
                vec![found.unwrap()],
                || panic!("the card works"),
                |_: &Encoder, _| Ok(()),
            )
            .unwrap();
            assert_eq!(report, DeviceReport::webgpu("Big Card"));
            let onnx = files
                .snapshot_dir()
                .unwrap()
                .join("onnx")
                .join("model.onnx");
            assert_eq!(*addon.sessions.borrow(), [(7, onnx)]);

            // Without the runs of the check.
            assert_eq!(addon.model.runs.lock().unwrap().drain(..).count(), 2);
            let texts = ["one two three", "two", "three one"].map(String::from);
            let vectors = embed_texts(&encoder, &texts, Purpose::Documents).unwrap();
            // One pass, shortest row first and padded on the right: what
            // candle gets as `u32`.
            assert_eq!(
                *addon.model.runs.lock().unwrap(),
                [(
                    vec![3, 0, 0, 4, 2, 0, 2, 3, 4],
                    vec![1, 0, 0, 1, 1, 0, 1, 1, 1],
                    3,
                    3
                )]
            );
            // The stand-in's first position is the id and a one, so every
            // vector shows the first word of its own row.
            for (vector, id) in vectors.iter().zip([2.0f32, 3.0, 4.0]) {
                assert_eq!(vector.len(), 2);
                assert!((vector[0] / vector[1] - id).abs() < 1e-5, "{vectors:?}");
            }
        }

        #[test]
        fn cls_and_norm_on_plain_floats_equal_the_tensor_path() {
            let (rows, len, hidden) = (3usize, 4usize, 384usize);
            let numbers: Vec<f32> = (0..rows * len * hidden)
                .map(|i| ((i * 7919 % 2003) as f32 - 1001.0) / 317.0)
                .collect();
            let tensor =
                Tensor::from_vec(numbers.clone(), (rows, len, hidden), &Device::Cpu).unwrap();
            let expected = normalize_l2(&cls_pool(&tensor).unwrap())
                .unwrap()
                .to_vec2::<f32>()
                .unwrap();
            let plain = cls_vectors(&[rows, len, hidden], &numbers, rows).unwrap();
            assert_eq!(plain.len(), rows);
            for (a, b) in plain.iter().flatten().zip(expected.iter().flatten()) {
                assert!((a - b).abs() <= 1e-7, "{a} and {b}");
            }
            // Another shape than three lengths for these rows is an error.
            for shape in [
                vec![rows, hidden],
                vec![rows + 1, len, hidden],
                vec![rows, 0, hidden],
            ] {
                assert!(cls_vectors(&shape, &numbers, rows).is_err(), "{shape:?}");
            }
        }

        #[test]
        fn a_missing_onnx_file_is_a_reason_and_no_download() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), None);
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            let reason = refused(found("onnx test missing", &addon, &gate, &files));
            assert_eq!(
                reason.to_string(),
                "fallback: the model file for the add-on is missing, run crystalline gpu install"
            );
            assert!(addon.sessions.borrow().is_empty());
            let folder = files.snapshot_dir().unwrap().join("onnx");
            assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);
        }

        #[test]
        fn a_wrong_onnx_digest_is_a_reason() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("y"));
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            let read = || crate::embed::models::DIGESTS_READ.get();
            let before = read();
            let reason = refused(found("onnx test digest", &addon, &gate, &files));
            assert_eq!(read() - before, 1, "the large file is read once");
            // The advice is another one for a model folder of the user's own.
            let own_folder = crystalline_core::config::models_dir_is_user_provided();
            let advice = crate::addon_facts::wrong_content_advice(own_folder);
            let says = format!("wrong content, {advice}");
            assert!(matches!(reason, CpuReason::Fallback(why) if why.contains(&says)));
            assert!(addon.sessions.borrow().is_empty());
        }

        /// Another install would bring no file for it, so the reason names
        /// none.
        #[test]
        fn a_model_older_than_the_file_is_told_from_a_missing_file() {
            let tmp = tempfile::tempdir().unwrap();
            let granite = lookup_local_model("granite-embedding-97m-multilingual-r2").unwrap();
            let older = "1111111111111111111111111111111111111111";
            super::cache_from_main(tmp.path(), granite, older);
            super::cache_at_pin(tmp.path(), granite);
            let pinned = HubFiles::from_snapshot(tmp.path(), &hub_repo(granite), granite.revision);
            std::fs::write(pinned.weights().unwrap(), "other weights").unwrap();
            let files = HubFiles::from_snapshot(tmp.path(), &hub_repo(granite), older);
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            assert_eq!(
                refused(found("onnx test older", &addon, &gate, &files)).to_string(),
                "fallback: the index uses an older version of the model, and the add-on has no \
                 file for it"
            );
        }

        /// A file with the wrong content shows whether it was read: then the
        /// reason would be the file.
        #[test]
        fn a_closed_gate_is_the_reason_before_the_file_is_read() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("y"));
            let bad_ends = FakeAddOn::default();
            bad_ends.a_run_ends_badly();
            bad_ends.a_run_ends_badly();
            let no_device = FakeAddOn {
                devices: Vec::new(),
                ..FakeAddOn::default()
            };
            for addon in [bad_ends, no_device] {
                let gate = Gate::new();
                for time in ["first", "remembered"] {
                    // Nor are the reference texts, which most machines never
                    // need.
                    let source = Source {
                        reference: &|| panic!("no session, no check"),
                        ..source(&files)
                    };
                    let ready = || Ok(&addon as &dyn AddOn);
                    let reason = refused(candidate("onnx test closed", ready, &gate, source));
                    assert!(
                        !matches!(reason, CpuReason::Fallback(_)),
                        "{time}: {reason}"
                    );
                }
            }
        }

        /// Reading the file takes a while, so the last question before the
        /// session is asked after it.
        #[test]
        fn developer_mode_switched_on_while_the_file_is_read_closes_the_gate() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            addon.next_developer_mode.set(Some(DeveloperMode::On));
            for _ in 0..2 {
                assert_eq!(
                    refused(found("onnx test switched on", &addon, &gate, &files)),
                    CpuReason::DeveloperMode(DeveloperModeWhy::On)
                );
                // It stays closed when the mode is off again.
                addon.developer_mode.set(DeveloperMode::Off);
            }
            assert!(addon.sessions.borrow().is_empty());
        }

        #[test]
        fn a_panic_on_the_way_to_the_card_is_a_reason_and_the_model_loads_on_the_cpu() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            write_weights(&files);
            for question in ["state folder", "developer mode", "devices", "opens"] {
                let addon = FakeAddOn {
                    panics_at: Some(question),
                    ..FakeAddOn::default()
                };
                let gate = Gate::new();
                let what = &format!("onnx test panic {question}");
                let (_, report) = loaded(what, &addon, &gate, &files);
                assert_eq!(
                    report.to_string(),
                    format!(
                        "cpu (fallback: looking for the graphics card panicked: \
                         no answer to {question}; \
                         fallback: onnx runtime failed: no cpu in this test)"
                    )
                );
                assert!(is_free(&gate));
            }
            // The same for the add-on itself.
            let nobody = || panic!("no add-on");
            let gate = Gate::new();
            let found = candidate("onnx test panic", nobody, &gate, source(&files));
            assert_eq!(
                refused(found),
                CpuReason::Fallback(
                    "looking for the graphics card panicked: no add-on".to_string()
                )
            );
        }

        /// The device of the plug-in is one for all sessions, and it opens a
        /// new one only when none of them is left.
        #[test]
        fn the_embedding_model_returns_once_after_the_lost_card_was_empty() {
            #[derive(PartialEq)]
            enum Order {
                OtherFirst,
                OtherLast,
                /// Nobody asks it any more, and it goes without an error.
                OtherIdle,
                /// It went before, so the embedding model is the last one.
                Alone,
            }
            for (what, other, order) in [
                ("onnx test lost 1", "onnx test took it 1", Order::OtherFirst),
                ("onnx test lost 2", "onnx test took it 2", Order::OtherLast),
                ("onnx test lost 3", "onnx test took it 3", Order::OtherIdle),
                ("onnx test lost 4", "onnx test took it 4", Order::Alone),
            ] {
                let gate: &'static Gate = Box::leak(Box::new(Gate::new()));
                let tmp = tempfile::tempdir().unwrap();
                let files = files(tmp.path(), Some("x"));
                write_weights(&files);
                let addon = FakeAddOn::default();
                addon.a_run_ends_badly();
                let state = addon.state.path().to_path_buf();
                let bad_ends = move || {
                    let note = crystalline_core::addon::read_marker(&state).unwrap();
                    note.bad_ends
                };
                let lost = addon.model.broken.clone();
                let (encoder, report) = loaded(what, &addon, gate, &files);
                let session = crate::onnx::gpu::tests::load(other, gate, &addon, 0.0).unwrap();
                let third = crate::onnx::gpu::tests::load("onnx test third", gate, &addon, 0.0);
                let mut third = Some(third.unwrap());
                let check = std::cell::RefCell::new(Some(ModelSlot::new(
                    other,
                    Some(session),
                    report.clone(),
                    IndexError::Nli,
                    || Ok(None),
                )));
                let scores = || {
                    check
                        .borrow()
                        .as_ref()
                        .unwrap()
                        .run(|session| match session {
                            None => Ok(()),
                            Some(session) => match session.run(&[3], &[1], None, 1, 1) {
                                Ok((_, numbers)) if numbers[0].is_finite() => Ok(()),
                                _ => Err(IndexError::Nli("device lost".to_string())),
                            },
                        })
                };

                let loads = Arc::new(AtomicU64::new(0));
                let (go, wait) = std::sync::mpsc::channel();
                let (count, new_device) = (loads.clone(), lost.clone());
                let source_files = (files.clone(), CONFIG.to_string());
                let load = move |files: &HubFiles, _: &str| {
                    count.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(addon.holding.load(Ordering::SeqCst), 0);
                    new_device.store(false, Ordering::SeqCst);
                    wait.recv().unwrap();
                    again(what, || Ok(&addon as &dyn AddOn), gate, source(files))
                };
                let slot = ModelSlot::new(
                    what,
                    encoder,
                    report.clone(),
                    IndexError::Embedding,
                    move || on_candle(&files),
                );
                let slot = with_a_way_back(slot, gate, source_files, load);
                let texts = ["one two".to_string()];
                let embeds = || {
                    slot.run(|encoder| embed_texts(encoder, &texts, Purpose::Documents))
                        .unwrap()
                };
                let on_card = embeds();
                scores().unwrap();

                if order == Order::Alone {
                    drop((check.take(), third.take()));
                }
                lost.store(true, Ordering::SeqCst);
                let on_cpu = if order == Order::Alone {
                    embeds()
                } else if order == Order::OtherFirst {
                    scores().unwrap();
                    assert_eq!(embeds(), embeds());
                    embeds()
                } else {
                    let on_cpu = embeds();
                    // The other session still holds the lost device.
                    assert_eq!(embeds(), on_cpu);
                    assert_eq!(loads.load(Ordering::SeqCst), 0);
                    match order {
                        Order::OtherIdle => drop(check.take()),
                        _ => scores().unwrap(),
                    }
                    on_cpu
                };
                assert_ne!(on_cpu, on_card);
                // Neither does it return beside a session that is still there.
                assert_eq!(loads.load(Ordering::SeqCst), 0);
                assert_eq!(bad_ends(), 1);
                drop(third);
                // The new device may end the process.
                assert_eq!(bad_ends(), 1);
                // Searches do not wait for the new load.
                for _ in 0..3 {
                    assert_eq!(embeds(), on_cpu);
                    assert!(slot.report().runtime_failure().is_some());
                }
                go.send(()).unwrap();
                let started = std::time::Instant::now();
                while slot.report() != report {
                    assert!(started.elapsed().as_secs() < 30, "no return");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert_eq!(embeds(), on_card);
                let checks = gate.checks();
                let proof = checks.iter().find(|check| check.what == what).unwrap();
                assert!(proof.proven);
                if let Some(check) = check.take() {
                    assert!(check.report().runtime_failure().is_some());
                }

                // Not a second time.
                lost.store(true, Ordering::SeqCst);
                for _ in 0..3 {
                    assert_eq!(embeds(), on_cpu);
                }
                assert_eq!(gate.emptied(), Some(2));
                assert!(slot.report().runtime_failure().is_some());
                assert_eq!(loads.load(Ordering::SeqCst), 1);
            }
        }

        #[test]
        fn zeros_from_a_dead_card_are_no_vectors_and_calls_on_a_card_go_first() {
            struct Looks(Arc<AtomicU64>);
            impl crate::onnx::gpu::TokenModel for Looks {
                fn run(
                    &self,
                    _: &[i64],
                    _: &[i64],
                    _: Option<&[i64]>,
                    rows: usize,
                    len: usize,
                ) -> std::result::Result<crate::onnx::gpu::Output, String> {
                    let first = crate::onnx::turns::CARD_TURNS.waiting();
                    self.0.store(first as u64, Ordering::SeqCst);
                    Ok((vec![rows, len, 2], vec![0.0; rows * len * 2]))
                }
            }
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), None);
            let first = Arc::new(AtomicU64::new(0));
            let encoder = Encoder {
                loaded: super::super::Loaded::Onnx(Box::new(Looks(first.clone())), true),
                tokenizer: super::super::load_tokenizer(&files, CONFIG).unwrap(),
                device: Device::Cpu,
                pass_budget: CARD_ATTENTION_BUDGET,
            };
            let why = embed_texts(&encoder, &["one".to_string()], Purpose::Documents).unwrap_err();
            assert!(why.to_string().contains("has no direction"), "{why}");
            assert!(first.load(Ordering::SeqCst) >= 1);
        }

        /// The index and the contradiction walk embed documents side by side,
        /// and a session on the CPU runs one pass at a time.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_search_on_the_cpu_waits_for_the_running_pass_only() {
            use crate::embed::EmbeddingProvider;
            use crate::onnx::turns::CPU_TURNS;

            /// Notes the first token of each pass. The first pass ends when a
            /// search is there.
            struct Session {
                one_at_a_time: std::sync::Mutex<()>,
                runs: Arc<std::sync::Mutex<Vec<i64>>>,
            }
            impl crate::onnx::gpu::TokenModel for Session {
                fn run(
                    &self,
                    ids: &[i64],
                    _: &[i64],
                    _: Option<&[i64]>,
                    rows: usize,
                    len: usize,
                ) -> std::result::Result<crate::onnx::gpu::Output, String> {
                    let _session = self.one_at_a_time.lock().unwrap();
                    let first = {
                        let mut runs = self.runs.lock().unwrap();
                        runs.push(ids[0]);
                        runs.len() == 1
                    };
                    let started = std::time::Instant::now();
                    while first && CPU_TURNS.waiting() == 0 && started.elapsed().as_secs() < 5 {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    if first {
                        // So that the search is at the session by now.
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    Ok((vec![rows, len, 2], vec![1.0; rows * len * 2]))
                }
            }

            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), None);
            let runs = Arc::new(std::sync::Mutex::new(Vec::new()));
            let session = Session {
                one_at_a_time: std::sync::Mutex::default(),
                runs: runs.clone(),
            };
            let encoder = Encoder {
                loaded: Loaded::Onnx(Box::new(session), false),
                tokenizer: super::super::load_tokenizer(&files, CONFIG).unwrap(),
                device: Device::Cpu,
                // Each text is a pass.
                pass_budget: 1,
            };
            let slot = ModelSlot::new(
                "onnx test search first",
                encoder,
                DeviceReport::onnx_cpu(),
                IndexError::Embedding,
                || panic!("nothing fails"),
            );
            let provider = Arc::new(LocalProvider {
                inner: Arc::new(slot),
                model: small_granite(),
            });
            let documents = |word: &str| {
                let (provider, texts) = (provider.clone(), vec![word.to_string(); 8]);
                tokio::spawn(async move { provider.embed(&texts).await.unwrap() })
            };
            let index = documents("one");
            while runs.lock().unwrap().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let walk = documents("two");
            // So that its first pass waits already.
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let search = ["three".to_string()];
            assert_eq!(provider.embed_queries(&search).await.unwrap().len(), 1);
            assert_eq!(index.await.unwrap().len(), 8);
            assert_eq!(walk.await.unwrap().len(), 8);
            let runs = runs.lock().unwrap();
            assert_eq!(runs[..2], [2, 4], "{runs:?}");
            assert_eq!(runs.len(), 17);
        }

        /// The card comes before candle's own GPU, and the gate is held while
        /// the model is checked.
        #[test]
        fn the_card_is_tried_first_and_the_gate_is_held_during_the_check() {
            static GATE: LazyLock<Gate> = LazyLock::new(Gate::new);
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let addon = FakeAddOn {
                model: Recorder {
                    gate: Some(&GATE),
                    ..Recorder::default()
                },
                ..FakeAddOn::default()
            };
            let candles = Cell::new(0);
            let load = |addon: &FakeAddOn| {
                let candle = Candidate {
                    report: DeviceReport::metal(),
                    build: Box::new(|| {
                        candles.set(candles.get() + 1);
                        on_candle(&files)
                    }),
                };
                let nobody = || panic!("one of the two works");
                let addon = || Ok(addon as &dyn AddOn);
                load(
                    "onnx test order",
                    addon,
                    &GATE,
                    source(&files),
                    Some(Ok(candle)),
                    nobody,
                )
                .unwrap()
            };
            let (encoder, report) = load(&addon);
            assert_eq!(report, DeviceReport::webgpu("Big Card"));
            assert_eq!(encoder.pass_budget, CARD_ATTENTION_BUDGET);
            assert_eq!(candles.get(), 0);
            assert_eq!(addon.model.runs.lock().unwrap().len(), 2, "the check");
            assert_eq!(*addon.model.gate_was_free.lock().unwrap(), [false; 2]);
            assert!(is_free(&GATE));

            // Without the card it is candle's turn.
            write_weights(&files);
            addon.developer_mode.set(DeveloperMode::On);
            let (encoder, report) = load(&addon);
            assert_eq!(report, DeviceReport::metal());
            assert_eq!(encoder.pass_budget, ATTENTION_BUDGET);
            assert_eq!(candles.get(), 1);
        }

        /// An add-on whose ONNX Runtime runs the model on the CPU too, without
        /// a card.
        fn cpu_only() -> FakeAddOn {
            FakeAddOn {
                devices: Vec::new(),
                on_cpu: Ok(Recorder::default()),
                ..FakeAddOn::default()
            }
        }

        const NO_CARD: &str = "no dedicated card: no graphics card was found";

        #[test]
        fn onnx_runtime_on_the_cpu_comes_after_the_card_and_before_candle() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let load = |what, addon: &FakeAddOn| {
                let metal = Candidate {
                    report: DeviceReport::metal(),
                    build: Box::new(|| panic!("candle is not asked")),
                };
                let nobody = || panic!("candle is not asked");
                let ready = || Ok(addon as &dyn AddOn);
                let gate = Gate::new();
                load(what, ready, &gate, source(&files), Some(Ok(metal)), nobody).unwrap()
            };
            let with_card = FakeAddOn {
                on_cpu: Ok(Recorder::default()),
                ..FakeAddOn::default()
            };
            let (_, report) = load("onnx test cpu 1", &with_card);
            assert_eq!(report, DeviceReport::webgpu("Big Card"));
            assert!(with_card.cpu_sessions.borrow().is_empty());

            let addon = cpu_only();
            let (encoder, report) = load("onnx test cpu 2", &addon);
            assert_eq!(report.to_string(), format!("cpu (onnx runtime; {NO_CARD})"));
            assert_eq!(encoder.pass_budget, CPU_ATTENTION_BUDGET);
            assert!(matches!(encoder.loaded, Loaded::Onnx(_, false)));
            let file = files.snapshot_dir().unwrap().join("onnx/model.onnx");
            assert_eq!(*addon.cpu_sessions.borrow(), [file]);
            // It gave the reference, and the note is about cards only.
            let runs = addon.on_cpu.as_ref().unwrap().runs.lock().unwrap().len();
            assert_eq!(runs, 2);
            assert_eq!(addon.note(), None);
        }

        /// What keeps a card from being used leaves the CPU alone, and where
        /// a card could end the process nothing even lists the devices, which
        /// would load the graphics plug-in.
        #[test]
        fn what_closes_the_card_leaves_onnx_runtime_on_the_cpu() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let addon = || FakeAddOn {
                on_cpu: Ok(Recorder::default()),
                ..FakeAddOn::default()
            };
            let check = |what, addon: &FakeAddOn, why: &str, lists: bool| {
                let (_, report) = loaded(what, addon, &Gate::new(), &files);
                assert_eq!(report.to_string(), format!("cpu (onnx runtime; {why})"));
                assert_eq!(addon.asked.borrow().contains(&"devices"), lists, "{why}");
            };

            let developer = addon();
            developer.developer_mode.set(DeveloperMode::On);
            let why = "Windows Developer Mode is on, the graphics card cannot be used with it";
            check("onnx test closed 1", &developer, why, false);

            let ended = addon();
            ended.a_run_ends_badly();
            ended.a_run_ends_badly();
            let why = CpuReason::BadEnds.to_string();
            check("onnx test closed 2", &ended, &why, false);
            assert!(!ended.asked.borrow().contains(&"session"));

            // `gpu install` brings the file, so it is named beside the mode.
            let tmp = tempfile::tempdir().unwrap();
            let no_file = self::files(tmp.path(), None);
            write_weights(&no_file);
            let (_, report) = loaded("onnx test closed 5", &developer, &Gate::new(), &no_file);
            assert_eq!(
                report.to_string(),
                "cpu (Windows Developer Mode is on, the graphics card cannot be used with it; \
                 fallback: the model file for the add-on is missing, run crystalline gpu install)"
            );

            let unproven = addon();
            unproven.took.set(Took::Nobody);
            let gate = Gate::new();
            let (_, report) = loaded("onnx test closed 3", &unproven, &gate, &files);
            assert_eq!(report.engine, Engine::OnnxRuntime);
            assert!(matches!(report.reason, Some(CpuReason::NotProven(_))));

            let small = FakeAddOn {
                devices: vec![crate::onnx::gpu::tests::dedicated("Small", 7, 1024)],
                ..addon()
            };
            let why = "no dedicated card: Small has 1024 MB of video memory, 2048 MB are needed";
            check("onnx test closed 4", &small, why, true);
        }

        #[test]
        fn without_the_add_on_and_with_the_switch_off_it_is_candle_as_before() {
            use crate::device::OffBy;
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            write_weights(&files);
            for (reason, says) in [
                (CpuReason::NoAddon, "cpu"),
                (
                    CpuReason::Off(OffBy::Setting),
                    "cpu (off by embeddings.acceleration)",
                ),
                (
                    CpuReason::Fallback("onnxruntime did not load: x".to_string()),
                    "cpu (fallback: onnxruntime did not load: x)",
                ),
            ] {
                let (encoder, report) = load(
                    "onnx test no add-on",
                    || Err(reason),
                    &Gate::new(),
                    source(&files),
                    None,
                    || on_candle(&files),
                )
                .unwrap();
                assert_eq!(report.to_string(), says);
                assert!(!matches!(encoder.loaded, Loaded::Onnx(..)));
            }
            // A command keeps candle, and its reason.
            let command = FakeAddOn {
                is_the_daemon: false,
                on_cpu: Ok(Recorder::default()),
                ..FakeAddOn::default()
            };
            let (_, report) = loaded("onnx test command", &command, &Gate::new(), &files);
            assert_eq!(
                report.to_string(),
                "cpu (only the running Crystalline uses the add-on)"
            );
            assert!(command.cpu_sessions.borrow().is_empty());
        }

        #[test]
        fn a_failed_check_on_the_cpu_ends_on_candle_and_is_not_repeated() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            write_weights(&files);
            let gate = Gate::new();
            fn on_cpu<'a>(
                what: &'a str,
                addon: &'a FakeAddOn,
                gate: &'a Gate,
                source: Source<'a>,
            ) -> String {
                let ready = || Ok(addon as &dyn AddOn);
                let last = || on_candle(source.files);
                let (encoder, report) = load(what, ready, gate, source, None, last).unwrap();
                assert!(matches!(encoder.loaded, Loaded::ModernBert(_)));
                report.to_string()
            }
            // Good enough for a card, and too far off for the CPU.
            let off = || {
                let mut rows = vec![Row {
                    text: "two".to_string(),
                    vector: vec![3.0 / 10f32.sqrt(), 1.0 / 10f32.sqrt()],
                }];
                rows[0].vector[0] += 5e-5;
                rows
            };
            let far = [off()];
            let addon = cpu_only();
            let source_far = Source {
                reference: &|| &far,
                ..source(&files)
            };
            let why = "onnx runtime vectors differ by 5.0e-5";
            let first = on_cpu("onnx test wrong cpu", &addon, &gate, source_far);
            assert_eq!(first, format!("cpu (fallback: {why})"));
            let second = on_cpu("onnx test wrong cpu", &addon, &gate, source_far);
            assert_eq!(second, format!("cpu ({why})"));
            assert_eq!(addon.cpu_sessions.borrow().len(), 1, "no second session");

            let refuses = FakeAddOn {
                on_cpu: Err("bad model\nmore"),
                ..cpu_only()
            };
            let says = on_cpu("onnx test no cpu", &refuses, &gate, source(&files));
            assert_eq!(says, "cpu (fallback: onnx runtime failed: bad model)");
            let panics = FakeAddOn {
                panics_at: Some("session on the cpu"),
                ..cpu_only()
            };
            let says = on_cpu("onnx test cpu panics", &panics, &gate, source(&files));
            let why = "onnx runtime panicked: no answer to session on the cpu";
            assert_eq!(says, format!("cpu (fallback: {why})"));
        }

        #[test]
        fn a_file_that_comes_later_is_used_and_its_absence_is_said_once() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), None);
            write_weights(&files);
            let addon = cpu_only();
            const WHAT: &str = "onnx test cpu file";
            let (_, report) = loaded(WHAT, &addon, &Gate::new(), &files);
            assert_eq!(
                report.to_string(),
                "cpu (fallback: the model file for the add-on is missing, run crystalline gpu \
                 install)"
            );
            assert!(addon.cpu_sessions.borrow().is_empty());
            let file = files.snapshot_dir().unwrap().join("onnx/model.onnx");
            std::fs::write(file, "x").unwrap();
            let (_, report) = loaded(WHAT, &addon, &Gate::new(), &files);
            assert_eq!(report.engine, Engine::OnnxRuntime);
        }

        /// The session fails after a good load: candle takes over, and a later
        /// load skips this way and still asks for a card.
        #[test]
        fn a_failure_on_the_cpu_moves_the_model_to_candle_for_good() {
            const WHAT: &str = "onnx test cpu fails";
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            write_weights(&files);
            let (addon, gate) = (cpu_only(), Gate::new());
            let broken = addon.on_cpu.as_ref().unwrap().broken.clone();
            let (encoder, report) = loaded(WHAT, &addon, &gate, &files);
            let again = files.clone();
            let slot = ModelSlot::new(WHAT, encoder, report, IndexError::Embedding, move || {
                on_candle(&again)
            });
            let texts = ["one two".to_string()];
            let embeds = || {
                slot.run(|encoder| embed_texts(encoder, &texts, Purpose::Documents))
                    .unwrap()
            };
            assert_eq!(slot.report().engine, Engine::OnnxRuntime);
            embeds();
            broken.store(true, Ordering::Relaxed);
            let expected =
                embed_texts(&on_candle(&files).unwrap(), &texts, Purpose::Documents).unwrap();
            assert_eq!(embeds(), expected);
            let report = slot.report();
            let why = "onnx runtime failed at runtime: ";
            assert_eq!(report.engine, Engine::Candle);
            assert!(
                report.runtime_failure().unwrap().starts_with(why),
                "{report}"
            );
            assert_eq!(failed_at_runtime(WHAT), None, "no card failed");

            broken.store(false, Ordering::Relaxed);
            let (_, report) = loaded(WHAT, &addon, &gate, &files);
            assert_eq!(report.engine, Engine::Candle);
            assert_eq!(addon.cpu_sessions.borrow().len(), 1);
            let with_card = FakeAddOn::default();
            let (_, report) = loaded(WHAT, &with_card, &Gate::new(), &files);
            assert_eq!(report, DeviceReport::webgpu("Big Card"));
        }

        #[test]
        fn a_vector_without_a_direction_is_an_error() {
            let good = [1.0f32, 2.0, 9.0, 9.0, 3.0, 4.0, 9.0, 9.0];
            let shape = [2, 2, 2];
            assert!(cls_vectors(&shape, &good, 2).is_ok());
            for bad in [
                [0.0, 0.0],
                [f32::NAN, 1.0],
                [1.0, f32::INFINITY],
                [f32::NEG_INFINITY, 1.0],
                [f32::MAX, f32::MAX],
            ] {
                let mut numbers = good;
                numbers[4..6].copy_from_slice(&bad);
                let error = cls_vectors(&shape, &numbers, 2).err();
                assert_eq!(
                    error.as_deref(),
                    Some("row 1 of the output has no direction"),
                    "{bad:?}"
                );
            }
            // Only the first position counts.
            let mut numbers = good;
            numbers[2] = f32::NAN;
            assert!(cls_vectors(&shape, &numbers, 2).is_ok());
        }

        #[test]
        fn a_card_that_gives_no_numbers_loses_the_model_to_the_cpu() {
            const WHAT: &str = "onnx test no numbers";
            let tmp = tempfile::tempdir().unwrap();
            let rebuilt = files(tmp.path(), Some("x"));
            let files = files(tmp.path(), Some("x"));
            write_weights(&files);
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            let texts = ["one two three", "two"].map(String::from);
            let expected =
                embed_texts(&on_candle(&files).unwrap(), &texts, Purpose::Documents).unwrap();

            let (encoder, report) = loaded(WHAT, &addon, &gate, &files);
            assert_eq!(report, DeviceReport::webgpu("Big Card"));
            let slot = ModelSlot::new(WHAT, encoder, report, IndexError::Embedding, move || {
                on_candle(&rebuilt)
            });
            addon.model.broken.store(true, Ordering::Relaxed);
            let vectors = slot
                .run(|encoder| embed_texts(encoder, &texts, Purpose::Documents))
                .unwrap();
            assert_eq!(vectors, expected);
            assert_eq!(
                slot.report().to_string(),
                "cpu (webgpu failed at runtime: embedding error: inference: \
                 row 0 of the output has no direction)"
            );

            // The same in the check: the card never gets the model.
            let (_, report) = loaded("onnx test no warm-up", &addon, &gate, &files);
            assert_eq!(
                report.to_string(),
                "cpu (fallback: webgpu failed: embedding error: inference: \
                 row 0 of the output has no direction; \
                 fallback: onnx runtime failed: no cpu in this test)"
            );
        }

        /// The vectors of the card are compared with the reference, and the
        /// next load does not ask the card again.
        #[test]
        fn a_card_with_wrong_vectors_loses_the_model_for_good() {
            const WHAT: &str = "onnx test wrong vectors";
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            write_weights(&files);
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            // Only the second call is off, and only a little over the limit.
            let mut reference = [
                REFERENCE[0].iter().map(copy).collect::<Vec<_>>(),
                REFERENCE[1].iter().map(copy).collect(),
            ];
            fn copy(row: &Row) -> Row {
                Row {
                    text: row.text.clone(),
                    vector: row.vector.clone(),
                }
            }
            reference[1][0].vector[1] += 2e-4;
            let load = |what| {
                let source = Source {
                    reference: &|| &reference,
                    ..source(&files)
                };
                let ready = || Ok(&addon as &dyn AddOn);
                let last = || on_candle(&files);
                load(what, ready, &gate, source, None, last).unwrap().1
            };
            assert_eq!(
                load(WHAT).to_string(),
                "cpu (fallback: webgpu vectors differ by 2.0e-4; \
                 fallback: onnx runtime failed: no cpu in this test)"
            );
            assert_eq!(addon.sessions.borrow().len(), 1);
            assert_eq!(
                load(WHAT).to_string(),
                "cpu (webgpu vectors differ by 2.0e-4; onnx runtime failed: no cpu in this test)"
            );
            assert_eq!(addon.sessions.borrow().len(), 1, "no second session");
            // Within the limit it is good.
            reference[1][0].vector[1] -= 1.5e-4;
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            let source = Source {
                reference: &|| &reference,
                ..source(&files)
            };
            let ready = || Ok(&addon as &dyn AddOn);
            let nobody = || panic!("the card is good");
            let (_, report) =
                super::super::onnx::load("onnx test near", ready, &gate, source, None, nobody)
                    .unwrap();
            assert_eq!(report, DeviceReport::webgpu("Big Card"));
        }

        #[test]
        fn an_unproven_card_ends_on_the_next_candidate_and_closes_the_gate() {
            const WHAT: &str = "onnx test unproven";
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            write_weights(&files);
            for (took, words) in [
                (Took::Nobody, "no card took 128 MB during the load"),
                (Took::AnotherCard, "the model ran on Small Card"),
            ] {
                let (addon, gate) = (FakeAddOn::default(), Gate::new());
                addon.took.set(took);
                for _ in 0..2 {
                    let (encoder, report) = loaded(WHAT, &addon, &gate, &files);
                    assert_eq!(encoder.pass_budget, ATTENTION_BUDGET);
                    assert!(report.to_string().contains(words), "{report}");
                }
                assert_eq!(addon.sessions.borrow().len(), 1);
                // The gate keeps it off the card, not a failure of the model.
                assert_eq!(failed_at_runtime(WHAT), None);
            }
        }

        /// A model whose card fails later, beside weights that nobody has read
        /// and that are damaged. `with_heal` says whether it came from the
        /// pinned download.
        async fn a_card_fails_beside_damaged_weights(
            with_heal: bool,
            good: bool,
        ) -> (tempfile::TempDir, ModelSlot<Encoder>, Arc<AtomicU64>) {
            let model = small_granite();
            let source = tempfile::tempdir().unwrap();
            let files_there = files(source.path(), None);
            write_weights(&files_there);
            std::fs::write(files_there.config().unwrap(), CONFIG).unwrap();
            let there = files_there.snapshot_dir().unwrap();
            let (endpoint, gets) = serving_hub_with(model.revision, move |name| {
                let _source = &source;
                if name == "model.safetensors" && !good {
                    return b"x".to_vec();
                }
                // One that the encoder does not read is not there.
                std::fs::read(there.join(name)).unwrap_or_else(|_| b"{}".to_vec())
            });

            let cache = tempfile::tempdir().unwrap();
            let here = files(cache.path(), None);
            std::fs::write(here.config().unwrap(), CONFIG).unwrap();
            write_weights(&here);
            let encoder = on_candle(&here).unwrap();
            std::fs::remove_file(here.weights().unwrap()).unwrap();
            std::fs::write(here.weights().unwrap(), "damaged").unwrap();
            let heal = Heal::new(&test_client(cache.path(), &endpoint), cache.path());
            let slot = super::super::slot(
                encoder,
                DeviceReport::webgpu("Big Card"),
                here,
                CONFIG.to_string(),
                model,
                with_heal.then_some(heal),
            );
            slot.inject_runtime_failure(1);
            (cache, slot, gets)
        }

        /// Two calls after another, each with the error that it ends with.
        async fn two_calls(slot: ModelSlot<Encoder>) -> [Option<String>; 2] {
            tokio::task::spawn_blocking(move || {
                [(); 2].map(|()| {
                    let texts = ["one two".to_string()];
                    let vectors =
                        slot.run(|encoder| embed_texts(encoder, &texts, Purpose::Documents));
                    vectors.err().map(|error| error.to_string())
                })
            })
            .await
            .unwrap()
        }

        #[tokio::test]
        async fn a_failed_card_beside_damaged_weights_downloads_them_again() {
            let (_cache, slot, gets) = a_card_fails_beside_damaged_weights(true, true).await;
            assert_eq!(two_calls(slot).await, [None, None]);
            let files = small_granite().files.len() as u64;
            assert_eq!(gets.load(Ordering::SeqCst), files);
        }

        #[tokio::test]
        async fn weights_that_stay_damaged_are_downloaded_again_only_once() {
            let (_cache, slot, gets) = a_card_fails_beside_damaged_weights(true, false).await;
            for error in two_calls(slot).await {
                let error = error.unwrap();
                assert!(error.contains("loading weights"), "{error}");
            }
            let files = small_granite().files.len() as u64;
            assert_eq!(gets.load(Ordering::SeqCst), files);
        }

        /// The build fails for another reason, here a config that does not
        /// fit, so there is nothing to download again.
        #[tokio::test]
        async fn weights_as_the_hub_sent_them_are_not_downloaded_again() {
            let model = small_granite();
            let cache = tempfile::tempdir().unwrap();
            let here = files(cache.path(), None);
            write_weights(&here);
            let blobs = cache.path().join(model.cache_dir_name()).join("blobs");
            std::fs::create_dir_all(&blobs).unwrap();
            let weights = here.weights().unwrap().clone();
            let name = crate::embed::models::sha256_file(&weights).unwrap();
            std::fs::copy(&weights, blobs.join(name)).unwrap();
            let (endpoint, gets) = serving_hub(model.revision);
            let heal = Heal::new(&test_client(cache.path(), &endpoint), cache.path());
            let config = CONFIG.replace("\"hidden_size\": 8", "\"hidden_size\": 16");
            let error = tokio::task::spawn_blocking(move || {
                super::super::rebuild(&here, &config, model, Some(&heal)).err()
            })
            .await
            .unwrap();
            assert!(error.is_some());
            assert_eq!(gets.load(Ordering::SeqCst), 0);
            assert!(weights.is_file());
        }

        /// An older snapshot may be the only copy on the machine.
        #[tokio::test]
        async fn a_failed_card_beside_an_older_snapshot_removes_nothing() {
            let (cache, slot, gets) = a_card_fails_beside_damaged_weights(false, true).await;
            for error in two_calls(slot).await {
                assert!(error.unwrap().contains("loading weights"));
            }
            assert_eq!(gets.load(Ordering::SeqCst), 0);
            assert!(files(cache.path(), None).weights().unwrap().is_file());
        }

        fn developer_mode_closes_the_gate(mode: DeveloperMode, why: DeveloperModeWhy) {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            addon.developer_mode.set(mode);
            let reason = refused(found("onnx test developer mode", &addon, &gate, &files));
            assert_eq!(reason, CpuReason::DeveloperMode(why));
            assert_eq!(addon.sessions.borrow().len(), 0);
        }

        #[test]
        fn developer_mode_on_closes_the_gate_before_any_session() {
            developer_mode_closes_the_gate(DeveloperMode::On, DeveloperModeWhy::On);
        }

        #[test]
        fn developer_mode_unknown_closes_the_gate() {
            developer_mode_closes_the_gate(DeveloperMode::Unknown, DeveloperModeWhy::Unknown);
        }

        #[test]
        fn a_model_without_a_file_for_the_add_on_never_looks_at_it() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let bge = LOCAL_MODELS.iter().find(|m| m.onnx.is_none()).unwrap();
            let nobody = || panic!("the add-on was asked for");
            let gate = Gate::new();
            let source = Source {
                files: &files,
                config_text: CONFIG,
                model: bge,
                ..source(&files)
            };
            let found = candidate("onnx test none", nobody, &gate, source);
            assert!(found.is_none() && is_free(&gate));
        }

        #[test]
        fn a_model_that_gave_up_the_card_does_not_ask_the_onnx_gate_again() {
            const WHAT: &str = "onnx test gave up";
            let slot = ModelSlot::new(
                WHAT,
                1,
                DeviceReport::webgpu("Big Card"),
                IndexError::Embedding,
                || Ok(2),
            );
            slot.inject_runtime_failure(1);
            assert_eq!(
                slot.run(|model: &i32| -> Result<i32> { Ok(*model) })
                    .unwrap(),
                2
            );

            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            assert!(found(WHAT, &addon, &gate, &files).is_none());
            assert!(is_free(&gate));
            assert!(addon.asked.borrow().is_empty());
        }

        /// ONNX Runtime on the CPU gives the reference vectors, for every row
        /// of the fixture. Needs the add-on (see `with_the_add_on`) and
        /// `CRYSTALLINE_MODELS_DIR` with the model at its pinned commit, the
        /// 390 MB `onnx/model.onnx` in the same folder:
        ///
        /// ```text
        /// CRYSTALLINE_TEST_GPU_ADDON=<state folder> CRYSTALLINE_MODELS_DIR=<folder> \
        ///   cargo nextest run --workspace --features crystalline-index/onnx-anywhere \
        ///   --run-ignored only -E 'test(granite_parity_holds_through_onnx_runtime)'
        /// ```
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
        #[test]
        #[ignore = "needs the GPU add-on and the model's 390 MB file"]
        fn granite_parity_holds_through_onnx_runtime_on_the_cpu() {
            use super::super::{check_files, load_tokenizer};
            use crate::onnx::runtime::tests::with_the_add_on;
            use crate::onnx::session::OnnxModel;

            #[derive(serde::Deserialize)]
            struct Fixture {
                items: Vec<Item>,
                long_items: Vec<Item>,
                padded_batch: Vec<Item>,
                edge_items: Vec<Item>,
            }
            #[derive(serde::Deserialize)]
            struct Item {
                label: String,
                text: String,
                vector: Vec<f32>,
            }
            assert!(
                crystalline_core::config::models_dir_is_user_provided(),
                "CRYSTALLINE_MODELS_DIR names no folder"
            );
            let name = "embed::local::tests::onnx_add_on::\
                        granite_parity_holds_through_onnx_runtime_on_the_cpu";
            with_the_add_on(name, |runtime| {
                let granite = &LOCAL_MODELS[0];
                let cache = crate::hub::models_cache_dir().unwrap();
                let files = HubFiles::from_snapshot(&cache, &hub_repo(granite), granite.revision);
                let config_text = check_files(&files, granite).unwrap();
                let file =
                    crate::embed::onnx_file::onnx_file(&files, granite, &granite.onnx.unwrap())
                        .unwrap();
                let encoder = Encoder {
                    loaded: Loaded::Onnx(
                        Box::new(OnnxModel::on_cpu(runtime, &file).unwrap()),
                        false,
                    ),
                    tokenizer: load_tokenizer(&files, &config_text).unwrap(),
                    device: Device::Cpu,
                    // Wide enough for the whole batch in one pass.
                    pass_budget: CARD_ATTENTION_BUDGET,
                };
                let fixture: Fixture =
                    serde_json::from_str(include_str!("../../tests/fixtures/granite-parity.json"))
                        .unwrap();
                let mut calls: Vec<Vec<&Item>> = Vec::new();
                calls.extend(fixture.items.iter().map(|item| vec![item]));
                calls.extend(fixture.long_items.iter().map(|item| vec![item]));
                calls.push(fixture.items.iter().collect());
                calls.push(fixture.padded_batch.iter().collect());
                // A text that is cut at the limit and an empty one, alone and
                // together.
                calls.extend(fixture.edge_items.iter().map(|item| vec![item]));
                calls.push(fixture.edge_items.iter().collect());
                // Sixteen long rows in one pass, the most a card gets at once.
                let long: Vec<&Item> = fixture
                    .long_items
                    .iter()
                    .chain(&fixture.edge_items[..1])
                    .cycle()
                    .take(16)
                    .collect();
                let texts: Vec<String> = long.iter().map(|item| item.text.clone()).collect();
                let encodings = encoder.tokenizer.encode_batch(texts, true).unwrap();
                let lengths: Vec<usize> = encodings.iter().map(|e| e.len()).collect();
                assert_eq!(lengths.iter().max(), Some(&MAX_INPUT_TOKENS));
                assert_eq!(plan_passes(&lengths, encoder.pass_budget).len(), 1);
                calls.push(long);
                for call in calls {
                    let texts: Vec<String> = call.iter().map(|item| item.text.clone()).collect();
                    let vectors = embed_texts(&encoder, &texts, Purpose::Documents).unwrap();
                    for (item, vector) in call.iter().zip(&vectors) {
                        assert_eq!(vector.len(), item.vector.len());
                        let diff = vector
                            .iter()
                            .zip(&item.vector)
                            .map(|(a, b)| (a - b).abs())
                            .fold(0f32, f32::max);
                        println!("{} in a call of {}: {diff:.2e}", item.label, call.len());
                        assert!(diff <= 1e-5, "{}: {diff}", item.label);
                    }
                }
                drop(encoder);

                // The way of the daemon on a machine without a dedicated card.
                crate::onnx::runtime::tests::as_the_daemon();
                let source = Source {
                    files: &files,
                    config_text: &config_text,
                    model: granite,
                    reference: &|| crate::onnx::parity::embedding_reference(),
                };
                let ready = || Ok(runtime as &dyn AddOn);
                let started = std::time::Instant::now();
                let nobody = || panic!("the check passes");
                let gate = Gate::new();
                let (_, report) =
                    load("onnx test real", ready, &gate, source, None, nobody).unwrap();
                println!("{report} after {:?}", started.elapsed());
                assert_eq!(report.engine, Engine::OnnxRuntime);
                assert!(matches!(report.reason, Some(CpuReason::NoCard(_))));
            });
        }
    }
}
