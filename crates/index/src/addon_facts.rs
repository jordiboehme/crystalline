//! What this machine says about the use of the GPU add-on, for the commands
//! that report it. Every fact is read here, so the callers need to know
//! nothing about Windows. On another system the answers say so.

use crate::device::CpuReason;
use crate::onnx::card::ListedDevice;
use crate::onnx::guard::{self, DeveloperMode, VcFile};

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
    // The gate in front of the card is compiled only where a loader asks it.
    #[cfg(all(
        feature = "local-embeddings",
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)
    ))]
    let card = crate::onnx::gpu::CARD_CAN_BE_PROVEN;
    #[cfg(not(all(
        feature = "local-embeddings",
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)
    )))]
    let card = false;
    BuildUse {
        card,
        onnx_cpu: ONNX_RUNTIME_ON_CPU,
    }
}

/// The video memory the embedding model needs on a card, in megabytes.
pub const EMBEDDING_CARD_MEMORY_MB: u64 = 2048;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onnx::guard::{VC_RUNTIME_INSTALLER, VcVersion};

    #[cfg(feature = "local-embeddings")]
    #[test]
    fn the_use_of_the_card_is_what_the_gate_says() {
        assert_eq!(build_use().card, crate::onnx::gpu::CARD_CAN_BE_PROVEN);
    }

    /// The loader keeps its number to itself, so this reads its source.
    #[test]
    fn the_memory_is_the_one_the_loader_asks_for() {
        let line = format!("const CARD_MEMORY_MB: u64 = {EMBEDDING_CARD_MEMORY_MB};");
        assert!(include_str!("embed/local.rs").contains(&line), "{line}");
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
