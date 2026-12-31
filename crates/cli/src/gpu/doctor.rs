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

/// What [`look`] found. A device is `None` where the add-on cannot run the
/// model, or the model is not used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Look {
    /// The device that a load of the embedding model would take.
    pub embedding: Option<String>,
    /// The device that a load of the contradiction model would take.
    pub contradiction: Option<String>,
    /// What there is to say about the add-on.
    pub said: GpuDoctor,
}

/// Looks at both models and the add-on. `None` where no add-on can run one of
/// them.
///
/// `cfg` is the configuration doctor reports on. `status` is the answer of
/// the running daemon, and `runs` whether there is one: it is not asked again.
pub fn look(
    config: Option<&Path>,
    cfg: &config::GlobalConfig,
    status: Option<&Value>,
    runs: bool,
) -> anyhow::Result<Option<Look>> {
    if !ADDON_EXISTS_HERE {
        return Ok(None);
    }
    look_at(&Here::with(config, cfg)?, status, runs)
}

pub(super) fn look_at(
    machine: &impl Machine,
    status: Option<&Value>,
    runs: bool,
) -> anyhow::Result<Option<Look>> {
    let daemon = match status {
        Some(status) => Daemon::Answers(daemon_models(status)),
        None if runs => Daemon::Silent,
        None => Daemon::None,
    };
    Ok(judge(&machine.facts_beside(daemon)?))
}

/// Where the running daemon has the model of this kind, or any model.
fn live_devices<'a>(daemon: &'a Daemon, kind: Option<&str>) -> impl Iterator<Item = &'a str> {
    let models = match daemon {
        Daemon::Answers(models) => &models[..],
        Daemon::None | Daemon::Silent => &[],
    };
    models
        .iter()
        .filter(move |model| kind.is_none_or(|kind| kind == model.kind))
        .filter_map(|model| model.device.as_deref())
}

pub(super) fn judge(facts: &Facts) -> Option<Look> {
    if !facts.can.card && !facts.can.onnx_cpu {
        return None;
    }
    let models: Vec<_> = facts
        .models
        .with_needs()
        .filter(|(_, file, _)| {
            matches!(
                file,
                ModelFile::File { .. } | ModelFile::TooLargeForTheCards { .. }
            )
        })
        .collect();
    if models.is_empty() {
        return None;
    }
    // Somebody can have switched the card off for the daemon alone.
    let off_there = [OffBy::Environment, OffBy::Setting].into_iter().find(|by| {
        let words = CpuReason::Off(*by).to_string();
        live_devices(&facts.daemon, None).any(|device| device.contains(&words))
    });
    let shared = match off_there {
        Some(by) => vec![CpuReason::Off(by)],
        None => problems(facts),
    };
    let off = matches!(shared.first(), Some(CpuReason::Off(_)));
    let absent = shared.first() == Some(&CpuReason::NoAddon);
    let mut look = Look::default();
    // Nobody is told about a card that no model fits on.
    let mut can_help = false;
    if !off && !absent {
        let when = when(live_devices(&facts.daemon, None));
        let warnings = shared
            .iter()
            .map(|why| format!("{when}{}", why.explained()));
        look.said.warnings.extend(warnings);
    }
    for (kind, file, need_mb) in models {
        // As in a load: first the card, then the file.
        let too_small = facts
            .largest_card_mb
            .and_then(|have_mb| addon_facts::card_too_small(need_mb, have_mb));
        let uses_the_file = too_small.is_none() || facts.can.onnx_cpu;
        can_help |= uses_the_file;
        let mut reasons = shared.clone();
        if !off && !absent {
            reasons.extend(too_small);
            if uses_the_file && let Some(why) = file.problem() {
                let model = match kind {
                    "embedding" => String::new(),
                    kind => format!("{kind} model: "),
                };
                let when = when(live_devices(&facts.daemon, Some(kind)));
                look.said
                    .warnings
                    .push(format!("{model}{when}{}", why.explained()));
                reasons.push(why);
            }
        }
        let device = Some(device(facts.can, &reasons));
        match kind {
            "embedding" => look.embedding = device,
            _ => look.contradiction = device,
        }
    }
    if absent && can_help {
        look.said.hint = Some(hint(facts));
    }
    Some(look)
}

/// The start of a warning that does not hold for a model on the card.
fn when<'a>(mut live: impl Iterator<Item = &'a str>) -> &'static str {
    if live.any(|device| device.starts_with(DeviceKind::WebGpu.as_str())) {
        "the model is on the graphics card now, this holds from the next start of Crystalline on: "
    } else {
        ""
    }
}

/// The device of a load with these reasons against the card, the first one
/// first.
fn device(can: BuildUse, reasons: &[CpuReason]) -> String {
    let Some(reason) = reasons.first() else {
        return match can.card {
            true => OPEN.to_string(),
            false => DeviceReport::onnx_cpu().to_string(),
        };
    };
    // These close the card and leave the add-on itself usable.
    let only_the_card = |reason: &CpuReason| {
        matches!(
            reason,
            CpuReason::BadEnds | CpuReason::DeveloperMode(_) | CpuReason::NoCard(_)
        )
    };
    let engine = if can.onnx_cpu && reasons.iter().all(only_the_card) {
        Engine::OnnxRuntime
    } else {
        Engine::Candle
    };
    DeviceReport {
        engine,
        reason: Some(reason.clone()),
        ..DeviceReport::cpu()
    }
    .to_string()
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
