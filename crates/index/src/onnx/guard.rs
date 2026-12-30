//! What must hold before a DLL of the GPU add-on is loaded. Every function
//! here decides on facts it is given; the Windows calls that read them are
//! elsewhere.

use std::path::{Path, PathBuf};

use crystalline_core::addon::AddonState;

use crate::device::CpuReason;

/// The library that runs the models.
pub const RUNTIME_DLL: &str = "onnxruntime.dll";

/// The plug-in for it that runs a model on a graphics card.
pub const PLUGIN_DLL: &str = "onnxruntime_providers_webgpu.dll";

/// The Visual C++ files that the add-on's DLLs import. They are not part of
/// the add-on.
pub const VC_RUNTIME_FILES: [&str; 5] = [
    "MSVCP140.dll",
    "MSVCP140_1.dll",
    "MSVCP140_ATOMIC_WAIT.dll",
    "VCRUNTIME140.dll",
    "VCRUNTIME140_1.dll",
];

/// Microsoft's installer of [`VC_RUNTIME_FILES`].
pub const VC_RUNTIME_INSTALLER: &str = "https://aka.ms/vs/17/release/vc_redist.x64.exe";

/// The variable that turns the telemetry of ONNX Runtime and its plug-in
/// off, and the value that does it. Both DLLs read it once, when they are
/// loaded, so the program sets it as the first thing in `main`.
pub const TELEMETRY_SWITCH: (&str, &str) = ("ORT_DISABLE_TELEMETRY", "1");

/// The registry key of a Developer Mode set by policy, under
/// `HKEY_LOCAL_MACHINE`.
pub const DEVELOPER_MODE_POLICY_KEY: &str = r"SOFTWARE\Policies\Microsoft\Windows\AppModelUnlock";

/// The registry key of the Developer Mode switch in the Windows settings,
/// under `HKEY_LOCAL_MACHINE`.
pub const DEVELOPER_MODE_SETTINGS_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock";

/// The number both keys hold.
pub const DEVELOPER_MODE_VALUE: &str = "AllowDevelopmentWithoutDevLicense";

/// What reading one number from the registry gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRead {
    /// The key is not there.
    NoKey,
    /// The key is there and has no such value.
    NoValue,
    /// The number.
    Dword(u32),
    /// Anything else: no access, a value of another type, any other error.
    Unreadable,
}

/// Whether Windows Developer Mode is on.
///
/// With it on, the graphics plug-in ends the whole process when it opens a
/// card. So [`On`](Self::On) and [`Unknown`](Self::Unknown) both mean that
/// no card is ever opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeveloperMode {
    Off,
    On,
    /// It could not be read.
    Unknown,
}

/// Decides Developer Mode the way the plug-in does: the policy key first,
/// then the settings key, and the first one with a value decides. The
/// plug-in skips a key it cannot read; here that is `Unknown`, because it
/// could read more, or less, than this process.
pub fn developer_mode(policy: KeyRead, settings: KeyRead) -> DeveloperMode {
    let number = match policy {
        KeyRead::NoKey | KeyRead::NoValue => settings,
        decided => decided,
    };
    match number {
        KeyRead::NoKey | KeyRead::NoValue | KeyRead::Dword(0) => DeveloperMode::Off,
        KeyRead::Dword(_) => DeveloperMode::On,
        KeyRead::Unreadable => DeveloperMode::Unknown,
    }
}

/// The files of [`VC_RUNTIME_FILES`] that are not there.
pub fn missing_vc_files(present: impl Fn(&str) -> bool) -> Vec<&'static str> {
    VC_RUNTIME_FILES
        .into_iter()
        .filter(|name| !present(name))
        .collect()
}

/// Whether [`TELEMETRY_SWITCH`] is in place. The DLLs accept more values;
/// only the one the program sets counts here.
pub fn telemetry_is_off(read: impl Fn(&str) -> Option<String>) -> bool {
    let (name, off) = TELEMETRY_SWITCH;
    read(name).is_some_and(|value| value == off)
}

/// How a folder is handed to the plug-in, which reads paths in the code page
/// of Windows and fails on a letter outside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadPath {
    /// The path as it is.
    AsIs(PathBuf),
    /// The short (8.3) path of the same folder.
    Short(PathBuf),
    /// Neither fits.
    Unusable,
}

/// Picks the path of a folder that the plug-in can read: the long one when
/// it fits the code page, else the short one when there is one and it fits.
pub fn load_path(
    long: &Path,
    fits_code_page: impl Fn(&Path) -> bool,
    short: impl Fn(&Path) -> Option<PathBuf>,
) -> LoadPath {
    if fits_code_page(long) {
        return LoadPath::AsIs(long.to_path_buf());
    }
    match short(long) {
        Some(short) if fits_code_page(&short) => LoadPath::Short(short),
        _ => LoadPath::Unusable,
    }
}

/// A question about `What`, which is one fact from the system.
pub type Read<What, Answer> = Box<dyn Fn(&What) -> Answer>;

/// Where [`folder_to_load`] gets its facts from. The program always uses the
/// real sources; a test replaces one of them.
pub struct Reads {
    /// The folder of the installed add-on.
    pub folder: PathBuf,
    /// The state of the installed add-on.
    pub addon: Box<dyn Fn() -> AddonState>,
    /// Whether a Visual C++ file is installed.
    pub vc_file: Read<str, bool>,
    /// A variable of this process's environment.
    pub env: Read<str, Option<String>>,
    /// Whether a path can be written in the code page of Windows.
    pub fits_code_page: Read<Path, bool>,
    /// The short path of a folder.
    pub short_path: Read<Path, Option<PathBuf>>,
}

/// Runs every check that must pass before a DLL is loaded, and gives the
/// folder to load from. The first check that fails is the reason, and the
/// later ones are not asked.
pub fn folder_to_load(reads: &Reads) -> Result<PathBuf, CpuReason> {
    let refuse = |why: String| Err(CpuReason::Fallback(why));
    let dir = match (reads.addon)() {
        AddonState::Ready { dir } => dir,
        AddonState::Absent => return Err(CpuReason::NoAddon),
        AddonState::OtherVersion { .. } => {
            return refuse(
                "gpu add-on is for another version, run crystalline gpu install".to_string(),
            );
        }
        AddonState::Damaged { file, .. } => {
            return refuse(format!("gpu add-on is damaged: {file}"));
        }
    };
    let missing = missing_vc_files(&reads.vc_file);
    if !missing.is_empty() {
        return refuse(format!(
            "the Visual C++ runtime is missing ({}), install it from {VC_RUNTIME_INSTALLER}",
            missing.join(", ")
        ));
    }
    if !telemetry_is_off(&reads.env) {
        return refuse("telemetry could not be switched off, the add-on is not loaded".to_string());
    }
    match load_path(&dir, &reads.fits_code_page, &reads.short_path) {
        LoadPath::AsIs(path) | LoadPath::Short(path) => Ok(path),
        LoadPath::Unusable => refuse(format!(
            "the add-on folder {} has letters that the graphics plug-in cannot read",
            dir.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crystalline_core::addon::{FileProblem, pinned_files};

    use super::KeyRead::{Dword, NoKey, NoValue, Unreadable};
    use super::*;

    #[test]
    fn developer_mode_policy_off_wins_over_settings_on() {
        assert_eq!(developer_mode(Dword(0), Dword(1)), DeveloperMode::Off);
    }

    #[test]
    fn developer_mode_policy_without_a_value_leaves_it_to_the_settings() {
        assert_eq!(developer_mode(NoValue, Dword(1)), DeveloperMode::On);
    }

    #[test]
    fn developer_mode_with_an_unreadable_policy_is_unknown_even_when_settings_say_off() {
        assert_eq!(developer_mode(Unreadable, Dword(0)), DeveloperMode::Unknown);
    }

    #[test]
    fn developer_mode_for_every_pair_of_reads() {
        use DeveloperMode::{Off, On, Unknown};
        let table = [
            // The policy decides alone when it has a number.
            (Dword(1), NoKey, On),
            (Dword(1), NoValue, On),
            (Dword(1), Dword(0), On),
            (Dword(1), Unreadable, On),
            (Dword(0), NoKey, Off),
            (Dword(0), NoValue, Off),
            (Dword(0), Dword(1), Off),
            (Dword(0), Unreadable, Off),
            // Without one the settings decide.
            (NoKey, NoKey, Off),
            (NoKey, NoValue, Off),
            (NoKey, Dword(0), Off),
            (NoKey, Dword(1), On),
            (NoKey, Unreadable, Unknown),
            (NoValue, NoKey, Off),
            (NoValue, NoValue, Off),
            (NoValue, Dword(0), Off),
            (NoValue, Dword(1), On),
            (NoValue, Unreadable, Unknown),
            // An unreadable policy could say anything.
            (Unreadable, NoKey, Unknown),
            (Unreadable, NoValue, Unknown),
            (Unreadable, Dword(0), Unknown),
            (Unreadable, Dword(1), Unknown),
            (Unreadable, Unreadable, Unknown),
            // Any number but 0 is on.
            (Dword(2), Dword(0), On),
            (NoKey, Dword(u32::MAX), On),
        ];
        for (policy, settings, expected) in table {
            assert_eq!(
                developer_mode(policy, settings),
                expected,
                "policy {policy:?}, settings {settings:?}"
            );
        }
    }

    #[test]
    fn missing_vc_files_names_exactly_the_absent_ones() {
        assert_eq!(missing_vc_files(|_| true), Vec::<&str>::new());
        assert_eq!(missing_vc_files(|_| false), VC_RUNTIME_FILES);
        assert_eq!(
            missing_vc_files(|name| name != "MSVCP140_ATOMIC_WAIT.dll"),
            ["MSVCP140_ATOMIC_WAIT.dll"]
        );
    }

    #[test]
    fn telemetry_is_off_only_with_the_value_the_program_sets() {
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some("1 "),
            Some("11"),
        ] {
            assert!(
                !telemetry_is_off(|_| value.map(str::to_string)),
                "{value:?}"
            );
        }
        assert!(telemetry_is_off(
            |name| (name == "ORT_DISABLE_TELEMETRY").then(|| "1".to_string())
        ));
    }

    #[test]
    fn load_path_is_the_long_one_when_it_fits() {
        assert_eq!(
            load_path(Path::new("long"), |_| true, |_| panic!("not asked")),
            LoadPath::AsIs("long".into())
        );
    }

    #[test]
    fn load_path_is_the_short_one_when_only_that_fits() {
        assert_eq!(
            load_path(
                Path::new("long"),
                |path| path == Path::new("short"),
                |path| (path == Path::new("long")).then(|| "short".into())
            ),
            LoadPath::Short("short".into())
        );
    }

    #[test]
    fn load_path_is_unusable_without_a_path_that_fits() {
        assert_eq!(
            load_path(Path::new("long"), |_| false, |_| None),
            LoadPath::Unusable
        );
        // A drive without short names answers with the long path.
        assert_eq!(
            load_path(
                Path::new("long"),
                |_| false,
                |path| Some(path.to_path_buf())
            ),
            LoadPath::Unusable
        );
    }

    /// Reads where everything is good, and the list of what was asked.
    fn good() -> (Reads, Rc<RefCell<Vec<&'static str>>>) {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let note = |what: &'static str| {
            let asked = asked.clone();
            move || {
                if asked.borrow().last() != Some(&what) {
                    asked.borrow_mut().push(what);
                }
            }
        };
        let (addon, vc, env, fits, short) = (
            note("add-on"),
            note("vc"),
            note("env"),
            note("code page"),
            note("short path"),
        );
        let reads = Reads {
            folder: "dir".into(),
            addon: Box::new(move || {
                addon();
                AddonState::Ready { dir: "dir".into() }
            }),
            vc_file: Box::new(move |_| {
                vc();
                true
            }),
            env: Box::new(move |_| {
                env();
                Some("1".to_string())
            }),
            fits_code_page: Box::new(move |_| {
                fits();
                true
            }),
            short_path: Box::new(move |_| {
                short();
                None
            }),
        };
        (reads, asked)
    }

    fn fallback(text: &str) -> Result<PathBuf, CpuReason> {
        Err(CpuReason::Fallback(text.to_string()))
    }

    #[test]
    fn folder_to_load_passes_when_every_check_does() {
        let (reads, asked) = good();
        assert_eq!(folder_to_load(&reads), Ok("dir".into()));
        assert_eq!(*asked.borrow(), ["add-on", "vc", "env", "code page"]);
    }

    #[test]
    fn folder_to_load_without_an_add_on_asks_nothing_else() {
        let (mut reads, asked) = good();
        reads.addon = Box::new(|| AddonState::Absent);
        assert_eq!(folder_to_load(&reads), Err(CpuReason::NoAddon));
        assert!(asked.borrow().is_empty());
    }

    #[test]
    fn folder_to_load_refuses_another_version_and_a_damaged_add_on() {
        let (mut reads, asked) = good();
        reads.addon = Box::new(|| AddonState::OtherVersion {
            found: vec!["ort1".to_string()],
        });
        assert_eq!(
            folder_to_load(&reads),
            fallback("gpu add-on is for another version, run crystalline gpu install")
        );
        reads.addon = Box::new(|| AddonState::Damaged {
            file: "dxcompiler.dll".to_string(),
            problem: FileProblem::WrongDigest,
        });
        assert_eq!(
            folder_to_load(&reads),
            fallback("gpu add-on is damaged: dxcompiler.dll")
        );
        assert!(asked.borrow().is_empty());
    }

    #[test]
    fn folder_to_load_names_the_missing_vc_files_and_the_installer() {
        let (mut reads, asked) = good();
        reads.vc_file = Box::new(|name| !name.starts_with("VCRUNTIME"));
        assert_eq!(
            folder_to_load(&reads),
            fallback(
                "the Visual C++ runtime is missing (VCRUNTIME140.dll, VCRUNTIME140_1.dll), \
                 install it from https://aka.ms/vs/17/release/vc_redist.x64.exe"
            )
        );
        assert_eq!(*asked.borrow(), ["add-on"]);
    }

    #[test]
    fn folder_to_load_refuses_without_the_telemetry_switch() {
        let (mut reads, asked) = good();
        reads.env = Box::new(|_| None);
        assert_eq!(
            folder_to_load(&reads),
            fallback("telemetry could not be switched off, the add-on is not loaded")
        );
        assert_eq!(*asked.borrow(), ["add-on", "vc"]);
    }

    #[test]
    fn folder_to_load_takes_the_short_path_or_names_the_folder() {
        let (mut reads, _) = good();
        reads.fits_code_page = Box::new(|path| path == Path::new("short"));
        reads.short_path = Box::new(|_| Some("short".into()));
        assert_eq!(folder_to_load(&reads), Ok("short".into()));
        reads.short_path = Box::new(|_| None);
        assert_eq!(
            folder_to_load(&reads),
            fallback("the add-on folder dir has letters that the graphics plug-in cannot read")
        );
    }

    #[test]
    fn folder_to_load_is_for_dlls_that_the_add_on_pins() {
        for name in [RUNTIME_DLL, PLUGIN_DLL] {
            assert!(pinned_files().iter().any(|f| f.name == name), "{name}");
        }
    }
}
