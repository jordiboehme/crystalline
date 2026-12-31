//! The embedding pipeline: the provider trait, its local and remote
//! implementations, chunking and the batch executor that fills the index.
//!
//! A provider turns text into unit-normalized vectors. The default is one of
//! the models in [`models`] run on CPU with candle (behind the
//! `local-embeddings` feature); the alternative is any OpenAI-compatible
//! `/embeddings` endpoint. The [`Store`] itself never depends on a provider:
//! callers embed the query and hand the vector to [`crate::SearchQuery`], and
//! the batch executor embeds chunk text and writes it back through
//! [`Store::store_embeddings`].

pub mod chunk;
pub mod models;
mod remote;

#[cfg(feature = "bedrock-embeddings")]
mod bedrock;
#[cfg(feature = "local-embeddings")]
pub(crate) mod local;
#[cfg(feature = "local-embeddings")]
mod modernbert;
pub(crate) mod onnx_file;

use std::path::PathBuf;

use async_trait::async_trait;
use crystalline_core::config::EmbeddingsConfig;

use crate::error::{IndexError, Result};
use crate::store::{ChunkJob, ChunkTable, EmbeddingRow, Store};

#[cfg(feature = "bedrock-embeddings")]
pub use bedrock::{BEDROCK_BATCH_SIZE, BedrockProvider};

pub use chunk::{
    ChunkParams, DEFAULT_MAX_TOKENS, DEFAULT_MODEL_ID, chunk_engram, chunk_engram_with,
    chunk_reflection, estimate_tokens, fingerprint,
};
pub use models::{
    Architecture, LOCAL_MODELS, LocalModel, OnnxFile, SnapshotChoice, cached_model_dirs,
    choose_snapshot, hub_dir_name, line_similarity_floor, local_model, lookup_local_model,
    older_snapshot_warning, prune_model_cache, remove_stale_model_lock_dirs,
    retire_older_snapshots, stale_model_lock_dirs,
};

pub use onnx_file::{
    AddOnModel, OnnxFileCheck, OnnxFileState, OnnxFilesLock, check_onnx_file, download_onnx_file,
    lock_onnx_files, onnx_files_in_cache, remove_onnx_file, replace_onnx_file, settle_new_files,
};

/// How many chunks are embedded per provider call.
pub const EMBED_BATCH_SIZE: usize = 16;

/// How many outstanding chunks one backlog page pulls from the store. An embed
/// pass loops pages instead of snapshotting the whole backlog, so a first index
/// over a large corpus never holds every chunk's text at once. A multiple of
/// [`EMBED_BATCH_SIZE`], so a page splits into whole batches for a provider that
/// keeps the default. A provider with its own [`EmbeddingProvider::batch_size`]
/// may leave a shorter batch at the end of a page.
pub const EMBED_PAGE_SIZE: usize = 512;

/// What kind of failure an embedding call ended in, read by the background
/// pass to decide whether to go on, skip a batch or pause.
///
/// The provider decides the kind when it builds the error, from the status or
/// the error type it got, never from message text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmbedErrorKind {
    /// The service is busy or out of reach after the provider's own retries:
    /// throttled, overloaded, down, unreachable or timed out. Later calls may
    /// work.
    Unavailable,
    /// The service refuses this instance: no credentials, access denied or a
    /// model that is not enabled. Every call fails the same way until an
    /// operator acts.
    Refused,
    /// The call failed because of this batch's input, or for a reason that
    /// says nothing about the next batch.
    Input,
}

impl EmbedErrorKind {
    /// The kind in lower case, for logs and the status report.
    pub fn as_str(self) -> &'static str {
        match self {
            EmbedErrorKind::Unavailable => "unavailable",
            EmbedErrorKind::Refused => "refused",
            EmbedErrorKind::Input => "input",
        }
    }
}

impl std::fmt::Display for EmbedErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl IndexError {
    /// The kind of an embedding failure: [`IndexError::RemoteUnavailable`] and
    /// [`IndexError::RemoteRefused`] say it, every other error (a local
    /// model's included) is [`EmbedErrorKind::Input`].
    pub fn embed_kind(&self) -> EmbedErrorKind {
        match self {
            IndexError::RemoteUnavailable(_) => EmbedErrorKind::Unavailable,
            IndexError::RemoteRefused(_) => EmbedErrorKind::Refused,
            _ => EmbedErrorKind::Input,
        }
    }
}

/// Turns text into unit-normalized embedding vectors.
///
/// `embed` is for documents (chunk text, embedded bare). `embed_queries` is for
/// search queries; its default just calls `embed`, and a model whose table
/// entry carries a query instruction prefix overrides it.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Embed document texts, returning one unit-normalized vector per input in
    /// order.
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;

    /// The model identifier stored against every embedding and folded into chunk
    /// fingerprints.
    fn model_id(&self) -> &str;

    /// The embedding dimensionality. A remote provider may only know this after
    /// its first response, reporting `0` until then.
    fn dims(&self) -> usize;

    /// The maximum input length in tokens, used to size chunk packing.
    fn max_input_tokens(&self) -> usize;

    /// How many chunks the embed pass sends in one [`Self::embed`] call. The
    /// default is [`EMBED_BATCH_SIZE`]; a provider whose service takes larger
    /// batches overrides it. The pass treats `0` as `1`.
    fn batch_size(&self) -> usize {
        EMBED_BATCH_SIZE
    }

    /// Embed search-query texts. The default falls back to [`Self::embed`]; a
    /// provider whose model carries a query instruction prefix overrides it to
    /// apply that prefix.
    async fn embed_queries(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.embed(texts).await
    }

    /// The device a local model runs on. `None` for a provider that runs no
    /// model in this process (the remote endpoint).
    fn device(&self) -> Option<crate::device::DeviceReport> {
        None
    }
}

/// The model id implied by a config, defaulting to the local model when none is
/// configured. The chunker and the provider must agree on this string so
/// fingerprints computed at sync time match the model that later embeds them.
///
/// Under the `local` provider a value [`models`] recognises resolves to that
/// entry's canonical short id, so the three legal spellings of one local model
/// (the short id, the repository id, either of them padded) key their vectors
/// the same way and agree with what [`EmbeddingProvider::model_id`] reports.
/// A `bedrock` provider's id is its trimmed model and its output dimension,
/// `<model>@<dimensions>`, because vectors of one model at two dimensions are
/// not comparable. Every other provider's id is passed through as written,
/// trimmed of nothing,
/// and that includes an id this table happens to know: an endpoint may serve
/// one of these models under the repository id it names it by, and the remote
/// provider echoes the configured string, so resolving it here would key the
/// vectors one way in the daemon and another in the standalone fill.
pub fn configured_model_id(cfg: Option<&EmbeddingsConfig>) -> String {
    match cfg {
        Some(c) if c.provider.trim() == "bedrock" && !c.model.trim().is_empty() => {
            format!("{}@{}", c.model.trim(), bedrock_dimensions(c))
        }
        Some(c) if !c.model.trim().is_empty() => match local_model(&c.model) {
            Some(m) if c.provider.trim() == "local" => m.id.to_string(),
            _ => c.model.clone(),
        },
        _ => DEFAULT_MODEL_ID.to_string(),
    }
}

/// The output dimension a `bedrock` provider uses when the config sets none.
pub const BEDROCK_DEFAULT_DIMENSIONS: usize = 1024;

/// The output dimension of a `bedrock` configuration: its `dimensions`, or
/// [`BEDROCK_DEFAULT_DIMENSIONS`].
pub fn bedrock_dimensions(cfg: &EmbeddingsConfig) -> usize {
    cfg.dimensions.unwrap_or(BEDROCK_DEFAULT_DIMENSIONS)
}

/// Build a provider from its configuration. The local provider loads the model
/// (downloading it on first use); the remote provider validates its endpoint and
/// API key. A `local` provider on a build without the `local-embeddings` feature
/// is an [`IndexError::Unsupported`].
pub async fn provider_from_config(cfg: &EmbeddingsConfig) -> Result<Box<dyn EmbeddingProvider>> {
    match cfg.provider.trim() {
        "local" => build_local(cfg).await,
        "openai-compatible" | "openai" | "remote" => {
            Ok(Box::new(remote::RemoteProvider::from_config(cfg)?))
        }
        "bedrock" => build_bedrock(cfg).await,
        other => Err(IndexError::Invalid(format!(
            "unknown embeddings provider '{other}' (expected 'local', 'openai-compatible' or 'bedrock')"
        ))),
    }
}

#[cfg(feature = "bedrock-embeddings")]
async fn build_bedrock(cfg: &EmbeddingsConfig) -> Result<Box<dyn EmbeddingProvider>> {
    Ok(Box::new(bedrock::BedrockProvider::from_config(cfg).await?))
}

#[cfg(not(feature = "bedrock-embeddings"))]
async fn build_bedrock(_cfg: &EmbeddingsConfig) -> Result<Box<dyn EmbeddingProvider>> {
    Err(IndexError::Unsupported(
        "this build has no Bedrock embedding support; rebuild with the 'bedrock-embeddings' feature".into(),
    ))
}

#[cfg(feature = "local-embeddings")]
async fn build_local(cfg: &EmbeddingsConfig) -> Result<Box<dyn EmbeddingProvider>> {
    Ok(Box::new(local::LocalProvider::load(cfg).await?))
}

#[cfg(not(feature = "local-embeddings"))]
async fn build_local(_cfg: &EmbeddingsConfig) -> Result<Box<dyn EmbeddingProvider>> {
    Err(IndexError::Unsupported(
        "this build has no local embedding support; rebuild with the 'local-embeddings' feature or configure an 'openai-compatible' provider".into(),
    ))
}

/// The outcome of pre-fetching the local model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDownload {
    /// The on-disk model directory.
    pub path: PathBuf,
    /// The total size of the fetched model files in bytes.
    pub bytes: u64,
}

/// Pre-fetch the local embedding model into the cache, for offline or CI use.
/// Errors (including "built without local support") are returned so the CLI can
/// exit non-zero.
pub async fn download_local_model(cfg: &EmbeddingsConfig) -> Result<ModelDownload> {
    #[cfg(feature = "local-embeddings")]
    {
        local::download(cfg).await
    }
    #[cfg(not(feature = "local-embeddings"))]
    {
        let _ = cfg;
        Err(IndexError::Unsupported(
            "this build has no local embedding support; rebuild with the 'local-embeddings' feature".into(),
        ))
    }
}

/// Fetch the pinned commit of the configured local model in the background,
/// quietly: no first-use notice and no progress line, because the caller is
/// a daemon already serving on an older cached snapshot. The running process
/// keeps the snapshot it loaded; the next start picks the pinned one up.
pub async fn update_local_model(cfg: &EmbeddingsConfig) -> Result<ModelDownload> {
    #[cfg(feature = "local-embeddings")]
    {
        local::update(cfg).await
    }
    #[cfg(not(feature = "local-embeddings"))]
    {
        let _ = cfg;
        Err(IndexError::Unsupported(
            "this build has no local embedding support; rebuild with the 'local-embeddings' feature".into(),
        ))
    }
}

/// The outcome of an embedding pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmbedReport {
    /// Chunks embedded in this pass.
    pub chunks: usize,
    /// Provider calls made.
    pub batches: usize,
}

/// Order jobs ascending by estimated token count before batching.
///
/// The local tokenizer pads every batch to its longest member
/// (`PaddingStrategy::BatchLongest`), so a batch that mixes one long chunk into
/// fifteen short ones pays the long sequence's cost sixteen times over. Sorting
/// first makes batches length-homogeneous and cuts that padding waste on full
/// passes. Correctness never depends on batch order: each vector is written
/// back against its own `chunk_id`. The sort is stable so equal-length jobs
/// keep the order the store returned them in.
pub fn order_jobs_for_batching(jobs: &mut [ChunkJob]) {
    // Cache each job's token estimate so the counter runs once per job rather
    // than once per comparison; the sort stays stable so equal-length jobs keep
    // the store's order.
    jobs.sort_by_cached_key(|job| estimate_tokens(&job.text));
}

/// Embed every chunk that needs it for the active provider's model, in batches,
/// writing the vectors back through the store. `progress` is called after each
/// batch with `(done, total)`, where `total` is every chunk pulled so far: the
/// backlog is paged, so the final call reports the true total and the earlier
/// ones a lower bound.
///
/// A batch the provider rejects is logged and skipped, not fatal: its chunks
/// keep no embedding and stay in the backlog for a later pass, so one poisoned
/// batch cannot starve everything queued behind it. Only store errors abort.
///
/// This is the synchronous fill used by `sync --embed` and `reindex --embed`.
/// The M5 daemon reuses the same batching from its background queue.
pub async fn run_embedding_pass(
    store: &dyn Store,
    provider: &dyn EmbeddingProvider,
    progress: impl FnMut(usize, usize),
) -> Result<EmbedReport> {
    run_embedding_pass_with_page(store, provider, EMBED_PAGE_SIZE, progress).await
}

/// [`run_embedding_pass`] with an explicit backlog page size. Production callers
/// take [`EMBED_PAGE_SIZE`] through the wrapper; the parameter lets a test drive
/// several pages over a small corpus.
pub async fn run_embedding_pass_with_page(
    store: &dyn Store,
    provider: &dyn EmbeddingProvider,
    page_size: usize,
    mut progress: impl FnMut(usize, usize),
) -> Result<EmbedReport> {
    let page_size = page_size.max(1);
    let mut done = 0usize;
    let mut batches = 0usize;
    // Every chunk table in turn, engrams first, each with its own keyset
    // cursor: a cursor is a position in one table's ordering and means
    // nothing in another's.
    for &table in ChunkTable::ALL {
        let mut cursor: Option<(i64, i64)> = None;
        loop {
            // The standalone `sync --embed` / `reindex --embed` fill embeds every
            // domain (`None`); the daemon's background queue scopes its own pass.
            let mut jobs = store
                .chunks_needing_embedding_in(table, provider.model_id(), None, page_size, cursor)
                .await?;
            if jobs.is_empty() {
                break;
            }
            // A short page is the last one. The cursor is taken from the store's
            // ordering, before the length sort reorders the page.
            let last_page = jobs.len() < page_size;
            cursor = jobs.last().map(|j| (j.engram_id, j.seq));
            order_jobs_for_batching(&mut jobs);
            let total = done + jobs.len();

            for batch in jobs.chunks(provider.batch_size().max(1)) {
                let texts: Vec<String> = batch.iter().map(|j| j.text.clone()).collect();
                // A batch the provider cannot handle is logged and skipped, never
                // fatal: its chunks keep no embedding, so they stay in the backlog
                // for a later pass instead of starving every batch behind them.
                let vectors = match provider.embed(&texts).await {
                    Ok(v) if v.len() == batch.len() => v,
                    Ok(v) => {
                        tracing::warn!(
                            chunks = ?batch.iter().map(|j| j.chunk_id).collect::<Vec<_>>(),
                            "skipping an embed batch: the provider returned {} vectors for {} inputs",
                            v.len(),
                            batch.len()
                        );
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!(
                            chunks = ?batch.iter().map(|j| j.chunk_id).collect::<Vec<_>>(),
                            "skipping an embed batch the provider rejected: {e}"
                        );
                        continue;
                    }
                };
                let rows: Vec<EmbeddingRow> = batch
                    .iter()
                    .zip(vectors)
                    .map(|(job, embedding)| EmbeddingRow {
                        chunk_id: job.chunk_id,
                        dims: embedding.len(),
                        embedding,
                    })
                    .collect();
                store
                    .store_embeddings_in(table, &rows, provider.model_id())
                    .await?;
                done += batch.len();
                batches += 1;
                progress(done, total);
            }
            if last_page {
                break;
            }
        }
    }
    Ok(EmbedReport {
        chunks: done,
        batches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(model: &str) -> EmbeddingsConfig {
        EmbeddingsConfig {
            provider: "local".to_string(),
            model: model.to_string(),
            endpoint: None,
            api_key_env: None,
            region: None,
            dimensions: None,
            background_requests_per_minute: None,
            acceleration: Default::default(),
        }
    }

    fn remote_cfg(model: &str) -> EmbeddingsConfig {
        EmbeddingsConfig {
            provider: "openai-compatible".to_string(),
            model: model.to_string(),
            endpoint: Some("https://example.invalid/v1".to_string()),
            api_key_env: None,
            region: None,
            dimensions: None,
            background_requests_per_minute: None,
            acceleration: Default::default(),
        }
    }

    #[tokio::test]
    async fn an_unknown_provider_names_all_three() {
        let mut cfg = cfg("bge-small-en-v1.5");
        cfg.provider = "sagemaker".to_string();
        let err = provider_from_config(&cfg)
            .await
            .err()
            .expect("an unknown provider is refused")
            .to_string();
        assert!(
            err.contains("expected 'local', 'openai-compatible' or 'bedrock'"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_padded_provider_name_is_matched_trimmed() {
        // Load validation trims the name, so the match must too: a padded
        // `openai-compatible` reaches the remote provider, not the unknown arm.
        let mut cfg = remote_cfg("text-embedding-3-small");
        cfg.provider = " openai-compatible ".to_string();
        let provider = provider_from_config(&cfg)
            .await
            .expect("a padded name is known");
        assert_eq!(provider.model_id(), "text-embedding-3-small");
    }

    #[cfg(not(feature = "bedrock-embeddings"))]
    #[tokio::test]
    async fn without_the_feature_bedrock_names_the_feature() {
        let cfg = EmbeddingsConfig {
            provider: "bedrock".into(),
            model: "us.cohere.embed-v4:0".into(),
            endpoint: None,
            api_key_env: None,
            region: Some("us-west-2".into()),
            dimensions: None,
            background_requests_per_minute: None,
            acceleration: Default::default(),
        };
        let err = provider_from_config(&cfg)
            .await
            .err()
            .expect("no Bedrock in this build");
        assert!(matches!(err, IndexError::Unsupported(_)));
        assert!(err.to_string().contains("'bedrock-embeddings'"), "{err}");
    }

    #[test]
    fn a_bedrock_model_id_carries_its_dimension() {
        let mut cfg = EmbeddingsConfig {
            provider: "bedrock".into(),
            model: "us.cohere.embed-v4:0".into(),
            endpoint: None,
            api_key_env: None,
            region: Some("us-west-2".into()),
            dimensions: None,
            background_requests_per_minute: None,
            acceleration: Default::default(),
        };
        assert_eq!(configured_model_id(Some(&cfg)), "us.cohere.embed-v4:0@1024");
        cfg.dimensions = Some(512);
        assert_eq!(configured_model_id(Some(&cfg)), "us.cohere.embed-v4:0@512");
        assert_eq!(bedrock_dimensions(&cfg), 512);
        cfg.model = "  us.cohere.embed-v4:0 ".into();
        assert_eq!(configured_model_id(Some(&cfg)), "us.cohere.embed-v4:0@512");
    }

    #[test]
    fn an_openai_compatible_model_id_ignores_dimensions() {
        let mut cfg = remote_cfg("text-embedding-3-small");
        cfg.dimensions = Some(512);
        assert_eq!(configured_model_id(Some(&cfg)), "text-embedding-3-small");
    }

    #[test]
    fn a_configured_model_the_table_knows_resolves_to_its_canonical_id() {
        // The three spellings of one model. Each has to key vectors the same
        // way, because the id the config implies is what the daemon stores
        // against every vector while the provider reports the table's id.
        for spelling in [
            "bge-small-en-v1.5",
            "BAAI/bge-small-en-v1.5",
            "  BAAI/bge-small-en-v1.5  ",
        ] {
            assert_eq!(
                configured_model_id(Some(&cfg(spelling))),
                "bge-small-en-v1.5",
                "{spelling}"
            );
        }
    }

    #[test]
    fn a_model_the_table_does_not_know_is_passed_through_unchanged() {
        // An openai-compatible endpoint names its own ids, and nothing here
        // knows better than the config what one of those means.
        assert_eq!(
            configured_model_id(Some(&cfg("text-embedding-3-small"))),
            "text-embedding-3-small"
        );
    }

    #[test]
    fn a_remote_model_keeps_its_raw_id_even_when_the_table_knows_it() {
        // An endpoint may well serve one of the models the table knows, under
        // the repo id that endpoint names it by. `RemoteProvider::model_id`
        // echoes the configured string, so canonicalizing it here would key
        // the vectors one way in the daemon and another in `sync --embed`.
        assert_eq!(
            configured_model_id(Some(&remote_cfg("BAAI/bge-small-en-v1.5"))),
            "BAAI/bge-small-en-v1.5"
        );
    }

    #[test]
    fn no_model_and_a_blank_model_both_mean_the_default() {
        assert_eq!(configured_model_id(None), DEFAULT_MODEL_ID);
        assert_eq!(configured_model_id(Some(&cfg("   "))), DEFAULT_MODEL_ID);
    }
}
