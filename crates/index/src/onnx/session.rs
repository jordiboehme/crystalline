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
use ort::session::{Session, SessionInputValue};
use ort::value::TensorRef;

use super::card::{Card, ListedDevice, WEBGPU_PROVIDER};
use super::gpu::{AddOn, Output, TRUST_PICK_ENV, TokenModel};
use super::guard::DeveloperMode;
use super::proof::AdapterUse;
use super::runtime::{Runtime, adapter_use, card_opens, with_no_error_dialogs};

/// What a session on a card tells the plug-in. It ignores the device that the
/// session names, and with these it takes the first card of the list that the
/// card was chosen from. Never `adapterIndex`: that counts in another list.
const CARD_OPTIONS: [(&str, &str); 2] = [
    ("powerPreference", "high-performance"),
    ("dawnBackendType", "D3D12"),
];

/// A model loaded by ONNX Runtime.
pub(crate) struct OnnxModel {
    /// A run needs it alone.
    session: Mutex<Session>,
    /// The names of the model's inputs, in its order.
    inputs: Vec<String>,
}

impl OnnxModel {
    /// Loads a model on the CPU with this many threads.
    ///
    /// Only the tests use it so far, so no other build has it.
    #[cfg(test)]
    pub(crate) fn on_cpu(
        runtime: &Runtime,
        file: &Path,
        threads: usize,
    ) -> Result<OnnxModel, String> {
        OnnxModel::new(runtime, Start::on_cpu(runtime.cpu_device()?, threads), file)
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
            .map_err(text)?;
        if let Some(threads) = start.threads {
            builder = builder.with_intra_threads(threads).map_err(text)?;
        }
        // The plug-in loads the shader compiler with the first session.
        let session = with_no_error_dialogs(|| builder.commit_from_file(file)).map_err(text)?;
        let inputs = session
            .inputs()
            .iter()
            .map(|input| input.name().to_string())
            .collect();
        Ok(OnnxModel {
            session: Mutex::new(session),
            inputs,
        })
    }
}

/// What a session starts with. The device is any type, so that a test needs
/// none.
struct Start<D> {
    device: D,
    options: Vec<(String, String)>,
    /// `None` leaves the number to ONNX Runtime.
    threads: Option<usize>,
}

impl<D> Start<D> {
    fn on_card(device: D) -> Start<D> {
        Start {
            device,
            options: card_options(),
            threads: None,
        }
    }

    #[cfg(test)]
    fn on_cpu(device: D, threads: usize) -> Start<D> {
        Start {
            device,
            options: Vec::new(),
            threads: Some(threads),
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
        for name in &self.inputs {
            let list = match name.as_str() {
                "input_ids" => Some(ids),
                "attention_mask" => Some(mask),
                "token_type_ids" => token_types,
                _ => None,
            }
            .ok_or_else(|| format!("nothing to give to the model's input {name}"))?;
            let tensor = TensorRef::from_array_view(([rows, len], list)).map_err(text)?;
            inputs.push((name, tensor.into()));
        }
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        // The first runs on a card compile more shaders.
        let outputs = with_no_error_dialogs(|| session.run(inputs)).map_err(text)?;
        let output = outputs.values().next().ok_or("the model has no output")?;
        let (shape, numbers) = output.try_extract_tensor::<f32>().map_err(text)?;
        // ONNX Runtime has no negative length in an output.
        let shape = shape.iter().map(|&n| n.max(0) as usize).collect();
        Ok((shape, numbers.to_vec()))
    }
}

impl AddOn for Runtime {
    fn devices(&self) -> &[ListedDevice] {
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
        assert_eq!((start.device, start.threads), ("the card", None));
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
    fn a_session_on_the_cpu_gets_the_inputs_the_model_names() {
        with_the_add_on(
            "onnx::session::tests::a_session_on_the_cpu_gets_the_inputs_the_model_names",
            |runtime| {
                let model = OnnxModel::on_cpu(runtime, TOKENS_MODEL.as_ref(), 2).unwrap();
                assert_eq!(model.inputs, ["input_ids", "attention_mask"]);
                let (ids, mask) = ([3, 4, 5, 9], [1, 1, 1, 0]);
                // Token types that the model does not name are left out.
                for types in [None, Some([0i64; 4].as_slice())] {
                    let (shape, numbers) = model.run(&ids, &mask, types, 2, 2).unwrap();
                    assert_eq!(shape, [2, 2, 2]);
                    assert_eq!(numbers, [3.0, 1.0, 4.0, 1.0, 5.0, 1.0, 0.0, 0.0]);
                }
                assert!(model.run(&ids, &mask, None, 3, 2).is_err());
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
                assert!(OnnxModel::on_cpu(runtime, missing, 1).is_err());
            },
        );
    }
}
