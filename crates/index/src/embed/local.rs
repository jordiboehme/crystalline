//! The local embedding provider: one of the models in [`crate::embed::models`]
//! via candle, on the Metal GPU of an Apple Silicon Mac or on the CPU.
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
//! the process ([`ModelSlot`]), with the failed call retried there. Both
//! inference and the weight load run on a blocking thread so neither stalls
//! the async runtime; the download itself is async and is awaited before that
//! thread starts. A load
//! failure of the pinned snapshot self-heals: that snapshot is removed and
//! fetched once more before giving up.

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
use crate::device::{DeviceReport, EMBEDDING_MODEL, ModelSlot, load_on_best_device};
use crate::error::{IndexError, Result};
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
    device: Device,
}

/// The two encoders behind one seam. Both return `(batch, seq, hidden)`.
enum Loaded {
    Bert(Box<BertModel>),
    ModernBert(ModernBert),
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
    async fn run(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let inner = self.inner.clone();
        // A GPU failure here moves the model to the CPU and serves this same
        // batch there, so a query embedding never fails a search because of it.
        tokio::task::spawn_blocking(move || inner.run(|encoder| embed_texts(encoder, &texts)))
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
        self.run(prepared).await
    }

    async fn embed_queries(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        // The table entry's query prefix: bge's instruction, granite's nothing.
        // Capped before the prefix so the prefix always survives the cap.
        let prepared: Vec<String> = texts
            .iter()
            .map(|t| self.model.query_text(cap_chars(t, MAX_INPUT_CHARS)))
            .collect();
        self.run(prepared).await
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
        match build_on_blocking(files, model).await {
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
    match build_on_blocking(files, model).await {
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
            let encoder = build_on_blocking(files, model).await?;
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
/// text; a GPU failure only falls back to the CPU, so the error this returns,
/// and with it the self-heal in [`load_pinned`], is always the CPU's.
///
/// The slot keeps the files to build the model once more on the CPU when the
/// GPU fails after this load. That rebuild runs no warm-up and never reaches
/// the self-heal: its error is returned to the call that needed it.
async fn build_on_blocking(
    files: HubFiles,
    model: &'static LocalModel,
) -> Result<ModelSlot<Encoder>> {
    tokio::task::spawn_blocking(move || {
        let config_text = check_files(&files, model)?;
        let (encoder, report) = load_on_best_device(
            EMBEDDING_MODEL,
            |device| build_encoder(&files, &config_text, model, device),
            |encoder| embed_texts(encoder, &["warm-up".to_string()]).map(|_| ()),
        )?;
        Ok(ModelSlot::new(
            EMBEDDING_MODEL,
            encoder,
            report,
            IndexError::Embedding,
            move || build_encoder(&files, &config_text, model, &Device::Cpu),
        ))
    })
    .await
    .map_err(|e| IndexError::Embedding(format!("model load task failed: {e}")))?
}

/// Build the encoder on `device` from `config_text`, the `config.json`
/// [`check_files`] already read and checked.
fn build_encoder(
    files: &HubFiles,
    config_text: &str,
    model: &LocalModel,
    device: &Device,
) -> Result<Encoder> {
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

fn embed_texts(encoder: &Encoder, texts: &[String]) -> Result<Vec<Vec<f32>>> {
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
    embed_in_passes(&lengths, ATTENTION_BUDGET, |rows, len| {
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
fn plan_passes(lengths: &[usize], budget: usize) -> Vec<Vec<usize>> {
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
) -> candle_core::Result<Vec<Vec<f32>>> {
    let batch = rows.len();
    let mut ids: Vec<u32> = Vec::with_capacity(batch * len);
    let mut mask: Vec<u32> = Vec::with_capacity(batch * len);
    for &row in rows {
        let enc = &encodings[row];
        ids.extend_from_slice(&enc.get_ids()[..len]);
        mask.extend_from_slice(&enc.get_attention_mask()[..len]);
    }
    let input_ids = Tensor::from_vec(ids, (batch, len), &encoder.device)?;
    let attention = Tensor::from_vec(mask, (batch, len), &encoder.device)?;
    let sequence = match &encoder.loaded {
        Loaded::Bert(model) => {
            let token_type = input_ids.zeros_like()?;
            model.forward(&input_ids, &token_type, Some(&attention))?
        }
        // ModernBERT has no segment embeddings and takes the raw
        // (batch, seq) mask: it builds its own 4D additive mask and the
        // sliding-window band inside `forward`. Do not pre-expand it.
        Loaded::ModernBert(model) => model.forward(&input_ids, &attention)?,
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

#[cfg(test)]
mod tests {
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
    fn test_client(cache: &Path, endpoint: &str) -> HFClient {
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
        let err = build_on_blocking(files, granite)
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
                let head = format!(
                    "HTTP/1.1 200 OK\r\nETag: \"{etag}\"\r\nX-Repo-Commit: {revision}\r\n\
                     Content-Length: 1\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                if line.starts_with("GET") {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(b"x");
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
        // refetch reuses them (a HEAD, no GET).
        let expected_gets = if cfg!(unix) {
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
    /// is downloaded again, on every platform.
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
        assert_eq!(
            gets.load(Ordering::SeqCst),
            2 * granite.files.len() as u64,
            "the cleared cache fetched every file a second time"
        );
    }
}
