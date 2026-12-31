//! The local NLI scorer: one checkpoint from [`super::models`] via candle,
//! always in F32. mDeBERTa overflows in F16, so an F16 or BF16 file is upcast
//! on load and no NLI model ever runs in half precision. The files are
//! fetched into the same cache as the embedding model through `crate::hub`,
//! with the same first-use notice and progress line, and a load failure from a
//! corrupt cache removes the failed snapshot and fetches once more.
//!
//! The device is the embedding model's pick ([`crate::device`]): a graphics
//! card through ONNX Runtime when the optional GPU add-on for Windows is
//! installed, the Metal GPU of an Apple Silicon Mac when the checkpoint builds
//! there and scores a warm-up pair, the CPU otherwise. A GPU error or panic
//! only falls back to the CPU, so the self-heal above runs on a CPU failure
//! alone and never removes a good snapshot because of the GPU. A GPU that
//! fails after the load moves the checkpoint to the CPU for the rest of the
//! process ([`ModelSlot`]): the failed batch is scored again there, so the
//! pass completes instead of parking its pairs. A load on a card never opened
//! the weights that the CPU reads, so damaged ones are downloaded again once
//! at that moment.
//!
//! candle's `DebertaV2SeqClassificationModel` reads `pooler.dense` and
//! `classifier` through `vb.root()`, so it is handed `vb.pp("deberta")`. The
//! pair template is the tokenizer's own post-processor (`[CLS] a [SEP] b
//! [SEP]`), and the pad id is the checkpoint's.
//!
//! Shutdown: the fetch is an async future a caller can stop awaiting, but
//! hf-xet runs parts of a download as `spawn_blocking` tasks on the calling
//! runtime, and the weight load here is one more. A runtime drop waits for
//! every such task, so a process that owns the index must never end by
//! dropping its runtime while a load is in flight: the daemon leaves through
//! `std::process::exit` (its `Departure`), which waits for none of them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::debertav2::{
    Config as DebertaConfig, DebertaV2SeqClassificationModel,
};
use crystalline_core::config;
use hf_hub::HFClient;
use tokenizers::{
    Encoding, PaddingDirection, PaddingParams, PaddingStrategy, Tokenizer, TruncationParams,
    TruncationStrategy,
};

use super::models::NliModel;
#[cfg(test)]
use super::models::{NliProfile, nli_model};
use super::{ContradictionScorer, MAX_LINE_TOKENS, contradiction_index};
use crate::device::{
    CONTRADICTION_MODEL, Candidate, CpuReason, DeviceReport, Engine, ModelSlot, candle_candidate,
    load_on_best,
};
use crate::embed::models::{note_loaded_snapshot, remove_failed_snapshot};
use crate::error::{IndexError, Result};
use crate::heal::{Heal, build_or_heal};
use crate::hub::{
    HubFiles, HubLimits, HubRepo, cache_client, ensure_files_with, models_cache_dir, pad_id, read,
};

/// Two lines of [`MAX_LINE_TOKENS`] plus the separators fit this window.
const MAX_PAIR_TOKENS: usize = 512;

/// The character cut applied to a line before it is tokenized at all. The
/// tokenizer materializes the whole `Encoding` (tens of bytes per token)
/// before any truncation, so an uncut megabyte line would cost memory in
/// proportion to its length (the 70 GB spike). Sixteen characters per token
/// is far past any real ratio (sentencepiece pieces are at most 16
/// characters), so this never changes where the token cut lands on a line a
/// person wrote; it only bounds a pathological one. `evals/nli/parity.py`
/// applies the same cut.
const MAX_LINE_CHARS: usize = MAX_LINE_TOKENS * 16;

/// A loaded NLI checkpoint, on the device its [`ModelSlot`] holds it on.
pub struct LocalNli {
    model: &'static NliModel,
    slot: ModelSlot<Loaded>,
}

/// The checkpoint built on one device: what the slot holds and rebuilds.
struct Loaded {
    head: Head,
    tokenizer: Tokenizer,
    contradiction: usize,
}

/// The two ways to run the checkpoint.
enum Head {
    /// With candle, on the device its tensors are on.
    Candle(Box<DebertaV2SeqClassificationModel>, Device),
    /// Through ONNX Runtime.
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
    Onnx(Box<dyn crate::onnx::gpu::TokenModel>, onnx::Way),
}

fn hub_repo(model: &'static NliModel) -> HubRepo<'static> {
    HubRepo {
        repo: model.repo,
        revision: model.revision,
        files: model.files,
        download_mb: model.download_mb,
        what: "contradiction model",
    }
}

/// `hub.rs` is shared with the embedding loader and labels its own errors
/// `Embedding`, correctly, for that path. The contradiction loader relabels
/// them here rather than in `hub.rs`, so a download or cache-dir failure
/// while loading an NLI model never renders as "embedding error" in status or
/// doctor; the text underneath already names "contradiction model" and its
/// repository (`hub_repo`'s `what`), so nothing is lost by the rename.
///
/// Everything that comes out of the cache directory lookup and the fetch is
/// download-class, [`IndexError::NliFetch`], which the daemon tries again
/// later on its own; only a build error blocks the model until the setting
/// changes.
fn as_fetch(e: IndexError) -> IndexError {
    match e {
        IndexError::Embedding(m) | IndexError::Nli(m) | IndexError::NliFetch(m) => {
            IndexError::NliFetch(m)
        }
        other => IndexError::NliFetch(other.to_string()),
    }
}

/// Fetches the checkpoint's own files, see [`super::download_model`].
pub(super) async fn download(cache_dir: &Path, model: &'static NliModel) -> Result<()> {
    crate::hub::ensure_files(cache_dir, &hub_repo(model), true)
        .await
        .map(drop)
        .map_err(as_fetch)
}

impl LocalNli {
    /// Load `model` at its pinned commit, downloading on first use. The
    /// fetch is awaited; the weight load runs on a blocking thread.
    ///
    /// A build failure self-heals once the way the embedding model's pinned
    /// path does ([`remove_failed_snapshot`]): only the pinned snapshot that
    /// failed goes, and in a `CRYSTALLINE_MODELS_DIR` only its directory,
    /// never a blob, a ref or another snapshot. Unlike the embedding model
    /// there is no start on an older snapshot: no released build ever fetched
    /// another commit of an NLI checkpoint, so there is nothing to fall back
    /// to and nothing to settle.
    pub async fn load(model: &'static NliModel) -> Result<LocalNli> {
        let cache_dir = models_cache_dir().map_err(as_fetch)?;
        let client = cache_client(&cache_dir).map_err(as_fetch)?;
        LocalNli::load_with(&client, &cache_dir, model).await
    }

    /// [`LocalNli::load`] on a given client, so a test can point the network
    /// side at a listener it controls.
    async fn load_with(
        client: &HFClient,
        cache_dir: &Path,
        model: &'static NliModel,
    ) -> Result<LocalNli> {
        let fetch = || async {
            let limits = HubLimits::default();
            let files = ensure_files_with(client, cache_dir, &hub_repo(model), true, &limits)
                .await
                .map_err(as_fetch)?;
            let snapshot = files.snapshot_dir().map_err(as_fetch)?;
            Ok((files, snapshot))
        };
        // One more download for each load, here or when a card fails later.
        let later = &Arc::new(Heal::new(client, cache_dir));
        let build = |(files, snapshot): (HubFiles, PathBuf)| async move {
            let nli = build_on_blocking(files, model, Some(later.clone())).await?;
            note_loaded_snapshot(&snapshot);
            Ok(nli)
        };
        let heal = || {
            later.used();
            remove_failed_snapshot(
                cache_dir,
                &model.pinned(),
                config::models_dir_is_user_provided(),
            )
        };
        load_healing(fetch, build, heal).await
    }

    /// The token ids each `(premise, hypothesis)` pair runs as, padding
    /// removed: both lines cut, the pair template applied. The parity test
    /// compares these against Python before it compares logits, so a miss
    /// says whether the tokenizer or the model is at fault.
    pub fn pair_ids(&self, pairs: &[(String, String)]) -> Result<Vec<Vec<u32>>> {
        self.slot.run(|loaded| loaded.pair_ids(pairs))
    }

    /// The raw classifier logits of each `(premise, hypothesis)` pair, as one
    /// padded batch. What the parity test compares against Python; the scorer
    /// takes the softmax of these. A GPU failure moves the checkpoint to the
    /// CPU and runs the batch again there.
    pub fn logits(&self, pairs: &[(String, String)]) -> Result<Vec<Vec<f32>>> {
        self.slot.run(|loaded| loaded.logits(pairs))
    }

    /// Make the next `calls` scoring calls on the GPU fail as if the GPU had
    /// ([`ModelSlot::inject_runtime_failure`]): the seam the real-model check
    /// of the runtime fallback drives. A checkpoint on the CPU ignores it.
    #[doc(hidden)]
    pub fn inject_runtime_failure(&self, calls: usize) {
        self.slot.inject_runtime_failure(calls);
    }
}

impl Loaded {
    fn pair_ids(&self, pairs: &[(String, String)]) -> Result<Vec<Vec<u32>>> {
        if pairs.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .encode(pairs)?
            .iter()
            .map(|enc| {
                enc.get_ids()
                    .iter()
                    .zip(enc.get_attention_mask())
                    .filter(|(_, m)| **m == 1)
                    .map(|(id, _)| *id)
                    .collect()
            })
            .collect())
    }

    /// Cut both lines of every pair and encode the batch, padded to its
    /// longest pair.
    fn encode(&self, pairs: &[(String, String)]) -> Result<Vec<tokenizers::Encoding>> {
        let mut inputs = Vec::with_capacity(pairs.len());
        for (premise, hypothesis) in pairs {
            inputs.push((
                cap_line(&self.tokenizer, premise)?,
                cap_line(&self.tokenizer, hypothesis)?,
            ));
        }
        self.tokenizer
            .encode_batch(inputs, true)
            .map_err(|e| IndexError::Nli(format!("tokenizing: {e}")))
    }

    /// The raw classifier logits of each pair on this device.
    fn logits(&self, pairs: &[(String, String)]) -> Result<Vec<Vec<f32>>> {
        if pairs.is_empty() {
            return Ok(Vec::new());
        }
        let encodings = self.encode(pairs)?;
        match &self.head {
            Head::Candle(model, device) => candle_logits(model, device, &encodings)
                .map_err(|e| IndexError::Nli(format!("inference: {e}"))),
            #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
            Head::Onnx(model, way) => {
                onnx::logits(model.as_ref(), *way, &encodings, self.contradiction)
                    .map_err(|e| IndexError::Nli(format!("inference: {e}")))
            }
        }
    }
}

/// The ids, the token types and the mask of these `rows`, each cut to its
/// first `len` positions, one row after the other. The padding is on the
/// right, so that is the row and the padding it needs.
fn lists<'a>(
    encodings: &'a [Encoding],
    rows: impl IntoIterator<Item = usize>,
    len: usize,
) -> [Vec<u32>; 3] {
    let mut lists = [const { Vec::new() }; 3];
    for row in rows {
        let row: &'a Encoding = &encodings[row];
        let parts = [row.get_ids(), row.get_type_ids(), row.get_attention_mask()];
        for (list, part) in lists.iter_mut().zip(parts) {
            list.extend_from_slice(&part[..len]);
        }
    }
    lists
}

/// The logits of the whole batch in one pass with candle.
fn candle_logits(
    model: &DebertaV2SeqClassificationModel,
    device: &Device,
    encodings: &[Encoding],
) -> candle_core::Result<Vec<Vec<f32>>> {
    let len = encodings.first().map_or(0, Encoding::len);
    let shape = (encodings.len(), len);
    let [ids, types, mask] = lists(encodings, 0..encodings.len(), len);
    let input_ids = Tensor::from_vec(ids, shape, device)?;
    let attention = Tensor::from_vec(mask, shape, device)?;
    // DebertaV2Model's own default mask is I64 and its token types U32, so
    // these are the dtypes it expects.
    let token_types = Tensor::from_vec(types, shape, device)?;
    let attention = attention.to_dtype(DType::I64)?;
    let logits = model.forward(&input_ids, Some(token_types), Some(attention))?;
    logits.to_vec2::<f32>()
}

impl ContradictionScorer for LocalNli {
    fn score(&self, pairs: &[(String, String)]) -> Result<Vec<f32>> {
        self.slot.run(|loaded| {
            Ok(loaded
                .logits(pairs)?
                .iter()
                .map(|row| softmax_at(row, loaded.contradiction))
                .collect())
        })
    }

    fn model_repo(&self) -> &str {
        self.model.repo
    }

    fn device(&self) -> Option<DeviceReport> {
        Some(self.slot.report())
    }
}

/// Fetch, then build; when the build fails, `heal` (remove the failed
/// snapshot), fetch again and build once more. A fetch error is returned as
/// it is and heals nothing. A GPU failure never reaches `heal` either:
/// [`build_on_blocking`] falls back to the CPU inside the build, so only the
/// CPU's error counts as a broken snapshot.
async fn load_healing<Files, T, FetchFut, BuildFut>(
    fetch: impl Fn() -> FetchFut,
    build: impl Fn(Files) -> BuildFut,
    heal: impl FnOnce(),
) -> Result<T>
where
    FetchFut: std::future::Future<Output = Result<Files>>,
    BuildFut: std::future::Future<Output = Result<T>>,
{
    match build(fetch().await?).await {
        Ok(loaded) => Ok(loaded),
        Err(first) => {
            tracing::warn!(
                error = %first,
                "the contradiction model failed to load; downloading it again once"
            );
            heal();
            build(fetch().await?).await
        }
    }
}

/// The checks a build makes that need no device: `config.json` parses, names
/// this model and carries an `id2label` with a contradiction row. A cache
/// that holds the wrong files, or files that are not a model at all, fails
/// here, before a GPU is opened for it. Answers the config text, so every
/// build of this load reads the file once.
fn check_files(files: &HubFiles, model: &NliModel) -> Result<String> {
    let config_text = read(files.config()?)?;
    let raw: serde_json::Value = serde_json::from_str(&config_text)
        .map_err(|e| IndexError::Nli(format!("parsing config.json: {e}")))?;
    check_model_type(&raw, model)?;
    contradiction_index(&id2label(&raw)?)?;
    Ok(config_text)
}

/// The checkpoint built on a blocking thread, on the best device that builds
/// it: a graphics card through the GPU add-on when it gives the reference
/// logits, then ONNX Runtime from the add-on on the CPU when it gives them,
/// then the GPU that is built in when it scores [`warm_up`], then candle on the
/// CPU. The error this returns is always the CPU's.
///
/// The slot keeps the files to build the checkpoint once more on the CPU when
/// the GPU fails after this load; that rebuild runs no warm-up. With `heal` it
/// may download the files again once, see [`rebuild`].
async fn build_on_blocking(
    files: HubFiles,
    model: &'static NliModel,
    heal: Option<Arc<Heal>>,
) -> Result<LocalNli> {
    tokio::task::spawn_blocking(move || {
        let config_text = check_files(&files, model)?;
        let build = |device: &Device| build(&files, &config_text, device);
        let candle = candle_candidate(CONTRADICTION_MODEL, &build);
        let last = || build(&Device::Cpu);
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
        let loaded = onnx::load(
            CONTRADICTION_MODEL,
            crate::onnx::runtime::for_a_load,
            &crate::onnx::gpu::CARD_GATE,
            onnx::Source {
                files: &files,
                config_text: &config_text,
                model,
                on_card: onnx::nli_on_card(),
                reference: &|| crate::onnx::parity::contradiction_reference(),
            },
            candle,
            last,
        );
        #[cfg(not(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")))]
        let loaded = first_that_works(CONTRADICTION_MODEL, candle, last);
        let (loaded, report) = loaded?;
        // Only a daemon gets this far, and its add-on works now.
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
        if report.engine == Engine::OnnxRuntime {
            crate::onnx::remove_older_add_ons();
        }
        let slot = slot(
            CONTRADICTION_MODEL,
            loaded,
            report,
            files,
            config_text,
            model,
            heal,
        );
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
        let slot = slot.losing(|| {
            crate::onnx::gpu::CARD_GATE.lost();
        });
        Ok(LocalNli { model, slot })
    })
    .await
    .map_err(|e| IndexError::Nli(format!("contradiction model load task failed: {e}")))?
}

/// The loaded checkpoint, with [`rebuild`] for the time when its GPU fails.
fn slot(
    what: &'static str,
    loaded: Loaded,
    report: DeviceReport,
    files: HubFiles,
    config_text: String,
    model: &'static NliModel,
    heal: Option<Arc<Heal>>,
) -> ModelSlot<Loaded> {
    ModelSlot::new(what, loaded, report, IndexError::Nli, move || {
        rebuild(&files, &config_text, model, heal.as_deref())
    })
}

/// The checkpoint on the CPU after its GPU failed. A graphics card has its own
/// file of the model, so nobody may have read these weights yet: with `heal`
/// damaged ones are downloaded again once.
fn rebuild(
    files: &HubFiles,
    config_text: &str,
    model: &'static NliModel,
    heal: Option<&Heal>,
) -> Result<Loaded> {
    build_or_heal(files, &model.pinned(), &hub_repo(model), heal, |files| {
        build(files, config_text, &Device::Cpu)
    })
    .map_err(|error| match error {
        // Only the download says that; see [`as_fetch`].
        IndexError::Embedding(_) => as_fetch(error),
        error => error,
    })
}

/// The checkpoint from the first of these ways that works, or from `last`, and
/// what it runs on. A way works when it scores a pair. The ways through ONNX
/// Runtime have done far more than that before they give the checkpoint out.
fn first_that_works<'a>(
    what: &str,
    ways: impl IntoIterator<Item = std::result::Result<Candidate<'a, Loaded>, CpuReason>>,
    last: impl Fn() -> Result<Loaded>,
) -> Result<(Loaded, DeviceReport)> {
    load_on_best(what, ways.into_iter().collect(), last, |loaded, on| {
        if on.engine == Engine::OnnxRuntime {
            return Ok(());
        }
        warm_up(loaded)
    })
}

/// One pair through the whole scoring path, logits read back to the host, so
/// an op the GPU lacks (the I64 mask cast, a kernel) or an error it reports
/// only at sync surfaces while the CPU is still there to fall back to.
fn warm_up(nli: &Loaded) -> Result<()> {
    nli.logits(&[("warm-up".to_string(), "warm-up".to_string())])
        .map(|_| ())
}

/// The model's tokenizer, set up for [`Loaded::encode`].
fn load_tokenizer(files: &HubFiles, config_text: &str) -> Result<Tokenizer> {
    let mut tokenizer = Tokenizer::from_file(files.tokenizer()?)
        .map_err(|e| IndexError::Nli(format!("loading tokenizer.json: {e}")))?;
    let tokenizer_config_text = match files.tokenizer_config() {
        Some(path) => read(path)?,
        None => "{}".to_string(),
    };
    let pad = pad_id(&tokenizer, &tokenizer_config_text, config_text)?;
    let pad_token = tokenizer.id_to_token(pad).unwrap_or_default();
    // Padding on the right is what lets [`lists`] cut a shorter pass out of
    // the batch.
    tokenizer.with_padding(Some(PaddingParams {
        strategy: PaddingStrategy::BatchLongest,
        direction: PaddingDirection::Right,
        pad_id: pad,
        pad_token,
        ..PaddingParams::default()
    }));
    tokenizer
        .with_truncation(Some(TruncationParams {
            max_length: MAX_PAIR_TOKENS,
            strategy: TruncationStrategy::LongestFirst,
            ..TruncationParams::default()
        }))
        .map_err(|e| IndexError::Nli(format!("configuring truncation: {e}")))?;
    Ok(tokenizer)
}

/// The row of the contradiction label, from the `config.json` that
/// [`check_files`] already read and checked.
fn contradiction_row(config_text: &str) -> Result<usize> {
    let raw: serde_json::Value = serde_json::from_str(config_text)
        .map_err(|e| IndexError::Nli(format!("parsing config.json: {e}")))?;
    contradiction_index(&id2label(&raw)?)
}

/// Build the checkpoint with candle on `device` from `config_text`, the
/// `config.json` [`check_files`] already read and checked.
fn build(files: &HubFiles, config_text: &str, device: &Device) -> Result<Loaded> {
    let contradiction = contradiction_row(config_text)?;
    let tokenizer = load_tokenizer(files, config_text)?;
    // Safety: a freshly verified download on the standard candle mmap path.
    // DType::F32 upcasts an F16 or BF16 file; nothing here runs in F16.
    let vb = unsafe {
        VarBuilder::from_mmaped_safetensors(
            std::slice::from_ref(files.weights()?),
            DType::F32,
            device,
        )
        .map_err(|e| IndexError::Nli(format!("loading weights: {e}")))?
    };
    let build_error = |e: candle_core::Error| IndexError::Nli(format!("building model: {e}"));
    let config: DebertaConfig = serde_json::from_str(config_text)
        .map_err(|e| IndexError::Nli(format!("parsing config.json: {e}")))?;
    let model = DebertaV2SeqClassificationModel::load(vb.pp("deberta"), &config, None)
        .map_err(build_error)?;
    Ok(Loaded {
        head: Head::Candle(Box::new(model), device.clone()),
        tokenizer,
        contradiction,
    })
}

/// The checkpoint through ONNX Runtime from the GPU add-on.
#[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
mod onnx {
    use std::cell::OnceCell;

    use super::*;
    use crate::embed::OnnxFile;
    use crate::embed::local::plan_passes;
    use crate::embed::onnx_file::onnx_file;
    use crate::onnx::candidate::Wanted;
    use crate::onnx::card::CONTRADICTION_CARD_MEMORY_MB;
    use crate::onnx::gpu::{AddOn, Checked, Gate, TokenModel};
    use crate::onnx::parity::{Pair, largest_logit_difference, wrong_logits};
    use crate::onnx::turns::{CARD_TURNS, CPU_TURNS, PATIENCE, Turns};

    /// Whether the model asks for the graphics card when nobody says
    /// otherwise. A real card scored 173 to 177 pairs a second, 3.9 times what
    /// the CPU beside it did.
    pub(crate) const NLI_ON_CARD_DEFAULT: bool = true;

    /// For testers: `1` or `0` wins over [`NLI_ON_CARD_DEFAULT`]. Not for
    /// users, so no document names it.
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
    const NLI_ON_CARD_ENV: &str = "CRYSTALLINE_NLI_ON_CARD";

    /// Whether the model asks for the graphics card.
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
    pub(crate) fn nli_on_card() -> bool {
        on_card(std::env::var(NLI_ON_CARD_ENV).ok().as_deref())
    }

    /// [`nli_on_card`] for this value of the variable.
    pub(super) fn on_card(value: Option<&str>) -> bool {
        match value.map(str::trim) {
            Some("1") => true,
            Some("0") => false,
            _ => NLI_ON_CARD_DEFAULT,
        }
    }

    /// How much one pass may hold, in rows times the square of the
    /// padded length: two of the longest pairs, or a whole batch of 16 pairs
    /// up to 181 tokens. On the CPU that keeps the memory of a pass small and
    /// pads less. On a card it also keeps a pass short: Windows resets a driver whose card is busy with one
    /// job for two seconds, and the whole process can end with it.
    ///
    /// The largest pass has 16 x 181 = 2,896 padded tokens. The measured
    /// rounds held a batch of 16 x 268 = 4,288, 1.5 times as many, and a whole
    /// round of 20 batches took about 1.8 s, so such a pass takes less than
    /// that. One job for the card is far shorter than a pass: the plug-in
    /// submits its work after at most 16 dispatches
    /// (`max_num_pending_dispatches_`). Lines are short, so most batches stay
    /// whole.
    pub(super) const PASS_BUDGET: usize = 2 * MAX_PAIR_TOKENS * MAX_PAIR_TOKENS;

    /// What depends on where ONNX Runtime runs the checkpoint.
    #[derive(Clone, Copy)]
    pub(super) struct Way {
        /// What it is called in a reason.
        pub(super) engine: &'static str,
        /// How much one pass may hold, see [`PASS_BUDGET`].
        pub(super) pass_budget: usize,
        /// Whether the model is on the card, see [`Way::turns`].
        pub(super) shares_card: bool,
    }

    impl Way {
        /// Where a pass lets others go first: every embedding call on the
        /// card, and a search on the CPU.
        fn turns(self) -> &'static Turns {
            if self.shares_card {
                &CARD_TURNS
            } else {
                &CPU_TURNS
            }
        }
    }

    /// On a graphics card.
    pub(super) const ON_CARD: Way = Way {
        engine: "webgpu",
        pass_budget: PASS_BUDGET,
        shares_card: true,
    };

    /// On the CPU.
    pub(super) const ON_CPU: Way = Way {
        engine: "onnx runtime",
        pass_budget: PASS_BUDGET,
        shares_card: false,
    };

    /// What a build of the checkpoint reads.
    #[derive(Clone, Copy)]
    pub(super) struct Source<'a> {
        pub(super) files: &'a HubFiles,
        pub(super) config_text: &'a str,
        pub(super) model: &'a NliModel,
        /// Whether to ask for the card at all, see [`nli_on_card`].
        pub(super) on_card: bool,
        /// What the model must give through ONNX Runtime. Read only for a
        /// session there.
        pub(super) reference: &'a dyn Fn() -> &'a [Pair],
    }

    /// [`first_that_works`] with the ways through the add-on before `candle`:
    /// the graphics card, then the CPU.
    pub(super) fn load<'a>(
        what: &'a str,
        addon: impl FnOnce() -> std::result::Result<&'a dyn AddOn, CpuReason>,
        gate: &'a Gate,
        source: Source<'a>,
        candle: Option<std::result::Result<Candidate<'a, Loaded>, CpuReason>>,
        last: impl Fn() -> Result<Loaded>,
    ) -> Result<(Loaded, DeviceReport)> {
        let Some(onnx) = &source.model.onnx else {
            return first_that_works(what, candle, last);
        };
        let addon = crate::onnx::candidate::asked(addon);
        // Read once, however many ways need it: it has 1.1 GB.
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

    /// The checkpoint on the graphics card, or why there is no way to it, see
    /// [`candidate`](crate::onnx::candidate::candidate). Nothing at all, no
    /// reason either, when it is not to ask for the card: that is no fault.
    pub(super) fn card<'a>(
        what: &'a str,
        addon: impl FnOnce() -> std::result::Result<&'a dyn AddOn, CpuReason>,
        gate: &'a Gate,
        source: Source<'a>,
        file: impl FnOnce(&OnnxFile) -> std::result::Result<PathBuf, CpuReason>,
    ) -> Option<std::result::Result<Candidate<'a, Loaded>, CpuReason>> {
        let onnx = source.model.onnx.as_ref().filter(|_| source.on_card)?;
        let wanted = Wanted {
            what,
            need_mb: CONTRADICTION_CARD_MEMORY_MB,
            file: || file(onnx),
        };
        crate::onnx::candidate::candidate(wanted, addon, gate, move |session| {
            check(session, source, ON_CARD)
        })
    }

    /// The checkpoint with this session, after it scored the reference pairs.
    fn check(
        session: Box<dyn TokenModel>,
        source: Source<'_>,
        way: Way,
    ) -> Result<Checked<Loaded>> {
        let loaded = Loaded {
            head: Head::Onnx(session, way),
            tokenizer: load_tokenizer(source.files, source.config_text)?,
            contradiction: contradiction_row(source.config_text)?,
        };
        let reference = (source.reference)();
        let pairs: Vec<(String, String)> = reference
            .iter()
            .map(|pair| (pair.premise.clone(), pair.hypothesis.clone()))
            .collect();
        let logits = loaded.logits(&pairs)?;
        let score = |row: &[f32]| softmax_at(row, loaded.contradiction);
        Ok(Checked {
            difference: largest_logit_difference(&logits, reference),
            wrong: wrong_logits(
                way.engine,
                &logits,
                reference,
                score,
                source.model.threshold,
            ),
            model: loaded,
        })
    }

    /// The logits of a batch, in passes that each stay under the budget of
    /// `way`. A batch that fits goes as candle gets it.
    pub(super) fn logits(
        model: &dyn TokenModel,
        way: Way,
        encodings: &[Encoding],
        contradiction: usize,
    ) -> std::result::Result<Vec<Vec<f32>>, String> {
        let lengths: Vec<usize> = encodings
            .iter()
            .map(|e| e.get_attention_mask().iter().filter(|&&m| m != 0).count())
            .collect();
        let mut logits = vec![Vec::new(); encodings.len()];
        for mut rows in plan_passes(&lengths, way.pass_budget) {
            way.turns().wait(PATIENCE);
            rows.sort_unstable();
            let len = rows.iter().map(|&row| lengths[row]).max().unwrap_or(0);
            let [ids, types, mask] = lists(encodings, rows.iter().copied(), len)
                .map(|list| list.into_iter().map(i64::from).collect::<Vec<_>>());
            let (shape, numbers) = model.run(&ids, &mask, Some(&types), rows.len(), len)?;
            let labels = match shape[..] {
                [batch, labels]
                    if batch == rows.len()
                        && labels > contradiction
                        && numbers.len() == batch * labels =>
                {
                    labels
                }
                _ => {
                    return Err(format!(
                        "the output has the shape {shape:?} for {} rows",
                        rows.len()
                    ));
                }
            };
            // What is no number is an error, so that the model leaves the card
            // and no such score is stored.
            if !numbers.iter().all(|number| number.is_finite()) {
                return Err("the output holds what is no number".to_string());
            }
            // The plug-in only writes down that the card ran out of memory,
            // and gives out whatever is in the buffer.
            if numbers.iter().all(|number| *number == numbers[0]) {
                return Err("the output holds one number everywhere".to_string());
            }
            for (row, numbers) in rows.into_iter().zip(numbers.chunks_exact(labels)) {
                logits[row] = numbers.to_vec();
            }
        }
        Ok(logits)
    }
}

/// The `model_type` in `config.json` must be the table entry's, so a cache
/// holding another model's files fails here by name.
fn check_model_type(config: &serde_json::Value, model: &NliModel) -> Result<()> {
    let want = model.model_type;
    match config.get("model_type").and_then(|v| v.as_str()) {
        Some(found) if found == want => Ok(()),
        found => Err(IndexError::Nli(format!(
            "the cached config.json for {} declares model_type {found:?}, expected \"{want}\"; the model cache holds the wrong files",
            model.repo
        ))),
    }
}

/// `config.json`'s `id2label`, keys parsed to row indices, which candle's
/// DeBERTa config does not carry.
fn id2label(config: &serde_json::Value) -> Result<BTreeMap<u32, String>> {
    let map = config
        .get("id2label")
        .and_then(|v| v.as_object())
        .ok_or_else(|| {
            IndexError::Invalid("the checkpoint's config.json carries no id2label".to_string())
        })?;
    map.iter()
        .map(|(k, v)| {
            let index = k.parse::<u32>().map_err(|_| {
                IndexError::Invalid(format!("id2label key '{k}' is not a row index"))
            })?;
            let label = v.as_str().ok_or_else(|| {
                IndexError::Invalid(format!("id2label entry {k} is not a string"))
            })?;
            Ok((index, label.to_string()))
        })
        .collect()
}

/// The first [`MAX_LINE_CHARS`] characters of `text`, on a char boundary: the
/// bound applied before the tokenizer sees a line at all.
fn precut(text: &str) -> &str {
    match text.char_indices().nth(MAX_LINE_CHARS) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

/// Cut a line to [`MAX_LINE_TOKENS`] of the model's own tokens, on a token
/// and char boundary, so `LongestFirst` truncation of the pair has nothing to
/// do and neither side eats the other's half of the window. The line is cut
/// to [`MAX_LINE_CHARS`] characters first, so the tokenizer never encodes an
/// unbounded text.
fn cap_line(tokenizer: &Tokenizer, text: &str) -> Result<String> {
    let text = precut(text);
    let enc = tokenizer
        .encode(text, false)
        .map_err(|e| IndexError::Nli(format!("tokenizing: {e}")))?;
    if enc.get_ids().len() <= MAX_LINE_TOKENS {
        return Ok(text.to_string());
    }
    let mut end = enc.get_offsets()[MAX_LINE_TOKENS - 1].1.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Ok(text[..end].to_string())
}

/// The softmax of `row` at `index`, shifted by the maximum so large logits do
/// not overflow.
fn softmax_at(row: &[f32], index: usize) -> f32 {
    let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let exps: Vec<f32> = row.iter().map(|x| (x - max).exp()).collect();
    let sum: f32 = exps.iter().sum();
    exps.get(index).copied().unwrap_or(0.0) / sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every file of the checkpoint's snapshot written as the single byte
    /// `x`: a cache that holds no model.
    fn files_that_are_not_a_model(cache: &std::path::Path) -> (&'static NliModel, HubFiles) {
        let model = &crate::nli::models::NLI_MODELS[0];
        let files = HubFiles::from_snapshot(
            cache,
            &hub_repo(model),
            "1111111111111111111111111111111111111111",
        );
        for file in model.files {
            let path = files.get(file).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        (model, files)
    }

    /// Files that are not a model fail before any device is opened, with the
    /// config's own reason: the build never reaches the GPU.
    #[test]
    fn files_that_are_not_a_model_fail_before_a_device_is_opened() {
        let tmp = tempfile::tempdir().unwrap();
        let (model, files) = files_that_are_not_a_model(tmp.path());
        let err = check_files(&files, model).unwrap_err().to_string();
        assert!(err.contains("parsing config.json"), "{err}");
    }

    /// The whole blocking build of files that are not a model fails with the
    /// config's own reason.
    #[tokio::test]
    async fn a_build_of_files_that_are_not_a_model_fails_on_the_config() {
        let tmp = tempfile::tempdir().unwrap();
        let (model, files) = files_that_are_not_a_model(tmp.path());
        let err = build_on_blocking(files, model, None)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("parsing config.json"), "{err}");
    }

    /// A word-level tokenizer built in place: no download, no fixture.
    fn words() -> Tokenizer {
        Tokenizer::from_bytes(
            br#"{"version": "1.0", "truncation": null, "padding": null,
                 "added_tokens": [], "normalizer": null,
                 "pre_tokenizer": {"type": "Whitespace"},
                 "post_processor": null, "decoder": null,
                 "model": {"type": "WordLevel", "unk_token": "[UNK]",
                           "vocab": {"[UNK]": 0, "w": 1, "<pad>": 2}}}"#,
        )
        .unwrap()
    }

    /// M9 of the 0.22 review: a download that sent nothing for the stall
    /// window comes out of `hub.rs` as an `Embedding` error and must reach
    /// the engine as `NliFetch`, which the daemon tries again after its
    /// backoff, never as a build error that blocks the model. The same holds
    /// for the refusal while a dropped download may still be writing.
    #[test]
    fn a_stalled_download_is_a_fetch_error_the_daemon_retries() {
        for message in [
            "downloading model.safetensors for contradiction model a/b: no data arrived for 120 s",
            "downloading model.safetensors for contradiction model a/b: a previous download of model.safetensors may still be running",
        ] {
            match as_fetch(IndexError::Embedding(message.to_string())) {
                IndexError::NliFetch(m) => assert_eq!(m, message),
                other => panic!("not a fetch error: {other:?}"),
            }
        }
    }

    #[test]
    fn a_line_over_254_tokens_is_cut_on_a_token_boundary() {
        let t = words();
        let long = "w ".repeat(300);
        let cut = cap_line(&t, &long).unwrap();
        assert_eq!(cut.split_whitespace().count(), MAX_LINE_TOKENS);
        assert!(
            cut.ends_with('w'),
            "cut after a whole token: {:?}",
            &cut[cut.len() - 3..]
        );
        assert_eq!(
            cap_line(&t, "w w w").unwrap(),
            "w w w",
            "a short line passes untouched"
        );
    }

    /// Lesson 1 (the 70 GB spike): a line is cut by characters before the
    /// tokenizer sees it, so a megabyte line is never encoded whole.
    #[test]
    fn a_megabyte_line_is_cut_by_characters_before_it_is_tokenized() {
        let t = words();
        let megabyte = "w ".repeat(500_000);
        assert_eq!(megabyte.len(), 1_000_000);
        assert_eq!(precut(&megabyte).chars().count(), MAX_LINE_CHARS);
        let cut = cap_line(&t, &megabyte).unwrap();
        assert_eq!(cut.split_whitespace().count(), MAX_LINE_TOKENS);

        // One megabyte word is a single token, so only the character cut can
        // bound it: without it the whole megabyte would come back.
        let one_word = "w".repeat(1_000_000);
        let cut = cap_line(&t, &one_word).unwrap();
        assert_eq!(cut.chars().count(), MAX_LINE_CHARS);

        // The character cut never splits a character and never touches a line
        // a real observation would be.
        let wide = "ü".repeat(MAX_LINE_CHARS + 10);
        assert_eq!(precut(&wide).chars().count(), MAX_LINE_CHARS);
        assert_eq!(precut("Der Build nutzt Node 18"), "Der Build nutzt Node 18");
        const {
            assert!(
                MAX_LINE_CHARS >= MAX_LINE_TOKENS * 8,
                "far past any real chars-per-token ratio"
            )
        };
    }

    #[test]
    fn the_probability_is_the_softmax_at_the_contradiction_row() {
        let p = softmax_at(&[0.0, 0.0, 0.0], 2);
        assert!((p - 1.0 / 3.0).abs() < 1e-6);
        let high = softmax_at(&[-4.0, -2.0, 6.0], 2);
        assert!(high > 0.99, "{high}");
        let stable = softmax_at(&[1000.0, 0.0, 1000.0], 0);
        assert!((stable - 0.5).abs() < 1e-6, "no overflow on large logits");
        // Lesson 20: the rows are a probability distribution.
        let row = [1.25f32, -0.5, 3.0];
        let sum: f32 = (0..row.len()).map(|i| softmax_at(&row, i)).sum();
        assert!((sum - 1.0).abs() < 1e-6, "{sum}");
    }

    #[test]
    fn id2label_and_model_type_come_from_config_json() {
        let deberta = nli_model(NliProfile::Full);
        let raw: serde_json::Value = serde_json::from_str(
            r#"{"model_type": "deberta-v2", "id2label": {"0": "entailment", "1": "neutral", "2": "contradiction"}}"#,
        )
        .unwrap();
        assert!(check_model_type(&raw, deberta).is_ok());
        let labels = id2label(&raw).unwrap();
        assert_eq!(labels.get(&2).map(String::as_str), Some("contradiction"));
        let other: serde_json::Value =
            serde_json::from_str(r#"{"model_type": "xlm-roberta"}"#).unwrap();
        let err = check_model_type(&other, deberta).unwrap_err().to_string();
        assert!(
            err.contains("xlm-roberta") && err.contains("deberta-v2"),
            "{err}"
        );
        let bare: serde_json::Value =
            serde_json::from_str(r#"{"model_type": "deberta-v2"}"#).unwrap();
        assert!(
            id2label(&bare).is_err(),
            "a checkpoint without id2label is refused"
        );
    }

    /// A Task 4 minor, fixed here: an NLI loader failure must never render as
    /// "embedding error" in status or doctor, since the checkpoint is not an
    /// embedding model. `check_model_type`'s refusal, and every error this
    /// file constructs, carry the `Nli` variant instead.
    #[test]
    fn an_nli_failure_is_never_labeled_an_embedding_error() {
        let raw: serde_json::Value =
            serde_json::from_str(r#"{"model_type": "xlm-roberta"}"#).unwrap();
        let err = check_model_type(&raw, nli_model(NliProfile::Full)).unwrap_err();
        assert!(matches!(err, IndexError::Nli(_)), "{err:?}");
        let text = err.to_string();
        assert!(!text.contains("embedding error"), "{text}");
        assert!(text.starts_with("contradiction model error: "), "{text}");
    }

    /// `hub.rs`'s errors stay labeled `Embedding` there (the embedding loader
    /// shares that module), so the NLI loader relabels them at its own call
    /// boundary, as the download-class failure the daemon retries later.
    #[test]
    fn as_fetch_relabels_every_fetch_error_as_a_retryable_nli_error() {
        let hub_err = IndexError::Embedding("downloading model.safetensors: offline".to_string());
        let relabeled = as_fetch(hub_err);
        assert!(matches!(relabeled, IndexError::NliFetch(_)));
        let text = relabeled.to_string();
        assert!(text.contains("offline"), "{text}");
        assert!(text.starts_with("contradiction model error: "), "{text}");

        let io = IndexError::Io {
            path: "/models".to_string(),
            source: std::io::Error::other("read-only file system"),
        };
        let relabeled = as_fetch(io);
        assert!(matches!(relabeled, IndexError::NliFetch(_)));
        assert!(
            relabeled.to_string().contains("read-only file system"),
            "{relabeled}"
        );
    }

    /// The contradiction model's device pick and its self-heal, driven with
    /// the CPU standing in for the GPU (the same seam `crate::device` tests
    /// with): a GPU error or panic falls back to the CPU and never removes the
    /// snapshot; only a CPU failure reaches the self-heal.
    mod device_pick {
        use std::cell::Cell;

        use candle_core::Device;

        use super::super::load_healing;
        use crate::device::{Accelerator, DeviceKind, DeviceReport, load_with};
        use crate::error::{IndexError, Result};

        fn fake_gpu() -> Accelerator {
            Accelerator::Device(Device::Cpu, DeviceKind::Metal)
        }

        /// One load the way `LocalNli::load` runs it: fetch (here nothing),
        /// then the device pick with `build` and `warm`, healing on an error.
        async fn load(
            build: impl Fn(&Device) -> Result<u32>,
            warm: impl Fn(&u32) -> Result<()>,
            heals: &Cell<u32>,
        ) -> Result<(u32, DeviceReport)> {
            load_healing(
                || async { Ok(()) },
                |()| {
                    let picked = load_with("contradiction model", fake_gpu(), &build, &warm);
                    async move { picked }
                },
                || heals.set(heals.get() + 1),
            )
            .await
        }

        #[tokio::test]
        async fn a_gpu_error_falls_back_to_the_cpu_and_never_heals() {
            let (builds, heals) = (Cell::new(0), Cell::new(0));
            let (model, report) = load(
                |_| {
                    builds.set(builds.get() + 1);
                    match builds.get() {
                        1 => Err(IndexError::Nli("building model: no metal kernel".into())),
                        n => Ok(n),
                    }
                },
                |_| Ok(()),
                &heals,
            )
            .await
            .unwrap();
            assert_eq!(model, 2, "built again on the CPU");
            assert_eq!(heals.get(), 0, "a GPU error never removes the snapshot");
            assert_eq!(report.kind, DeviceKind::Cpu);
            let reason = report.fallback().unwrap();
            assert!(reason.starts_with("metal failed: "), "{reason}");
            assert!(reason.contains("no metal kernel"), "{reason}");
        }

        #[tokio::test]
        async fn a_gpu_panic_in_the_build_or_the_warm_up_falls_back_and_never_heals() {
            let (builds, heals) = (Cell::new(0), Cell::new(0));
            let (_, report) = load(
                |_| {
                    builds.set(builds.get() + 1);
                    if builds.get() == 1 {
                        panic!("called `Option::unwrap()` on a `None` value");
                    }
                    Ok(builds.get())
                },
                |_| Ok(()),
                &heals,
            )
            .await
            .unwrap();
            assert_eq!(heals.get(), 0);
            assert!(
                report.fallback().unwrap().starts_with("metal panicked: "),
                "{report}"
            );

            let (builds, heals) = (Cell::new(0), Cell::new(0));
            let (_, report) = load(
                |_| {
                    builds.set(builds.get() + 1);
                    Ok(builds.get())
                },
                |n| {
                    if *n == 1 {
                        panic!("{}", String::from("command buffer lost"));
                    }
                    Ok(())
                },
                &heals,
            )
            .await
            .unwrap();
            assert_eq!(heals.get(), 0);
            assert_eq!(report.kind, DeviceKind::Cpu);
            assert!(
                report.fallback().unwrap().contains("command buffer lost"),
                "{report}"
            );
        }

        #[tokio::test]
        async fn a_working_gpu_is_kept_and_reported() {
            let heals = Cell::new(0);
            let (_, report) = load(|_| Ok(1), |_| Ok(()), &heals).await.unwrap();
            assert_eq!(report, DeviceReport::metal());
            assert_eq!(heals.get(), 0);
        }

        #[tokio::test]
        async fn only_a_cpu_failure_reaches_the_self_heal_once() {
            let (builds, heals) = (Cell::new(0), Cell::new(0));
            let err = load(
                |_| {
                    builds.set(builds.get() + 1);
                    Err(IndexError::Nli(format!(
                        "building model: corrupt weights {}",
                        builds.get()
                    )))
                },
                |_| Ok(()),
                &heals,
            )
            .await
            .unwrap_err();
            assert_eq!(heals.get(), 1, "healed once, after the first CPU failure");
            assert_eq!(builds.get(), 4, "GPU and CPU, twice");
            assert!(err.to_string().contains("corrupt weights 4"), "{err}");
        }

        #[tokio::test]
        async fn a_fetch_error_is_returned_without_a_heal_or_a_build() {
            let (builds, heals) = (Cell::new(0), Cell::new(0));
            let err = load_healing(
                || async { Err::<(), _>(IndexError::NliFetch("offline".into())) },
                |()| {
                    builds.set(builds.get() + 1);
                    async { Ok(()) }
                },
                || heals.set(heals.get() + 1),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, IndexError::NliFetch(_)), "{err:?}");
            assert_eq!((builds.get(), heals.get()), (0, 0));
        }
    }

    /// Review focus 5, the half that runs without a download: the pad id is
    /// what the checkpoint says, here 1, never a default 0.
    #[test]
    fn the_pad_id_is_read_from_the_checkpoint() {
        let t = Tokenizer::from_bytes(
            br#"{"version": "1.0", "truncation": null, "padding": null,
                 "added_tokens": [], "normalizer": null, "pre_tokenizer": null,
                 "post_processor": null, "decoder": null,
                 "model": {"type": "WordLevel", "unk_token": "<unk>",
                           "vocab": {"<s>": 0, "<pad>": 1, "</s>": 2, "<unk>": 3}}}"#,
        )
        .unwrap();
        assert_eq!(
            crate::hub::pad_id(&t, r#"{"pad_token": "<pad>"}"#, r#"{"pad_token_id": 1}"#).unwrap(),
            1
        );
    }

    /// The checkpoint through the GPU add-on, with a stand-in for the add-on
    /// and a small one of these files that candle can load too.
    mod onnx_add_on {
        use std::path::Path;
        use std::sync::atomic::Ordering;
        use std::sync::{Arc, LazyLock};
        use std::time::Instant;

        use candle_core::{DType, Device};
        use candle_nn::VarBuilder;

        use super::super::onnx::{NLI_ON_CARD_DEFAULT, PASS_BUDGET, Source, load, on_card};
        use super::super::{
            DebertaConfig, DebertaV2SeqClassificationModel, Head, Loaded, LocalNli,
            MAX_LINE_TOKENS, MAX_PAIR_TOKENS, build, hub_repo, slot, softmax_at,
        };
        use crate::device::{Candidate, CpuReason, DeviceKind, DeviceReport, Engine, ModelSlot};
        use crate::embed::OnnxFile;
        use crate::embed::local::plan_passes;
        use crate::embed::local::tests::{serving_hub_with, test_client};
        use crate::error::{IndexError, Result};
        use crate::heal::Heal;
        use crate::hub::HubFiles;
        use crate::nli::{ContradictionScorer, NLI_BATCH_SIZE, NLI_MODELS, NliModel};
        use crate::onnx::gpu::tests::{FakeAddOn, Recorder, dedicated};
        use crate::onnx::gpu::{AddOn, Gate, TokenModel};
        use crate::onnx::parity::Pair;
        use crate::onnx::turns::{CARD_TURNS, PATIENCE};

        /// `[CLS] a [SEP] b [SEP]` with the second line's token types at 1,
        /// so a list that is mixed up shows.
        const TOKENIZER: &str = r#"{"version": "1.0", "truncation": null, "padding": null,
            "added_tokens": [], "normalizer": null, "pre_tokenizer": {"type": "WhitespaceSplit"},
            "post_processor": {"type": "TemplateProcessing",
              "single": [{"Sequence": {"id": "A", "type_id": 0}}],
              "pair": [{"Sequence": {"id": "A", "type_id": 0}},
                {"SpecialToken": {"id": "[SEP]", "type_id": 0}},
                {"Sequence": {"id": "B", "type_id": 1}}],
              "special_tokens": {"[SEP]": {"id": "[SEP]", "ids": [5], "tokens": ["[SEP]"]}}},
            "decoder": null, "model": {"type": "WordLevel",
            "vocab": {"[PAD]": 0, "[UNK]": 1, "one": 2, "two": 3, "three": 4, "[SEP]": 5},
            "unk_token": "[UNK]"}}"#;
        const CONFIG: &str = r#"{"model_type": "deberta-v2", "pad_token_id": 0, "vocab_size": 6,
            "hidden_size": 8, "num_hidden_layers": 1, "num_attention_heads": 2,
            "intermediate_size": 16, "hidden_act": "gelu", "hidden_dropout_prob": 0.0,
            "attention_probs_dropout_prob": 0.0, "max_position_embeddings": 512,
            "type_vocab_size": 0, "initializer_range": 0.02, "layer_norm_eps": 1e-7,
            "relative_attention": true, "max_relative_positions": -1,
            "position_biased_input": false, "pos_att_type": ["p2k", "p2q"],
            "position_buckets": 256, "share_att_key": true, "norm_rel_ebd": "layer_norm",
            "pooler_dropout": 0, "pooler_hidden_act": "gelu", "pooler_hidden_size": 8,
            "id2label": {"0": "entailment", "1": "neutral", "2": "contradiction"}}"#;

        /// The model with the letter x as its file for ONNX Runtime.
        static SMALL: NliModel = NliModel {
            onnx: Some(OnnxFile {
                path: "onnx/model.onnx",
                sha256: "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881",
                download_mb: 1,
            }),
            ..NLI_MODELS[0]
        };

        /// Where the files are in a cache at `root`.
        fn files_at(root: &Path) -> HubFiles {
            HubFiles::from_snapshot(root, &hub_repo(&SMALL), SMALL.revision)
        }

        /// The model's files in a cache at `root`, with `onnx` as the content
        /// of the file for ONNX Runtime and random weights.
        fn files(root: &Path, onnx: Option<&str>) -> HubFiles {
            let files = files_at(root);
            let dir = files.snapshot_dir().unwrap();
            std::fs::create_dir_all(dir.join("onnx")).unwrap();
            for (name, content) in [
                ("tokenizer.json", TOKENIZER),
                ("tokenizer_config.json", "{}"),
                ("special_tokens_map.json", "{}"),
                ("config.json", CONFIG),
            ] {
                std::fs::write(dir.join(name), content).unwrap();
            }
            if let Some(content) = onnx {
                std::fs::write(dir.join("onnx/model.onnx"), content).unwrap();
            }
            let weights = candle_nn::VarMap::new();
            let vb = VarBuilder::from_varmap(&weights, DType::F32, &Device::Cpu);
            let config: DebertaConfig = serde_json::from_str(CONFIG).unwrap();
            DebertaV2SeqClassificationModel::load(vb.pp("deberta"), &config, None).unwrap();
            weights.save(files.weights().unwrap()).unwrap();
            files
        }

        fn on_candle(files: &HubFiles) -> Result<Loaded> {
            build(files, CONFIG, &Device::Cpu)
        }

        fn pair(premise: &str, hypothesis: &str) -> (String, String) {
            (premise.to_string(), hypothesis.to_string())
        }

        /// What the stand-in gives: the id of the pair's first word.
        static REFERENCE: LazyLock<[Pair; 2]> = LazyLock::new(|| {
            [("one two", 2.0), ("three", 4.0)].map(|(premise, id)| Pair {
                label: String::new(),
                premise: premise.to_string(),
                hypothesis: "two".to_string(),
                logits: vec![0.0, 0.0, id],
            })
        });

        fn source(files: &HubFiles) -> Source<'_> {
            Source {
                files,
                config_text: CONFIG,
                model: &SMALL,
                on_card: true,
                reference: &|| &*REFERENCE,
            }
        }

        fn addon() -> FakeAddOn {
            FakeAddOn {
                model: Recorder {
                    classifies: true,
                    ..Recorder::default()
                },
                ..FakeAddOn::default()
            }
        }

        /// The whole load as the process does it, with candle on the CPU as
        /// the only other way.
        fn loaded<'a>(
            what: &'a str,
            addon: &'a FakeAddOn,
            gate: &'a Gate,
            source: Source<'a>,
        ) -> (Loaded, DeviceReport) {
            let ready = || Ok(addon as &dyn AddOn);
            load(what, ready, gate, source, None, || on_candle(source.files)).unwrap()
        }

        /// The checkpoint on the stand-in's card, in its slot.
        fn scorer(what: &'static str, addon: &FakeAddOn, gate: &Gate, root: &Path) -> LocalNli {
            let files = files(root, Some("x"));
            let (loaded, report) = loaded(what, addon, gate, source(&files));
            assert_eq!(report, DeviceReport::webgpu("Big Card"));
            LocalNli {
                model: &SMALL,
                slot: slot(
                    what,
                    loaded,
                    report,
                    files,
                    CONFIG.to_string(),
                    &SMALL,
                    None,
                ),
            }
        }

        #[test]
        fn the_onnx_head_gets_the_same_batch_as_candle() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let (addon, gate) = (addon(), Gate::new());
            let (loaded, report) = loaded("nli test batch", &addon, &gate, source(&files));
            assert_eq!(report, DeviceReport::webgpu("Big Card"));
            assert_eq!(addon.model.runs.lock().unwrap().drain(..).count(), 1);
            addon.model.types.lock().unwrap().clear();

            let pairs = [
                pair("three one two", "one"),
                pair("two", "one"),
                pair("one", "two"),
            ];
            let logits = loaded.logits(&pairs).unwrap();
            // What candle gets as `u32`, in the order of the batch.
            let candle = on_candle(&files).unwrap().encode(&pairs).unwrap();
            let all = |part: fn(&tokenizers::Encoding) -> &[u32]| -> Vec<i64> {
                candle.iter().flat_map(part).map(|&n| n.into()).collect()
            };
            let ids = all(|e| e.get_ids());
            assert_eq!(ids, [4, 2, 3, 5, 2, 3, 5, 2, 0, 0, 2, 5, 3, 0, 0]);
            let mask = all(|e| e.get_attention_mask());
            assert_eq!(*addon.model.runs.lock().unwrap(), [(ids, mask, 3, 5)]);
            let types = all(|e| e.get_type_ids());
            assert!(types.contains(&1));
            assert_eq!(*addon.model.types.lock().unwrap(), [Some(types)]);
            let firsts: Vec<f32> = logits.iter().map(|row| row[2]).collect();
            assert_eq!(firsts, [4.0, 3.0, 2.0]);
            assert!(loaded.logits(&[]).unwrap().is_empty());
        }

        /// Every pass stays under the budget, and every score comes back to
        /// its own pair.
        #[test]
        fn a_batch_of_long_pairs_goes_to_the_card_in_small_passes() {
            assert_eq!(plan_passes(&[181; NLI_BATCH_SIZE], PASS_BUDGET).len(), 1);
            assert_eq!(
                plan_passes(&[MAX_PAIR_TOKENS; NLI_BATCH_SIZE], PASS_BUDGET).len(),
                NLI_BATCH_SIZE / 2
            );
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let (addon, gate) = (addon(), Gate::new());
            let (loaded, _) = loaded("nli test passes", &addon, &gate, source(&files));
            addon.model.runs.lock().unwrap().clear();
            let words = ["one", "two", "three"];
            let long = "one ".repeat(MAX_LINE_TOKENS);
            let pairs: Vec<_> = (0..NLI_BATCH_SIZE)
                .map(|i| match i % 2 {
                    0 => pair(&format!("{} {long}", words[i % 3]), &long),
                    _ => pair(words[i % 3], "two"),
                })
                .collect();
            let logits = loaded.logits(&pairs).unwrap();
            for (i, row) in logits.iter().enumerate() {
                assert_eq!(*row, [0.0, 0.0, (i % 3 + 2) as f32], "{i}");
            }
            let runs = addon.model.runs.lock().unwrap();
            assert!(runs.len() > 1);
            for (ids, mask, rows, len) in &*runs {
                assert!(rows * len * len <= PASS_BUDGET, "{rows} rows of {len}");
                assert_eq!((ids.len(), mask.len()), (rows * len, rows * len));
            }
            assert_eq!(runs.iter().map(|run| run.2).sum::<usize>(), NLI_BATCH_SIZE);
        }

        #[test]
        fn the_contradiction_model_asks_for_the_card_by_default() {
            const { assert!(NLI_ON_CARD_DEFAULT) };
            for (value, asks) in [
                (None, true),
                (Some("1"), true),
                (Some(" 0 "), false),
                (Some("no"), true),
            ] {
                assert_eq!(on_card(value), asks, "{value:?}");
            }
        }

        #[test]
        fn without_its_file_the_model_runs_on_candle_and_says_what_to_do() {
            let tmp = tempfile::tempdir().unwrap();
            let says = |files: &HubFiles, why: &str| {
                let (addon, gate) = (addon(), Gate::new());
                let (_, report) = loaded("nli test file", &addon, &gate, source(files));
                assert_eq!(
                    report.to_string(),
                    format!("cpu (fallback: the model file for the add-on {why})")
                );
                assert!(addon.sessions.borrow().is_empty());
            };
            let missing = files(&tmp.path().join("missing"), None);
            says(&missing, "is missing, run crystalline gpu install");
            let wrong = files(&tmp.path().join("wrong"), Some("y"));
            // The advice is another one for a model folder of the user's own.
            let own_folder = crystalline_core::config::models_dir_is_user_provided();
            let advice = crate::addon_facts::wrong_content_advice(own_folder);
            says(&wrong, &format!("has the wrong content, {advice}"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let locked = files(&tmp.path().join("locked"), Some("x"));
                let path = locked.snapshot_dir().unwrap().join("onnx/model.onnx");
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
                // Root reads everything.
                if std::fs::File::open(&path).is_err() {
                    says(
                        &locked,
                        "cannot be read now, maybe another program uses it, restart Crystalline \
                         to try again",
                    );
                }
            }
        }

        /// The embedding model gets the memory of a small card.
        #[test]
        fn a_card_that_is_too_small_for_both_models_does_not_get_this_one() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            for memory_mb in [3_980, 5_955, 6_144] {
                let gate = Gate::new();
                let addon = FakeAddOn {
                    devices: vec![dedicated("Small Card", 7, memory_mb)],
                    on_cpu: Ok(addon().model),
                    ..addon()
                };
                let (_, report) = loaded("nli test memory", &addon, &gate, source(&files));
                assert_eq!(
                    report.reason,
                    Some(CpuReason::NoCard(format!(
                        "Small Card has {memory_mb} MB of video memory, 6145 MB are needed"
                    )))
                );
                assert_eq!(report.engine, Engine::OnnxRuntime);
                assert!(addon.sessions.borrow().is_empty());
            }
        }

        #[test]
        fn wrong_logits_end_on_candle_and_keep_the_model_off_the_card() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let (addon, gate) = (addon(), Gate::new());
            let mut reference = REFERENCE.clone();
            reference[1].logits[0] += 0.0126;
            let source = Source {
                reference: &|| &reference,
                ..source(&files)
            };
            let load = || {
                loaded("nli test wrong", &addon, &gate, source)
                    .1
                    .to_string()
            };
            assert_eq!(
                load(),
                "cpu (fallback: webgpu logits differ by 1.3e-2; \
                 fallback: onnx runtime failed: no cpu in this test)"
            );
            assert_eq!(
                load(),
                "cpu (webgpu logits differ by 1.3e-2; \
                 onnx runtime failed: no cpu in this test)"
            );
            assert_eq!(addon.sessions.borrow().len(), 1, "no second session");
        }

        /// The embedding model on the same card, in a slot of its own.
        fn embedding(
            what: &'static str,
            addon: &FakeAddOn,
            gate: &Gate,
        ) -> ModelSlot<Option<Box<dyn TokenModel>>> {
            let model = crate::onnx::gpu::tests::load(what, gate, addon, 0.0).unwrap();
            let report = DeviceReport::webgpu("Big Card");
            ModelSlot::new(what, Some(model), report, IndexError::Embedding, || {
                Ok(None)
            })
        }

        #[test]
        fn a_failed_contradiction_model_leaves_the_embedding_model_where_it_is() {
            let tmp = tempfile::tempdir().unwrap();
            let (addon, gate) = (addon(), Gate::new());
            let embeds = embedding("nli test stays", &addon, &gate);
            let nli = scorer("nli test fails", &addon, &gate, tmp.path());
            let pairs = [pair("one two", "three")];
            assert!(nli.score(&pairs).unwrap()[0] > 0.7);
            addon.model.broken.store(true, Ordering::Relaxed);
            // Scored again with candle.
            let candle = on_candle(&files_at(tmp.path())).unwrap();
            let expected = candle.logits(&pairs).unwrap();
            assert_eq!(nli.logits(&pairs).unwrap(), expected);
            assert_eq!(
                nli.device().unwrap().to_string(),
                "cpu (webgpu failed at runtime: contradiction model error: inference: \
                 the output holds what is no number)"
            );
            assert_eq!(embeds.report(), DeviceReport::webgpu("Big Card"));
            assert!(addon.note().unwrap().open, "one model is still there");
        }

        /// Whether or not the model asks for the card. With the hidden switch
        /// off nothing asks for one.
        #[test]
        fn onnx_runtime_on_the_cpu_scores_without_a_card() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            for (what, on_card, says) in [
                (
                    "nli test cpu 1",
                    true,
                    "cpu (onnx runtime; no dedicated card: no graphics card was found)",
                ),
                ("nli test cpu 2", false, "cpu (onnx runtime)"),
            ] {
                let gate = Gate::new();
                let addon = FakeAddOn {
                    devices: Vec::new(),
                    on_cpu: Ok(addon().model),
                    ..addon()
                };
                let source = Source {
                    on_card,
                    ..source(&files)
                };
                let metal = Candidate {
                    report: DeviceReport::metal(),
                    build: Box::new(|| panic!("candle is not asked")),
                };
                let ready = || Ok(&addon as &dyn AddOn);
                let nobody = || panic!("candle is not asked");
                let (model, report) =
                    load(what, ready, &gate, source, Some(Ok(metal)), nobody).unwrap();
                assert_eq!(report.to_string(), says);
                assert_eq!(addon.cpu_sessions.borrow().len(), 1);
                assert_eq!(addon.asked.borrow().contains(&"devices"), on_card);
                let Head::Onnx(_, way) = &model.head else {
                    panic!("candle");
                };
                // Nobody waits for a card there, and a search goes first.
                assert!(!way.shares_card);
                let pairs = [pair("one", "two")];
                let started = Instant::now();
                let search = crate::onnx::turns::CPU_TURNS.first();
                assert_eq!(model.logits(&pairs).unwrap().len(), 1);
                assert!(started.elapsed() >= PATIENCE);
                drop(search);

                // Wrong numbers end on candle, with their reason.
                let mut reference = REFERENCE.clone();
                reference[1].logits[0] += 0.0126;
                let source = Source {
                    reference: &|| &reference,
                    ..source
                };
                let what = &format!("{what} wrong");
                let (model, report) = loaded(what, &addon, &gate, source);
                let why = "cpu (fallback: onnx runtime logits differ by 1.3e-2)";
                assert_eq!(report.to_string(), why);
                assert!(matches!(model.head, Head::Candle(..)));
            }
        }

        /// The plug-in gives no error when the card has no memory left.
        #[test]
        fn a_card_that_gives_one_number_everywhere_loses_the_model() {
            let pairs = [pair("one two", "three"), pair("two", "one")];
            for (what, number) in [("nli test zeros", 0.0), ("nli test stuck", 1.5)] {
                let tmp = tempfile::tempdir().unwrap();
                let (addon, gate) = (addon(), Gate::new());
                let nli = scorer(what, &addon, &gate, tmp.path());
                *addon.model.stuck_at.lock().unwrap() = Some(number);
                let candle = on_candle(&files_at(tmp.path())).unwrap();
                assert_eq!(nli.logits(&pairs).unwrap(), candle.logits(&pairs).unwrap());
                assert_eq!(
                    nli.device().unwrap().to_string(),
                    "cpu (webgpu failed at runtime: contradiction model error: inference: \
                     the output holds one number everywhere)"
                );
            }
        }

        /// An embedding call that never ends holds each pass up for a moment
        /// only, and one that ends lets it go at once.
        #[test]
        fn an_embedding_call_goes_first_and_the_check_still_ends() {
            let tmp = tempfile::tempdir().unwrap();
            let files = files(tmp.path(), Some("x"));
            let (addon, gate) = (addon(), Gate::new());
            let (loaded, _) = loaded("nli test turns", &addon, &gate, source(&files));
            let long = "one ".repeat(MAX_LINE_TOKENS);
            let pairs = vec![pair(&long, &long); 4];
            addon.model.runs.lock().unwrap().clear();
            let call = CARD_TURNS.first();
            let started = Instant::now();
            assert_eq!(loaded.logits(&pairs).unwrap().len(), 4);
            let passes = addon.model.runs.lock().unwrap().len();
            assert_eq!(passes, 2);
            assert!(started.elapsed() >= PATIENCE * 2);

            let runs = addon.model.runs.clone();
            runs.lock().unwrap().clear();
            std::thread::scope(|scope| {
                let check = scope.spawn(move || loaded.logits(&pairs).unwrap());
                std::thread::sleep(PATIENCE / 5);
                let before = runs.lock().unwrap().len();
                drop(call);
                check.join().unwrap();
                assert_eq!(before, 0, "the call went first");
            });
        }

        #[test]
        fn a_failed_embedding_model_leaves_the_contradiction_model_where_it_is() {
            let tmp = tempfile::tempdir().unwrap();
            let (addon, gate) = (addon(), Gate::new());
            let embeds = embedding("nli test other fails", &addon, &gate);
            let nli = scorer("nli test other stays", &addon, &gate, tmp.path());
            embeds.inject_runtime_failure(1);
            assert!(embeds.run(|model| Ok(model.is_none())).unwrap());
            assert_eq!(embeds.report().kind, DeviceKind::Cpu);
            assert_eq!(nli.score(&[pair("one", "two")]).unwrap().len(), 1);
            assert_eq!(nli.device(), Some(DeviceReport::webgpu("Big Card")));
            assert!(addon.note().unwrap().open);
        }

        /// The daemon drops the scorer after some idle minutes, and its
        /// session goes with it.
        #[test]
        fn an_idle_drop_closes_the_marker_when_no_model_is_left() {
            let tmp = tempfile::tempdir().unwrap();
            let (addon, gate) = (addon(), Gate::new());
            let open = || addon.note().unwrap().open;
            let embeds = embedding("nli test idle other", &addon, &gate);
            let nli = scorer("nli test idle", &addon, &gate, tmp.path());
            drop(nli);
            assert!(open(), "the embedding model is still there");
            drop(embeds);
            assert!(!open());
            // Alone it is the first one again, so the card is proven again.
            addon.asked.take();
            let nli = scorer("nli test idle", &addon, &gate, tmp.path());
            assert!(open());
            let reads = addon
                .asked
                .take()
                .iter()
                .filter(|q| **q == "memory")
                .count();
            assert_eq!(reads, 2);
            assert!(gate.checks().iter().all(|check| check.proven));
            drop(nli);
            assert!(!open());
        }

        /// A card never opened the weights that the CPU reads, so damaged
        /// ones show only now. The file for the add-on stays.
        async fn a_card_fails_beside_damaged_weights(good: bool) -> (Vec<Option<String>>, u64) {
            let there = tempfile::tempdir().unwrap();
            let source = files(there.path(), None).snapshot_dir().unwrap();
            let (endpoint, gets) = serving_hub_with(SMALL.revision, move |name| {
                let _there = &there;
                if name == "model.safetensors" && !good {
                    return b"x".to_vec();
                }
                std::fs::read(source.join(name)).unwrap()
            });
            let cache = tempfile::tempdir().unwrap();
            let here = files(cache.path(), Some("x"));
            let loaded = on_candle(&here).unwrap();
            // Not written over: candle has the file mapped.
            std::fs::remove_file(here.weights().unwrap()).unwrap();
            std::fs::write(here.weights().unwrap(), "damaged").unwrap();
            let onnx = here.snapshot_dir().unwrap().join("onnx/model.onnx");
            let heal = Heal::new(&test_client(cache.path(), &endpoint), cache.path());
            let slot = slot(
                "nli test heal",
                loaded,
                DeviceReport::webgpu("Big Card"),
                here,
                CONFIG.to_string(),
                &SMALL,
                Some(Arc::new(heal)),
            );
            slot.inject_runtime_failure(1);
            let errors = tokio::task::spawn_blocking(move || {
                let call = |()| slot.run(|loaded| loaded.logits(&[pair("one", "two")]));
                [(); 2]
                    .map(call)
                    .map(|out| out.err().map(|e| e.to_string()))
                    .to_vec()
            })
            .await
            .unwrap();
            assert!(onnx.is_file());
            (errors, gets.load(Ordering::SeqCst))
        }

        #[tokio::test]
        async fn a_failed_card_beside_damaged_weights_downloads_them_again() {
            let files = SMALL.files.len() as u64;
            let (errors, gets) = a_card_fails_beside_damaged_weights(true).await;
            assert_eq!((errors, gets), (vec![None, None], files));
        }

        #[tokio::test]
        async fn weights_that_stay_damaged_are_downloaded_again_only_once() {
            let (errors, gets) = a_card_fails_beside_damaged_weights(false).await;
            for error in errors {
                let error = error.unwrap();
                assert!(error.contains("loading weights"), "{error}");
            }
            assert_eq!(gets, SMALL.files.len() as u64);
        }

        /// The scores of the stand-in are the softmax of its logits.
        #[test]
        fn the_scores_of_a_card_are_the_same_softmax() {
            let tmp = tempfile::tempdir().unwrap();
            let (addon, gate) = (addon(), Gate::new());
            let nli = scorer("nli test score", &addon, &gate, tmp.path());
            let scores = nli
                .score(&[pair("three", "two"), pair("one", "two")])
                .unwrap();
            let expected = [4.0, 2.0].map(|id| softmax_at(&[0.0, 0.0, id], 2));
            assert_eq!(scores, expected);
        }

        /// ONNX Runtime on the CPU gives the reference logits, for every pair
        /// alone and all of them together. Needs the add-on (see
        /// `with_the_add_on`) and `CRYSTALLINE_MODELS_DIR` with the model at
        /// its pinned commit, the 1,116 MB `onnx/model.onnx` in the same
        /// folder:
        ///
        /// ```text
        /// CRYSTALLINE_TEST_GPU_ADDON=<state folder> CRYSTALLINE_MODELS_DIR=<folder> \
        ///   cargo nextest run --workspace --features crystalline-index/onnx-anywhere \
        ///   --run-ignored only -E 'test(nli_parity_holds_through_onnx_runtime)'
        /// ```
        #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
        #[test]
        #[ignore = "needs the GPU add-on and the model's 1,116 MB file"]
        fn nli_parity_holds_through_onnx_runtime_on_the_cpu() {
            use super::super::onnx::ON_CPU;
            use super::super::{Head, check_files, contradiction_row, load_tokenizer};
            use crate::embed::onnx_file::onnx_file;
            use crate::onnx::parity::{every_pair, largest_logit_difference, longest_pair};
            use crate::onnx::runtime::tests::with_the_add_on;
            use crate::onnx::session::OnnxModel;

            assert!(
                crystalline_core::config::models_dir_is_user_provided(),
                "CRYSTALLINE_MODELS_DIR names no folder"
            );
            let name = "nli::local::tests::onnx_add_on::\
                        nli_parity_holds_through_onnx_runtime_on_the_cpu";
            with_the_add_on(name, |runtime| {
                let model = &NLI_MODELS[0];
                let cache = crate::hub::models_cache_dir().unwrap();
                let files = HubFiles::from_snapshot(&cache, &hub_repo(model), model.revision);
                let config_text = check_files(&files, model).unwrap();
                let file = onnx_file(&files, model, &model.onnx.unwrap()).unwrap();
                let session = OnnxModel::on_cpu(runtime, &file).unwrap();
                let loaded = Loaded {
                    head: Head::Onnx(Box::new(session), ON_CPU),
                    tokenizer: load_tokenizer(&files, &config_text).unwrap(),
                    contradiction: contradiction_row(&config_text).unwrap(),
                };
                let longest = longest_pair();
                let lines = [pair(&longest.premise, &longest.hypothesis)];
                // Two lines and the three marks around them.
                let tokens = loaded.pair_ids(&lines).unwrap()[0].len();
                println!("{tokens} tokens: {:?}", loaded.logits(&lines).unwrap());
                assert_eq!(tokens, 2 * MAX_LINE_TOKENS + 3);
                let mut every = every_pair();
                every.push(longest);
                for call in every.chunks(1).chain([&every[..]]) {
                    let pairs: Vec<_> = call
                        .iter()
                        .map(|p| pair(&p.premise, &p.hypothesis))
                        .collect();
                    let logits = loaded.logits(&pairs).unwrap();
                    let difference = largest_logit_difference(&logits, call);
                    println!("{} pairs: {difference:.2e}", call.len());
                    assert!(difference <= 1e-4, "{} pairs: {difference}", call.len());
                }
                drop(loaded);

                // The way of the daemon on a machine without a dedicated card.
                crate::onnx::runtime::tests::as_the_daemon();
                let source = Source {
                    files: &files,
                    config_text: &config_text,
                    model,
                    on_card: true,
                    reference: &|| crate::onnx::parity::contradiction_reference(),
                };
                let ready = || Ok(runtime as &dyn AddOn);
                let started = Instant::now();
                let nobody = || panic!("the check passes");
                let gate = Gate::new();
                let (_, report) =
                    load("nli test real", ready, &gate, source, None, nobody).unwrap();
                println!("{report} after {:?}", started.elapsed());
                assert_eq!(report.engine, Engine::OnnxRuntime);
                assert!(matches!(report.reason, Some(CpuReason::NoCard(_))));
            });
        }
    }
}
