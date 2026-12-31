//! Sessions of ONNX Runtime. This is the only place that makes one, and it
//! cannot make one without a device: a session that names none lets the
//! library pick.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crystalline_core::config;
use ort::device::Device;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{NoSelectedOutputs, RunOptions, Session, SessionInputValue};
use ort::value::TensorRef;

use super::card::{Card, ListedDevice, WEBGPU_PROVIDER};
use super::gpu::{AddOn, Output, TRUST_PICK_ENV, TokenModel, lists_for};
use super::guard::DeveloperMode;
use super::proof::AdapterUse;
use super::runtime::{Runtime, adapter_use, card_opens, with_no_error_dialogs};
use crate::device::CpuReason;

/// What a session on a card tells the plug-in. It ignores the device that the
/// session names, and with these it takes the first card of the list that the
/// card was chosen from. Never `adapterIndex`: that counts in another list.
const CARD_OPTIONS: [(&str, &str); 2] = [
    ("powerPreference", "high-performance"),
    ("dawnBackendType", "D3D12"),
];

/// What every run on the CPU asks for: the library gives the memory back that
/// it took for the pass. Without it one batch of long pairs leaves up to 5 GB
/// in the process until the model is unloaded, and it costs no time
/// (measured on Windows, 2026-12-31).
const CPU_RUN_OPTION: (&str, &str) = ("memory.enable_memory_arena_shrinkage", "cpu:0");

/// A model loaded by ONNX Runtime.
pub(crate) struct OnnxModel {
    /// A run needs it alone.
    session: Mutex<Session>,
    /// The names of the model's inputs, in its order.
    inputs: Vec<String>,
    /// What each run starts with.
    run_options: RunOptions<NoSelectedOutputs>,
}

impl OnnxModel {
    /// Loads a model on the CPU. It needs no graphics plug-in, and does not
    /// load it.
    pub(crate) fn on_cpu(runtime: &Runtime, file: &Path) -> Result<OnnxModel, String> {
        OnnxModel::new(runtime, Start::on_cpu(runtime.cpu_device()?), file)
    }

    /// Loads a model on this card. The first one can end the process, so the
    /// card must come from an open gate.
    pub(crate) fn on_card(
        runtime: &Runtime,
        card: &Card,
        file: &Path,
    ) -> Result<OnnxModel, String> {
        let device = runtime.webgpu_device(card.luid)?;
        OnnxModel::new(runtime, Start::on_card(device), file)
    }

    fn new(runtime: &Runtime, start: Start<Device<'_>>, file: &Path) -> Result<OnnxModel, String> {
        let mut builder = Session::builder(runtime.environment())
            .map_err(text)?
            .with_devices([start.device], Some(&start.options))
            .map_err(text)?
            .with_optimization_level(GraphOptimizationLevel::All)
            .map_err(text)?
            .with_inter_threads(1)
            .map_err(text)?
            .with_intra_threads(start.threads)
            .map_err(text)?;
        // By its path: from bytes it takes up to 1 GB more. The plug-in loads
        // the shader compiler with the first session.
        let session = with_no_error_dialogs(|| builder.commit_from_file(file)).map_err(text)?;
        let inputs = session
            .inputs()
            .iter()
            .map(|input| input.name().to_string())
            .collect();
        let mut run_options = RunOptions::new().map_err(text)?;
        if let Some((key, value)) = start.run_option {
            run_options.set(key, value).map_err(text)?;
        }
        Ok(OnnxModel {
            session: Mutex::new(session),
            inputs,
            run_options,
        })
    }
}

/// What a session starts with. The device is any type, so that a test needs
/// none.
struct Start<D> {
    device: D,
    options: Vec<(String, String)>,
    threads: usize,
    run_option: Option<(&'static str, &'static str)>,
}

impl<D> Start<D> {
    fn on_card(device: D) -> Start<D> {
        Start {
            device,
            options: card_options(),
            // Some steps of a model stay on the CPU. ONNX Runtime alone would
            // take every physical core, also where the user or a container
            // gave Crystalline fewer.
            threads: candle_core::utils::get_num_threads(),
            run_option: None,
        }
    }

    fn on_cpu(device: D) -> Start<D> {
        Start {
            device,
            options: Vec::new(),
            // As many as candle takes.
            threads: candle_core::utils::get_num_threads(),
            run_option: Some(CPU_RUN_OPTION),
        }
    }
}

/// [`CARD_OPTIONS`] under the plug-in's name. `ort` drops an option without
/// it, and says nothing.
fn card_options() -> Vec<(String, String)> {
    CARD_OPTIONS
        .iter()
        .map(|(key, value)| (format!("{WEBGPU_PROVIDER}.{key}"), value.to_string()))
        .collect()
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl TokenModel for OnnxModel {
    fn run(
        &self,
        ids: &[i64],
        mask: &[i64],
        token_types: Option<&[i64]>,
        rows: usize,
        len: usize,
    ) -> Result<Output, String> {
        let mut inputs: Vec<(&str, SessionInputValue<'_>)> = Vec::new();
        for (name, list) in lists_for(&self.inputs, ids, mask, token_types)? {
            let tensor = TensorRef::from_array_view(([rows, len], list)).map_err(text)?;
            inputs.push((name, tensor.into()));
        }
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        // The first runs on a card compile more shaders.
        let outputs = with_no_error_dialogs(|| session.run_with_options(inputs, &self.run_options))
            .map_err(text)?;
        let output = outputs.values().next().ok_or("the model has no output")?;
        let (shape, numbers) = output.try_extract_tensor::<f32>().map_err(text)?;
        // ONNX Runtime has no negative length in an output.
        let shape = shape.iter().map(|&n| n.max(0) as usize).collect();
        Ok((shape, numbers.to_vec()))
    }
}

impl AddOn for Runtime {
    fn devices(&self) -> Result<&[ListedDevice], CpuReason> {
        self.devices()
    }

    fn developer_mode(&self) -> DeveloperMode {
        self.developer_mode()
    }

    fn is_the_daemon(&self) -> bool {
        super::CARD_ALLOWED.load(Ordering::Relaxed)
    }

    fn state_dir(&self) -> Option<PathBuf> {
        config::state_dir().ok()
    }

    fn card_opens(&self, card: &Card) -> Result<(), String> {
        with_no_error_dialogs(|| card_opens(card.luid))
    }

    fn adapter_use(&self) -> Result<Vec<AdapterUse>, String> {
        adapter_use()
    }

    fn pause(&self, time: Duration) {
        std::thread::sleep(time);
    }

    fn trusts_the_pick(&self) -> bool {
        std::env::var(TRUST_PICK_ENV).is_ok_and(|value| value.trim() == "1")
    }

    fn on_cpu(&self, file: &Path) -> Result<Box<dyn TokenModel>, String> {
        Ok(Box::new(OnnxModel::on_cpu(self, file)?))
    }

    fn on_card(&self, card: &Card, file: &Path) -> Result<Box<dyn TokenModel>, String> {
        Ok(Box::new(OnnxModel::on_card(self, card, file)?))
    }
}

#[cfg(test)]
mod tests {
    use super::super::runtime::tests::with_the_add_on;
    use super::*;

    /// Two inputs, `input_ids` and `attention_mask`, and one output with two
    /// numbers for each token: its id times its mask, and its mask.
    const TOKENS_MODEL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tokens.onnx");

    #[test]
    fn a_session_on_a_card_starts_with_the_options_under_the_name_that_ort_looks_for() {
        let start = Start::on_card("the card");
        // As many as candle takes on the CPU.
        let threads = candle_core::utils::get_num_threads();
        assert_eq!((start.device, start.threads), ("the card", threads));
        assert_eq!(
            start.options,
            [
                (
                    "WebGpuExecutionProvider.powerPreference".to_string(),
                    "high-performance".to_string()
                ),
                (
                    "WebGpuExecutionProvider.dawnBackendType".to_string(),
                    "D3D12".to_string()
                ),
            ]
        );
    }

    #[test]
    fn a_session_on_the_cpu_gives_its_memory_back_after_each_run() {
        let start = Start::on_cpu("the cpu");
        let threads = candle_core::utils::get_num_threads();
        assert_eq!((start.device, start.threads), ("the cpu", threads));
        assert_eq!(start.options, []);
        let shrink = ("memory.enable_memory_arena_shrinkage", "cpu:0");
        assert_eq!(start.run_option, Some(shrink));
        // The card's memory is not in this arena.
        assert_eq!(Start::on_card("the card").run_option, None);
    }

    #[test]
    fn a_session_on_the_cpu_gets_the_inputs_the_model_names() {
        with_the_add_on(
            "onnx::session::tests::a_session_on_the_cpu_gets_the_inputs_the_model_names",
            |runtime| {
                let mut model = OnnxModel::on_cpu(runtime, TOKENS_MODEL.as_ref()).unwrap();
                let option = model.run_options.get(CPU_RUN_OPTION.0);
                assert_eq!(option.as_deref(), Some(CPU_RUN_OPTION.1));
                assert_eq!(model.inputs, ["input_ids", "attention_mask"]);
                let (ids, mask) = ([3, 4, 5, 9], [1, 1, 1, 0]);
                // Token types that the model does not name are left out.
                for types in [None, Some([0i64; 4].as_slice())] {
                    let (shape, numbers) = model.run(&ids, &mask, types, 2, 2).unwrap();
                    assert_eq!(shape, [2, 2, 2]);
                    assert_eq!(numbers, [3.0, 1.0, 4.0, 1.0, 5.0, 1.0, 0.0, 0.0]);
                }
                assert!(model.run(&ids, &mask, None, 3, 2).is_err());
                // With Developer Mode the plug-in must stay away.
                assert!(!runtime.has_plug_in());
                assert!(!runtime.devices().unwrap().is_empty());
                assert!(runtime.has_plug_in());
                // The list grew, and the CPU is still in it.
                assert!(OnnxModel::on_cpu(runtime, TOKENS_MODEL.as_ref()).is_ok());
            },
        );
    }

    /// A card the runtime does not list, and a file that is not there, are
    /// errors and never a session on something else.
    #[test]
    fn a_session_without_its_card_or_its_file_is_an_error() {
        with_the_add_on(
            "onnx::session::tests::a_session_without_its_card_or_its_file_is_an_error",
            |runtime| {
                runtime.devices().unwrap();
                let card = Card {
                    name: "Gone".to_string(),
                    luid: u64::MAX,
                    video_memory_mb: None,
                };
                let model = OnnxModel::on_card(runtime, &card, TOKENS_MODEL.as_ref());
                assert_eq!(
                    model.err().unwrap(),
                    "ONNX Runtime does not list the graphics card"
                );
                let missing = Path::new("there-is-no-such-file.onnx");
                assert!(OnnxModel::on_cpu(runtime, missing).is_err());
            },
        );
    }
}
