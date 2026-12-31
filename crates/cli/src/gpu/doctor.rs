//! What `crystalline doctor` says about the GPU add-on. It loads no DLL, so
//! which cards there are stays open until a model is loaded.

use serde::Serialize;

use super::*;
use crystalline_index::device::{DeviceReport, Engine};

/// The device of a load that may find a card.
const OPEN: &str = "webgpu or cpu (webgpu when there is a dedicated graphics card that passes the \
                    check, which shows when the model is loaded)";

/// The add-on's part of the report. All of it is a warning or a hint and
/// never a problem that doctor counts: the models run on the CPU.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GpuDoctor {
    /// What keeps the installed add-on from being used, with what to do.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// That there is an add-on, where it can help and is not installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl GpuDoctor {
    /// The lines under the device of the embedding model.
    pub fn lines(&self) -> impl Iterator<Item = String> + '_ {
        let warnings = self.warnings.iter().map(|text| format!("[warning] {text}"));
        warnings.chain(self.hint.iter().map(|text| format!("[hint] {text}")))
    }
}

/// The device that a load of the embedding model would take, and what there
/// is to say about the add-on. `None` where no add-on can run the model.
pub async fn look(config: Option<&Path>) -> anyhow::Result<Option<(String, GpuDoctor)>> {
    if !ADDON_EXISTS_HERE {
        return Ok(None);
    }
    Ok(judge(&Here::new(config)?.facts().await?))
}

pub(super) fn judge(facts: &Facts) -> Option<(String, GpuDoctor)> {
    let ModelFile::File { check, .. } = &facts.model else {
        return None;
    };
    if !facts.can.card && !facts.can.onnx_cpu {
        return None;
    }
    let mut reasons = problems(facts);
    let absent = reasons.first() == Some(&CpuReason::NoAddon);
    if !absent && facts.off.is_none() {
        reasons.extend(addon_facts::model_file_problem(check.state));
    }
    let device = match reasons.first() {
        Some(reason) => {
            // These close the card and leave the add-on itself usable.
            let only_the_card = |reason: &CpuReason| {
                matches!(reason, CpuReason::BadEnds | CpuReason::DeveloperMode(_))
            };
            let onnx = facts.can.onnx_cpu && reasons.iter().all(only_the_card);
            let report = DeviceReport {
                engine: if onnx {
                    Engine::OnnxRuntime
                } else {
                    Engine::Candle
                },
                reason: Some(reason.clone()),
                ..DeviceReport::cpu()
            };
            report.to_string()
        }
        None if facts.can.card => OPEN.to_string(),
        None => DeviceReport::onnx_cpu().to_string(),
    };
    let mut said = GpuDoctor::default();
    if absent {
        said.hint = Some(hint(facts));
    } else if facts.off.is_none() {
        said.warnings = reasons.iter().map(CpuReason::explained).collect();
    }
    Some((device, said))
}

fn hint(facts: &Facts) -> String {
    let mut hint = format!(
        "{} It is optional and not installed. To install it, run crystalline gpu install",
        purpose(facts.can)
    );
    let why = match facts.developer_mode {
        DeveloperMode::Off => return hint,
        DeveloperMode::On => DeveloperModeWhy::On,
        DeveloperMode::Unknown => DeveloperModeWhy::Unknown,
    };
    if facts.can.card {
        hint.push_str(". ");
        hint.push_str(&CpuReason::DeveloperMode(why).explained());
    }
    hint
}
