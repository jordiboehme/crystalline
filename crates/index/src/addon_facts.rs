//! What this machine says about the use of the GPU add-on, for the commands
//! that report it. Every fact is read here, so the callers need to know
//! nothing about Windows. On another system the answers say so.

use std::path::Path;

use crystalline_core::addon::AddonState;
use serde::{Deserialize, Serialize};

use crate::device::{CpuReason, DeveloperModeWhy, DeviceKind, DeviceReport, OffBy};
use crate::embed::OnnxFileState;
pub use crate::onnx::card::EMBEDDING_CARD_MEMORY_MB;
use crate::onnx::card::ListedDevice;
use crate::onnx::guard::{self, DeveloperMode, VcFile};
use crate::onnx::proof::{CARD_CAN_BE_PROVEN, CardCheck, Rise};

/// Whether there is an add-on for this system.
pub const ADDON_EXISTS_HERE: bool = cfg!(all(windows, target_arch = "x86_64"));

/// Whether this build runs a model through ONNX Runtime on the CPU.
const ONNX_RUNTIME_ON_CPU: bool = false;

/// What this build does with a complete add-on. Every text about the use of
/// the add-on comes from here, so none promises more than the loader does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildUse {
    /// It can run a model on a graphics card.
    pub card: bool,
    /// It can run a model through ONNX Runtime on the CPU.
    pub onnx_cpu: bool,
}

/// What this build does with a complete add-on.
pub const fn build_use() -> BuildUse {
    BuildUse {
        card: CARD_CAN_BE_PROVEN,
        onnx_cpu: ONNX_RUNTIME_ON_CPU,
    }
}

/// The Visual C++ files that the add-on needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcRuntime {
    /// The installed version, as its installer noted it.
    pub version: Option<String>,
    /// Each file with what was found.
    pub files: Vec<(&'static str, VcFile)>,
}

impl VcRuntime {
    /// Why the add-on cannot be used with these files, with the address of
    /// the installer; `None` when it can.
    pub fn problem(&self) -> Option<String> {
        guard::vc_runtime_problem(|name| {
            self.files
                .iter()
                .find(|(file, _)| *file == name)
                .map_or(VcFile::Missing, |(_, found)| *found)
        })
    }
}

/// Reads the Visual C++ files. It loads none of them.
pub fn vc_runtime() -> VcRuntime {
    #[cfg(windows)]
    let (version, read) = (
        crate::onnx::win::vc_runtime_version(),
        crate::onnx::win::vc_file,
    );
    #[cfg(not(windows))]
    let (version, read) = (None, |_: &str| VcFile::Missing);
    VcRuntime {
        version,
        files: guard::VC_RUNTIME_FILES
            .into_iter()
            .map(|name| (name, read(name)))
            .collect(),
    }
}

/// Reads whether Windows Developer Mode is on.
pub fn developer_mode() -> DeveloperMode {
    #[cfg(windows)]
    {
        crate::onnx::win::read_developer_mode()
    }
    #[cfg(not(windows))]
    {
        DeveloperMode::Unknown
    }
}

/// Whether the telemetry of ONNX Runtime is off in this process.
pub fn telemetry_is_off() -> bool {
    guard::telemetry_is_off(|name| std::env::var(name).ok())
}

/// Loads the add-on into this process, with every check a model load makes,
/// and lists the devices it sees. It makes no session, so no model runs. Only
/// for a process that ends soon: the DLLs stay loaded until then.
pub fn list_devices() -> Result<Vec<ListedDevice>, CpuReason> {
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
    {
        crate::onnx::runtime::runtime().map(|runtime| runtime.devices().to_vec())
    }
    #[cfg(not(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")))]
    {
        Err(CpuReason::NoAddon)
    }
}

/// What can be known about the use of the add-on without a DLL.
#[derive(Debug, Clone, Copy)]
pub struct Known<'a> {
    pub off: Option<OffBy>,
    /// The folder of this version's add-on.
    pub folder: &'a Path,
    pub addon: &'a AddonState,
    pub vc: &'a VcRuntime,
    pub telemetry_off: bool,
    /// Whether earlier runs on the card ended badly too often.
    pub bad_ends: bool,
    pub developer_mode: DeveloperMode,
}

/// Every reason that keeps a model off the graphics card, as far as `known`
/// tells, in the order in which a load asks. So the first one is what
/// `crystalline status` shows after a load. Which cards there are is not
/// known here, and the model's file is [`model_file_problem`].
pub fn problems(known: &Known<'_>) -> Vec<CpuReason> {
    if let Some(by) = known.off {
        return vec![CpuReason::Off(by)];
    }
    let good = VcFile::Version(guard::VC_RUNTIME_MINIMUM);
    let ready = AddonState::Ready {
        dir: known.folder.to_path_buf(),
    };
    // The loader's own checks, one after the other, so the words are its own.
    let addon = refusal(known.addon.clone(), true, known.folder, move |_| good);
    if addon == Some(CpuReason::NoAddon) {
        return vec![CpuReason::NoAddon];
    }
    let files = known.vc.files.clone();
    let vc = refusal(ready.clone(), true, known.folder, move |name| {
        let found = files.iter().find(|(file, _)| *file == name);
        found.map_or(VcFile::Missing, |(_, found)| *found)
    });
    let rest = refusal(ready, known.telemetry_off, known.folder, move |_| good);
    let developer_mode = match known.developer_mode {
        DeveloperMode::Off => None,
        DeveloperMode::On => Some(DeveloperModeWhy::On),
        DeveloperMode::Unknown => Some(DeveloperModeWhy::Unknown),
    };
    [
        addon,
        vc,
        rest,
        known.bad_ends.then_some(CpuReason::BadEnds),
        developer_mode.map(CpuReason::DeveloperMode),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Why the loader would refuse an add-on in this state. Nothing is opened,
/// and nothing in this process changes.
fn refusal(
    addon: AddonState,
    telemetry_off: bool,
    folder: &Path,
    vc_file: impl Fn(&str) -> VcFile + 'static,
) -> Option<CpuReason> {
    let (switch, off) = guard::TELEMETRY_SWITCH;
    guard::folder_to_load(&guard::Reads {
        folder: folder.to_path_buf(),
        hold: Box::new(|_| Ok(Vec::new())),
        pause: Box::new(|| {}),
        addon: Box::new(move || addon.clone()),
        vc_file: Box::new(vc_file),
        env: Box::new(move |name| (name == switch && telemetry_off).then(|| off.to_string())),
        #[cfg(windows)]
        fits_code_page: Box::new(crate::onnx::win::fits_code_page),
        #[cfg(not(windows))]
        fits_code_page: Box::new(|_| true),
        #[cfg(windows)]
        short_path: Box::new(crate::onnx::win::short_path),
        #[cfg(not(windows))]
        short_path: Box::new(|_| None),
        only_system_dlls: Box::new(|| true),
    })
    .err()
}

/// Why the model's file for the add-on cannot be used; `None` when it can.
pub fn model_file_problem(state: OnnxFileState) -> Option<CpuReason> {
    let why = match state {
        OnnxFileState::Good => return None,
        OnnxFileState::Missing => {
            "the model file for the add-on is missing, run crystalline gpu install"
        }
        OnnxFileState::WrongContent => {
            "the model file for the add-on has the wrong content, run crystalline gpu install"
        }
        OnnxFileState::OlderModel => {
            "the index uses an older version of the model, and the add-on has no file for it"
        }
    };
    Some(CpuReason::Fallback(why.to_string()))
}

/// What the check of a model on the graphics card measured, as the daemon's
/// status carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Measured {
    pub card: String,
    /// The largest difference between a number of the card and the reference.
    pub largest_difference: f32,
    pub took_ms: u64,
    /// Whether the memory showed that it was this card.
    pub proven: bool,
    /// How the memory use of every card changed when the first of the models
    /// that are on the card now was loaded. Empty when Windows did not say it.
    pub memory_rise: Vec<MemoryRise>,
}

/// How the memory use of one card changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRise {
    pub name: String,
    /// The card's number, which changes with a restart of Windows.
    pub adapter: String,
    /// Windows calculates in its place.
    pub software: bool,
    /// Megabytes in the card's own memory.
    pub local_mb: i64,
    /// Megabytes in the computer's memory.
    pub non_local_mb: i64,
}

impl Measured {
    /// The rise on the card itself, in megabytes. Windows can list a card
    /// twice, and then the entry that rose is the one.
    pub fn rise_mb(&self) -> Option<i64> {
        self.memory_rise
            .iter()
            .filter(|rise| rise.name == self.card && !rise.software)
            .map(|rise| rise.local_mb + rise.non_local_mb)
            .max()
    }
}

impl From<&Rise> for MemoryRise {
    fn from(rise: &Rise) -> Self {
        Self {
            name: rise.name.clone(),
            adapter: rise.luid.to_string(),
            software: rise.software,
            local_mb: rise.local_mb,
            non_local_mb: rise.non_local_mb,
        }
    }
}

/// What the check of the embedding model measured, while `device` is the
/// graphics card.
pub fn embedding_measured(device: &DeviceReport) -> Option<Measured> {
    measured_here("embedding model", device)
}

/// [`embedding_measured`] for the contradiction model.
pub fn contradiction_measured(device: &DeviceReport) -> Option<Measured> {
    measured_here("contradiction model", device)
}

fn measured_here(what: &str, device: &DeviceReport) -> Option<Measured> {
    #[cfg(all(
        feature = "local-embeddings",
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
    ))]
    let checks = crate::onnx::card_checks();
    #[cfg(not(all(
        feature = "local-embeddings",
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
    )))]
    let checks: Vec<CardCheck> = Vec::new();
    measured(&checks, what, device)
}

/// The last load of a model that left the card says nothing about where it
/// runs now, so only a model on the card has numbers.
fn measured(checks: &[CardCheck], what: &str, device: &DeviceReport) -> Option<Measured> {
    if device.kind != DeviceKind::WebGpu {
        return None;
    }
    let check = checks.iter().find(|check| check.what == what)?;
    Some(Measured {
        card: check.card.clone(),
        largest_difference: check.largest_difference,
        took_ms: check.took.as_millis() as u64,
        proven: check.proven,
        memory_rise: check.rises.iter().map(MemoryRise::from).collect(),
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn all_good() -> VcRuntime {
        VcRuntime {
            version: None,
            files: guard::VC_RUNTIME_FILES
                .into_iter()
                .map(|name| (name, VcFile::Version(guard::VC_RUNTIME_MINIMUM)))
                .collect(),
        }
    }

    #[test]
    fn the_problems_are_named_in_the_order_of_a_load() {
        let folder = Path::new("addon");
        let ready = AddonState::Ready {
            dir: folder.to_path_buf(),
        };
        let vc = all_good();
        let good = Known {
            off: None,
            folder,
            addon: &ready,
            vc: &vc,
            telemetry_off: true,
            bad_ends: false,
            developer_mode: DeveloperMode::Off,
        };
        assert_eq!(problems(&good), []);
        let mut no_file = all_good();
        no_file.files[0].1 = VcFile::Missing;
        let other = AddonState::OtherVersion {
            found: vec!["old".to_string()],
        };
        let bad = Known {
            addon: &other,
            vc: &no_file,
            telemetry_off: false,
            bad_ends: true,
            developer_mode: DeveloperMode::On,
            ..good
        };
        let words: Vec<String> = problems(&bad).iter().map(CpuReason::words).collect();
        assert_eq!(
            words,
            [
                "gpu add-on is for another version, run crystalline gpu install".to_string(),
                no_file.problem().unwrap(),
                "telemetry could not be switched off, the add-on is not loaded".to_string(),
                CpuReason::BadEnds.to_string(),
                CpuReason::DeveloperMode(DeveloperModeWhy::On).to_string(),
            ]
        );
        // Neither asks any further.
        let absent = Known {
            addon: &AddonState::Absent,
            ..bad
        };
        assert_eq!(problems(&absent), [CpuReason::NoAddon]);
        let off = Known {
            off: Some(OffBy::Setting),
            ..bad
        };
        assert_eq!(problems(&off), [CpuReason::Off(OffBy::Setting)]);
    }

    #[test]
    fn only_a_model_on_the_card_has_measured_values() {
        let rise = |name: &str, software, local_mb| Rise {
            luid: 7,
            name: name.to_string(),
            software,
            local_mb,
            non_local_mb: 1,
        };
        let checks = [CardCheck {
            what: "embedding model".to_string(),
            card: "A".to_string(),
            took: Duration::from_millis(1500),
            largest_difference: 0.25,
            rises: vec![
                rise("A", false, 0),
                rise("B", false, 900),
                rise("A", false, 400),
            ],
            proven: true,
        }];
        let on_card = DeviceReport::webgpu("A");
        let found = measured(&checks, "embedding model", &on_card).unwrap();
        assert_eq!((found.took_ms, found.proven), (1500, true));
        assert_eq!(found.largest_difference, 0.25);
        assert_eq!(found.rise_mb(), Some(401));
        assert_eq!(measured(&checks, "contradiction model", &on_card), None);
        assert_eq!(
            measured(&checks, "embedding model", &DeviceReport::cpu()),
            None
        );
    }

    /// The names here and the ones the models load under are the same.
    #[cfg(feature = "local-embeddings")]
    #[test]
    fn the_models_are_asked_for_under_their_own_names() {
        assert_eq!(crate::device::EMBEDDING_MODEL, "embedding model");
        assert_eq!(crate::device::CONTRADICTION_MODEL, "contradiction model");
    }
    use crate::onnx::guard::{VC_RUNTIME_INSTALLER, VcVersion};

    #[test]
    fn the_problem_of_the_visual_c_files_names_the_file_and_the_installer() {
        let mut runtime = VcRuntime {
            version: None,
            files: guard::VC_RUNTIME_FILES
                .into_iter()
                .map(|name| (name, VcFile::Version(VcVersion(14, 44))))
                .collect(),
        };
        assert_eq!(runtime.problem(), None);
        runtime.files[1].1 = VcFile::Missing;
        let said = runtime.problem().unwrap();
        assert!(said.contains("MSVCP140_1.dll"), "{said}");
        assert!(said.contains(VC_RUNTIME_INSTALLER), "{said}");
        // A file nobody read counts as missing.
        runtime.files.clear();
        assert!(runtime.problem().is_some());
    }
}
