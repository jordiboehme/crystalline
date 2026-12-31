//! What this machine says about the use of the GPU add-on, for the commands
//! that report it. Every fact is read here, so the callers need to know
//! nothing about Windows. On another system the answers say so.

use std::path::{Path, PathBuf};

use crystalline_core::addon::AddonState;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::device::{CpuReason, DeveloperModeWhy, DeviceKind, DeviceReport, OffBy};
use crate::embed::OnnxFileState;
pub use crate::onnx::card::{CONTRADICTION_CARD_MEMORY_MB, EMBEDDING_CARD_MEMORY_MB};
use crate::onnx::card::{ListedDevice, NoCard};
use crate::onnx::guard::{self, DeveloperMode, VcFile};
use crate::onnx::proof::{CARD_CAN_BE_PROVEN, CardCheck, Rise};

/// Whether there is an add-on for this system.
pub const ADDON_EXISTS_HERE: bool = cfg!(all(windows, target_arch = "x86_64"));

/// Whether this build runs a model through ONNX Runtime on the CPU.
const ONNX_RUNTIME_ON_CPU: bool = true;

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
        guard::vc_runtime_problem(|name| self.file(name))
    }

    /// One file; a name that nobody read counts as missing.
    fn file(&self, name: &str) -> VcFile {
        let found = self.files.iter().find(|(file, _)| *file == name);
        found.map_or(VcFile::Missing, |(_, found)| *found)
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

/// The most memory of its own that a graphics card of this machine has, in
/// megabytes, and 0 without a card. Windows says it, so the add-on is not
/// loaded. `None` when nobody knows.
pub fn largest_card_memory_mb() -> Option<u64> {
    #[cfg(windows)]
    {
        crate::onnx::win::largest_card_memory_mb().ok()
    }
    #[cfg(not(windows))]
    {
        None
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
        crate::onnx::runtime::runtime()?
            .devices()
            .map(<[ListedDevice]>::to_vec)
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
    #[cfg(windows)]
    let (fits, short) = (
        crate::onnx::win::fits_code_page,
        crate::onnx::win::short_path,
    );
    #[cfg(not(windows))]
    let (fits, short) = (|_: &Path| true, |_: &Path| None);
    problems_with(known, fits, short)
}

/// [`problems`] with the two questions about the folder's path.
fn problems_with(
    known: &Known<'_>,
    fits_code_page: impl Fn(&Path) -> bool + 'static,
    short_path: impl Fn(&Path) -> Option<PathBuf> + 'static,
) -> Vec<CpuReason> {
    if let Some(by) = known.off {
        return vec![CpuReason::Off(by)];
    }
    let addon = guard::addon_refusal(known.addon);
    if addon == Some(CpuReason::NoAddon) {
        return vec![CpuReason::NoAddon];
    }
    let switches = [guard::TELEMETRY_SWITCH, guard::TRACING_SWITCH];
    let telemetry_off = known.telemetry_off;
    let vc = known.vc.clone();
    // What was read already. The loader's own checks look at it.
    let reads = guard::Reads {
        folder: known.folder.to_path_buf(),
        hold: Box::new(|_| Ok(Vec::new())),
        pause: Box::new(|| {}),
        addon: Box::new(|| AddonState::Absent),
        vc_file: Box::new(move |name| vc.file(name)),
        env: Box::new(move |name| {
            let (_, off) = switches.iter().find(|(switch, _)| *switch == name)?;
            telemetry_off.then(|| off.to_string())
        }),
        fits_code_page: Box::new(fits_code_page),
        short_path: Box::new(short_path),
        only_system_dlls: Box::new(|| true),
    };
    let developer_mode = match known.developer_mode {
        DeveloperMode::Off => None,
        DeveloperMode::On => Some(DeveloperModeWhy::On),
        DeveloperMode::Unknown => Some(DeveloperModeWhy::Unknown),
    };
    // The plug-in is loaded last, when nothing else is against the card.
    let (plug_in, library): (Vec<_>, Vec<_>) =
        guard::refusals(&reads, known.folder).partition(CpuReason::closes_only_the_card);
    addon
        .into_iter()
        .chain(library)
        .chain(known.bad_ends.then_some(CpuReason::BadEnds))
        .chain(developer_mode.map(CpuReason::DeveloperMode))
        .chain(plug_in)
        .collect()
}

/// Why no graphics card of this machine can run a model that needs `need_mb`
/// of video memory, when its largest one has `have_mb`; `None` when one can.
/// For everybody who knows the memory from Windows and not the cards.
pub fn card_too_small(need_mb: u64, have_mb: u64) -> Option<CpuReason> {
    if have_mb >= need_mb {
        return None;
    }
    Some(CpuReason::NoCard(match have_mb {
        0 => NoCard::NoDevice.to_string(),
        _ => format!("the largest one has {have_mb} MB of video memory, {need_mb} MB are needed"),
    }))
}

/// Why the model's file for the add-on cannot be used; `None` when it can.
/// With `own_folder` the user provides the model folder, and nothing in it is
/// replaced.
pub fn model_file_problem(state: OnnxFileState, own_folder: bool) -> Option<CpuReason> {
    let why = match state {
        OnnxFileState::Good => return None,
        OnnxFileState::Missing => {
            "the model file for the add-on is missing, run crystalline gpu install"
        }
        OnnxFileState::WrongContent => {
            return Some(CpuReason::Fallback(format!(
                "the model file for the add-on has the wrong content, {}",
                wrong_content_advice(own_folder)
            )));
        }
        OnnxFileState::Unreadable => {
            "the model file for the add-on cannot be read now, maybe another program uses it, \
             restart Crystalline to try again"
        }
        OnnxFileState::OlderModel => {
            "the index uses an older version of the model, and the add-on has no file for it"
        }
    };
    Some(CpuReason::Fallback(why.to_string()))
}

/// What to do about a model file with the wrong content.
pub fn wrong_content_advice(own_folder: bool) -> &'static str {
    if own_folder {
        "the folder is your own, so delete the file yourself, then run crystalline gpu install"
    } else {
        "run crystalline gpu install to replace it"
    }
}

/// What the check of a model on the graphics card measured, as the daemon's
/// status carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Measured {
    pub card: String,
    /// The card's number, which changes with a restart of Windows.
    pub adapter: String,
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
    /// The rise on the card itself, in megabytes.
    pub fn rise_mb(&self) -> Option<i64> {
        let mut rises = self.memory_rise.iter();
        let own = rises.find(|rise| rise.adapter == self.adapter)?;
        Some(own.local_mb + own.non_local_mb)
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

/// A local model by the name it loads and is checked under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnCard {
    Embedding,
    Contradiction,
}

impl OnCard {
    fn name(self) -> &'static str {
        match self {
            OnCard::Embedding => "embedding model",
            OnCard::Contradiction => "contradiction model",
        }
    }
}

/// What the last check of each model on the card measured in this process.
pub fn card_checks() -> Vec<CardCheck> {
    #[cfg(all(
        feature = "local-embeddings",
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
    ))]
    {
        crate::onnx::card_checks()
    }
    #[cfg(not(all(
        feature = "local-embeddings",
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
    )))]
    {
        Vec::new()
    }
}

/// Writes where a model runs into its part of the daemon's status: `device`,
/// null while it is not loaded, and `card_check` ([`Measured`]) only while it
/// is on a graphics card.
pub fn note_device(
    part: &mut Value,
    model: OnCard,
    device: Option<&DeviceReport>,
    checks: &[CardCheck],
) {
    part["device"] = json!(device.map(ToString::to_string));
    if let Some(measured) = device.and_then(|device| measured(checks, model.name(), device)) {
        part["card_check"] = json!(measured);
    }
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
        adapter: check.luid.to_string(),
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
    use crate::onnx::guard::{VC_RUNTIME_INSTALLER, VcVersion};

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
                "telemetry could not be switched off (ORT_DISABLE_TELEMETRY and \
                 ORT_RUNNING_UNIT_TESTS not set to 1), the add-on is not loaded"
                    .to_string(),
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

    /// A folder that the plug-in cannot read is one problem. A load asks for
    /// it when nothing else closed the card.
    #[test]
    fn an_unreadable_path_is_named_once_and_last() {
        let folder = Path::new("addon");
        let ready = AddonState::Ready {
            dir: folder.to_path_buf(),
        };
        let mut no_file = all_good();
        no_file.files[0].1 = VcFile::Missing;
        let known = Known {
            off: None,
            folder,
            addon: &ready,
            vc: &no_file,
            telemetry_off: true,
            bad_ends: true,
            developer_mode: DeveloperMode::Off,
        };
        let problems = problems_with(&known, |_| false, |_| None);
        // ONNX Runtime on the CPU needs the Visual C++ files, and no plug-in.
        let only_the_card: Vec<bool> = problems
            .iter()
            .map(CpuReason::closes_only_the_card)
            .collect();
        assert_eq!(only_the_card, [false, true, true]);
        let words: Vec<String> = problems.iter().map(CpuReason::words).collect();
        assert_eq!(
            words,
            [
                no_file.problem().unwrap(),
                CpuReason::BadEnds.to_string(),
                "the add-on folder addon has letters that the graphics plug-in cannot read"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_called_damaged() {
        use crystalline_core::addon::FileProblem;
        let addon = AddonState::Damaged {
            file: "a.dll".to_string(),
            problem: FileProblem::Unreadable("busy".to_string()),
        };
        let words = guard::addon_refusal(&addon).unwrap().words();
        assert!(
            words.contains("a.dll, maybe another program uses it"),
            "{words}"
        );
        let file = model_file_problem(OnnxFileState::Unreadable, false).unwrap();
        assert!(!file.words().contains("gpu install"), "{file}");
    }

    /// The first problem is what the gate in front of the card says.
    #[cfg(feature = "local-embeddings")]
    #[test]
    fn the_first_problem_is_the_answer_of_the_gate() {
        use crate::onnx::gpu::tests::FakeAddOn;
        use crate::onnx::gpu::{CardGate, Gate};
        let folder = Path::new("addon");
        let ready = AddonState::Ready {
            dir: folder.to_path_buf(),
        };
        for bad_ends in [false, true] {
            for mode in [
                DeveloperMode::Off,
                DeveloperMode::On,
                DeveloperMode::Unknown,
            ] {
                let addon = FakeAddOn::default();
                addon.developer_mode.set(mode);
                if bad_ends {
                    addon.a_run_ends_badly();
                    addon.a_run_ends_badly();
                }
                let gate = Gate::new();
                let closed = match gate.open(&addon, 0) {
                    CardGate::Open(_) => None,
                    CardGate::Closed(reason) => Some(reason),
                };
                let known = Known {
                    off: None,
                    folder,
                    addon: &ready,
                    vc: &all_good(),
                    telemetry_off: true,
                    bad_ends,
                    developer_mode: mode,
                };
                assert_eq!(problems(&known).first(), closed.as_ref());
            }
        }
    }

    #[test]
    fn the_status_has_the_measured_values_only_for_a_model_on_the_card() {
        let rise = |luid, local_mb| Rise {
            luid,
            name: "A".to_string(),
            software: false,
            local_mb,
            non_local_mb: 1,
        };
        let checks = [CardCheck {
            what: "embedding model".to_string(),
            card: "A".to_string(),
            luid: 7,
            took: Duration::from_millis(1500),
            largest_difference: 0.25,
            // Two cards of the same name.
            rises: vec![rise(8, 900), rise(7, 400)],
            proven: true,
        }];
        let other = CardCheck {
            what: "contradiction model".to_string(),
            luid: 8,
            ..checks[0].clone()
        };
        let part = |model, device: Option<DeviceReport>| {
            let mut part = json!({});
            note_device(&mut part, model, device.as_ref(), &checks);
            part
        };
        let on_card = part(OnCard::Embedding, Some(DeviceReport::webgpu("A")));
        assert_eq!(
            on_card,
            json!({
                "device": "webgpu (A)",
                "card_check": {
                    "card": "A", "adapter": "7", "largest_difference": 0.25,
                    "took_ms": 1500, "proven": true,
                    "memory_rise": [
                        { "name": "A", "adapter": "8", "software": false,
                          "local_mb": 900, "non_local_mb": 1 },
                        { "name": "A", "adapter": "7", "software": false,
                          "local_mb": 400, "non_local_mb": 1 },
                    ],
                },
            })
        );
        let read = Measured::deserialize(&on_card["card_check"]).unwrap();
        assert_eq!(read.rise_mb(), Some(401), "of the card that was chosen");
        assert_eq!(
            part(OnCard::Contradiction, Some(DeviceReport::webgpu("A"))),
            json!({ "device": "webgpu (A)" })
        );
        let mut both = json!({});
        let on_a = DeviceReport::webgpu("A");
        let checks = [checks[0].clone(), other];
        note_device(&mut both, OnCard::Contradiction, Some(&on_a), &checks);
        assert_eq!(both["card_check"]["adapter"], "8", "the numbers of its own");
        assert_eq!(
            part(OnCard::Embedding, Some(DeviceReport::cpu())),
            json!({ "device": "cpu" })
        );
        assert_eq!(part(OnCard::Embedding, None), json!({ "device": null }));
    }

    /// The names here and the ones the models load under are the same.
    #[cfg(feature = "local-embeddings")]
    #[test]
    fn the_models_are_asked_for_under_their_own_names() {
        assert_eq!(crate::device::EMBEDDING_MODEL, OnCard::Embedding.name());
        assert_eq!(
            crate::device::CONTRADICTION_MODEL,
            OnCard::Contradiction.name()
        );
    }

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
