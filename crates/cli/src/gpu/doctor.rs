//! What `crystalline doctor` says about the GPU add-on. It loads no DLL, so
//! which cards there are stays open until a model is loaded.

use serde::Serialize;

use super::*;
use crystalline_index::device::{DeviceKind, DeviceReport, Engine};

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
///
/// `cfg` is the configuration doctor reports on. `status` is the answer of
/// the running daemon, and `runs` whether there is one: it is not asked again.
pub fn look(
    config: Option<&Path>,
    cfg: &config::GlobalConfig,
    status: Option<&Value>,
    runs: bool,
) -> anyhow::Result<Option<(String, GpuDoctor)>> {
    if !ADDON_EXISTS_HERE {
        return Ok(None);
    }
    look_at(&Here::with(config, cfg)?, status, runs)
}

pub(super) fn look_at(
    machine: &impl Machine,
    status: Option<&Value>,
    runs: bool,
) -> anyhow::Result<Option<(String, GpuDoctor)>> {
    let daemon = match status {
        Some(status) => Daemon::Answers(daemon_models(status)),
        None if runs => Daemon::Silent,
        None => Daemon::None,
    };
    Ok(judge(&machine.facts_beside(daemon)?))
}

/// Where the running daemon has the embedding model.
fn live_device(daemon: &Daemon) -> Option<&str> {
    let Daemon::Answers(models) = daemon else {
        return None;
    };
    let embedding = models.iter().find(|model| model.kind == "embedding")?;
    embedding.device.as_deref()
}

pub(super) fn judge(facts: &Facts) -> Option<(String, GpuDoctor)> {
    let ModelFile::File {
        check, user_folder, ..
    } = &facts.model
    else {
        return None;
    };
    if !facts.can.card && !facts.can.onnx_cpu {
        return None;
    }
    let live = live_device(&facts.daemon);
    // Somebody switched the card off for the daemon alone.
    if let Some(device) = live
        && [OffBy::Environment, OffBy::Setting]
            .iter()
            .any(|by| device.contains(&CpuReason::Off(*by).to_string()))
    {
        return Some((device.to_string(), GpuDoctor::default()));
    }
    let mut reasons = problems(facts);
    let absent = reasons.first() == Some(&CpuReason::NoAddon);
    if !absent && facts.off.is_none() {
        reasons.extend(addon_facts::model_file_problem(check.state, *user_folder));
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
        let on_card = live.is_some_and(|device| device.starts_with(DeviceKind::WebGpu.as_str()));
        let when = if on_card {
            "the model is on the graphics card now, this holds from the next start of Crystalline \
             on: "
        } else {
            ""
        };
        said.warnings = reasons
            .iter()
            .map(|reason| format!("{when}{}", reason.explained()))
            .collect();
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

/// Every reason against the add-on itself, from where the loader has its
/// words.
#[cfg(test)]
pub(crate) fn refusals_of_an_add_on() -> Vec<CpuReason> {
    let folder = Path::new("addon");
    let damaged = |problem| AddonState::Damaged {
        file: "dxcompiler.dll".to_string(),
        problem,
    };
    let mut all = Vec::new();
    for addon in [
        AddonState::OtherVersion { found: Vec::new() },
        damaged(FileProblem::WrongDigest),
        damaged(FileProblem::Unreadable("busy".to_string())),
    ] {
        // No file of the Visual C++ runtime, no telemetry switch: each state
        // brings the reasons after it along.
        let vc = VcRuntime {
            version: None,
            files: Vec::new(),
        };
        for reason in addon_facts::problems(&Known {
            off: None,
            folder,
            addon: &addon,
            vc: &vc,
            telemetry_off: false,
            bad_ends: false,
            developer_mode: DeveloperMode::Off,
        }) {
            if !all.contains(&reason) {
                all.push(reason);
            }
        }
    }
    for state in [
        OnnxFileState::Missing,
        OnnxFileState::WrongContent,
        OnnxFileState::Unreadable,
        OnnxFileState::OlderModel,
    ] {
        all.extend(addon_facts::model_file_problem(state, false));
    }
    all.extend(addon_facts::model_file_problem(
        OnnxFileState::WrongContent,
        true,
    ));
    all
}
