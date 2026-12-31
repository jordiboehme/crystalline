//! What must hold before a DLL of the GPU add-on is loaded. Every function
//! here decides on facts it is given; the Windows calls that read them are
//! elsewhere.

use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};

use crystalline_core::addon::{AddonState, FileProblem};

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

/// The oldest version of [`VC_RUNTIME_FILES`] that the add-on's DLLs work
/// with.
///
/// Microsoft's rule: the runtime must be at least as new as the newest build
/// tools of any DLL that uses it. An older one can end the process, because
/// since 14.40 a DLL no longer sets its mutexes up through the runtime, and
/// the first lock in an older runtime then reads a null pointer.
///
/// It belongs to the DLLs in `crates/core/src/addon/pins.txt`. For the next
/// version of the add-on, read the linker version of each DLL and take the
/// highest: `objdump -p <file>.dll | grep LinkerVersion`, or
/// `dumpbin /headers`. The test `the_minimum_is_the_newest_linker_version`
/// compares it with the installed add-on.
pub const VC_RUNTIME_MINIMUM: VcVersion = VcVersion(14, 44);

/// The first two numbers of a file version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct VcVersion(pub u16, pub u16);

impl fmt::Display for VcVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.0, self.1)
    }
}

/// What is known about one of [`VC_RUNTIME_FILES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcFile {
    Missing,
    Version(VcVersion),
    /// It is there, and its version cannot be read.
    Unreadable,
}

/// Microsoft's installer of [`VC_RUNTIME_FILES`].
pub const VC_RUNTIME_INSTALLER: &str = "https://aka.ms/vs/17/release/vc_redist.x64.exe";

/// The documented variable that turns the telemetry of ONNX Runtime off, and
/// the value that does it. It stops the uploader, which only the graphics
/// plug-in has. The plug-in reads it when its uploader starts, which is at
/// the first error, and `onnxruntime.dll` reads [`TRACING_SWITCH`] when it is
/// loaded. So the program sets both as the first thing in `main` and never
/// changes them.
pub const TELEMETRY_SWITCH: (&str, &str) = ("ORT_DISABLE_TELEMETRY", "1");

/// The variable that keeps `onnxruntime.dll` from the tracing of Windows.
///
/// It is an internal signal of ONNX Runtime's own unit tests and not
/// documented. We need it because the library writes three events there at
/// each load (its version, the processor and the memory of this machine) and
/// ignores [`TELEMETRY_SWITCH`]. In 1.32.0 only the telemetry reads it. The
/// next version may change that, so the CI job `gpu-addon` looks for the
/// events (`crates/index/tests/it/onnx_telemetry.rs`).
pub const TRACING_SWITCH: (&str, &str) = ("ORT_RUNNING_UNIT_TESTS", "1");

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

/// Why the installed Visual C++ runtime cannot be used, or `None` when it
/// can. Every file counts: one installer brings them all in one version, but
/// another program can have replaced a single one.
pub fn vc_runtime_problem(read: impl Fn(&str) -> VcFile) -> Option<String> {
    let (mut missing, mut unreadable, mut old) = (Vec::new(), Vec::new(), Vec::new());
    for name in VC_RUNTIME_FILES {
        match read(name) {
            VcFile::Missing => missing.push(name.to_string()),
            VcFile::Unreadable => unreadable.push(name.to_string()),
            VcFile::Version(version) if version < VC_RUNTIME_MINIMUM => {
                old.push(format!("{name} {version}"));
            }
            VcFile::Version(_) => {}
        }
    }
    let why = if !missing.is_empty() {
        format!("the Visual C++ runtime is missing ({})", missing.join(", "))
    } else if !old.is_empty() {
        format!(
            "the Visual C++ runtime is too old ({}, {VC_RUNTIME_MINIMUM} is needed)",
            old.join(", ")
        )
    } else if !unreadable.is_empty() {
        format!(
            "the version of the Visual C++ runtime cannot be read ({})",
            unreadable.join(", ")
        )
    } else {
        return None;
    };
    Some(format!("{why}, install it from {VC_RUNTIME_INSTALLER}"))
}

/// Whether [`TELEMETRY_SWITCH`] and [`TRACING_SWITCH`] are in place. The DLLs
/// accept more values; only the one the program sets counts here.
pub fn telemetry_is_off(read: impl Fn(&str) -> Option<String>) -> bool {
    missing_switches(read).is_empty()
}

fn missing_switches(read: impl Fn(&str) -> Option<String>) -> Vec<&'static str> {
    [TELEMETRY_SWITCH, TRACING_SWITCH]
        .into_iter()
        .filter(|(name, off)| read(name).as_deref() != Some(*off))
        .map(|(name, _)| name)
        .collect()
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

/// A DLL of the add-on that could not be opened for holding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotHeld {
    pub file: &'static str,
    /// Another program has it open in a way that forbids it.
    pub in_use: bool,
}

/// What [`folder_to_load`] needs from the system. The program always uses the
/// real calls; a test replaces one of them.
pub struct Reads {
    /// The folder of the installed add-on.
    pub folder: PathBuf,
    /// Opens the DLLs in the folder so that nobody can change them as long as
    /// the files are open.
    pub hold: Read<Path, Result<Vec<File>, NotHeld>>,
    /// Waits before the add-on is looked at once more.
    pub pause: Box<dyn Fn()>,
    /// The state of the installed add-on.
    pub addon: Box<dyn Fn() -> AddonState>,
    /// A file of the Visual C++ runtime.
    pub vc_file: Read<str, VcFile>,
    /// A variable of this process's environment.
    pub env: Read<str, Option<String>>,
    /// Whether a path can be written in the code page of Windows.
    pub fits_code_page: Read<Path, bool>,
    /// The short path of a folder.
    pub short_path: Read<Path, Option<PathBuf>>,
    /// Makes Windows look for a DLL without a path only in its system
    /// directory and in folders that code in this process added, for the rest
    /// of this process. `false` when it did not work.
    pub only_system_dlls: Box<dyn Fn() -> bool>,
}

/// The checked folder of the add-on and its DLLs, held open.
///
/// A scanner or an install that just ends can have a file open for a moment,
/// and the answer stays until the program is started again. So a file that
/// could not be opened gets a second look.
fn held_add_on(reads: &Reads) -> Result<(PathBuf, Vec<File>), CpuReason> {
    // Opened before the check, so that nothing can change in between.
    let look = || ((reads.hold)(&reads.folder), (reads.addon)());
    let (mut held, mut state) = look();
    let there = matches!(state, AddonState::Ready { .. } | AddonState::Damaged { .. });
    if held.is_err() && there {
        (reads.pause)();
        (held, state) = look();
    }
    match (state, held) {
        (AddonState::Ready { dir }, Ok(held)) => Ok((dir, held)),
        (AddonState::Ready { .. }, Err(not)) => Err(if not.in_use {
            unreadable(not.file)
        } else {
            damaged(not.file)
        }),
        (state, _) => Err(addon_refusal(&state).unwrap_or(CpuReason::NoAddon)),
    }
}

fn unreadable(file: &str) -> CpuReason {
    CpuReason::Fallback(format!(
        "gpu add-on cannot be read now: {file}, maybe another program uses it, restart \
         Crystalline to try again"
    ))
}

fn damaged(file: &str) -> CpuReason {
    CpuReason::Fallback(format!(
        "gpu add-on is damaged: {file}, run crystalline gpu install"
    ))
}

/// Why an add-on in this state is not loaded; `None` when it is complete.
pub(crate) fn addon_refusal(state: &AddonState) -> Option<CpuReason> {
    match state {
        AddonState::Ready { .. } => None,
        AddonState::Absent => Some(CpuReason::NoAddon),
        AddonState::OtherVersion { .. } => Some(CpuReason::Fallback(
            "gpu add-on is for another version, run crystalline gpu install".to_string(),
        )),
        AddonState::Damaged {
            file,
            problem: FileProblem::Unreadable(_),
        } => Some(unreadable(file)),
        AddonState::Damaged { file, .. } => Some(damaged(file)),
    }
}

/// The path of the add-on's folder that the plug-in can read.
fn readable_path(reads: &Reads, dir: &Path) -> Result<PathBuf, CpuReason> {
    match load_path(dir, &reads.fits_code_page, &reads.short_path) {
        LoadPath::AsIs(path) | LoadPath::Short(path) => Ok(path),
        LoadPath::Unusable => Err(CpuReason::PlugIn(format!(
            "the add-on folder {} has letters that the graphics plug-in cannot read",
            dir.display()
        ))),
    }
}

/// What the checks after the add-on's own state have against a load from
/// `dir`, in their order. Each one is made only when its answer is taken, and
/// none changes anything.
pub(crate) fn refusals<'a>(
    reads: &'a Reads,
    dir: &'a Path,
) -> impl Iterator<Item = CpuReason> + 'a {
    type Check = fn(&Reads, &Path) -> Option<CpuReason>;
    let checks: [Check; 3] = [
        |reads, _| vc_runtime_problem(&reads.vc_file).map(CpuReason::Fallback),
        |reads, _| {
            let missing = missing_switches(&reads.env);
            (!missing.is_empty()).then(|| {
                CpuReason::Fallback(format!(
                    "telemetry could not be switched off ({} not set to 1), the add-on is not \
                     loaded",
                    missing.join(" and ")
                ))
            })
        },
        |reads, dir| readable_path(reads, dir).err(),
    ];
    checks
        .into_iter()
        .filter_map(move |check| check(reads, dir))
}

/// The answer of [`folder_to_load`].
#[derive(Debug)]
pub struct Folder {
    /// Where the DLLs are loaded from.
    pub path: PathBuf,
    /// Why the graphics plug-in cannot be loaded from there. The library
    /// alone can.
    pub no_plug_in: Option<CpuReason>,
    /// The DLLs, held open.
    pub held: Vec<File>,
}

/// Runs every check that must pass before a DLL is loaded, and gives the
/// folder to load from with its DLLs held open. The first check that fails is
/// the reason, and the later ones are not asked.
pub fn folder_to_load(reads: &Reads) -> Result<Folder, CpuReason> {
    let (dir, held) = held_add_on(reads)?;
    let mut no_plug_in = None;
    for reason in refusals(reads, &dir) {
        if !reason.closes_only_the_card() {
            return Err(reason);
        }
        no_plug_in = Some(reason);
    }
    let path = readable_path(reads, &dir).unwrap_or(dir);
    // Last, because it holds for the rest of the process.
    if !(reads.only_system_dlls)() {
        return Err(CpuReason::Fallback(
            "Windows could not be told to load other libraries from its own folder only"
                .to_string(),
        ));
    }
    Ok(Folder {
        path,
        no_plug_in,
        held,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crystalline_core::addon::pinned_files;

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

    /// The problem when `odd` is the state of one file and the others are new
    /// enough.
    fn vc_problem(odd: (&str, VcFile)) -> Option<String> {
        vc_runtime_problem(|name| match odd {
            (file, state) if file == name => state,
            _ => VcFile::Version(VC_RUNTIME_MINIMUM),
        })
    }

    #[test]
    fn a_vc_runtime_that_is_missing_names_exactly_the_absent_files() {
        for name in VC_RUNTIME_FILES {
            assert_eq!(
                vc_problem((name, VcFile::Missing)).unwrap(),
                format!(
                    "the Visual C++ runtime is missing ({name}), install it from \
                     https://aka.ms/vs/17/release/vc_redist.x64.exe"
                )
            );
        }
        let all = vc_runtime_problem(|_| VcFile::Missing).unwrap();
        assert!(all.contains(&VC_RUNTIME_FILES.join(", ")), "{all}");
    }

    #[test]
    fn a_vc_runtime_that_is_older_than_the_dlls_is_refused_in_every_file() {
        for name in VC_RUNTIME_FILES {
            for (version, text) in [((14, 43), "14.43"), ((14, 0), "14.0"), ((13, 99), "13.99")] {
                let file = VcFile::Version(VcVersion(version.0, version.1));
                assert_eq!(
                    vc_problem((name, file)),
                    Some(format!(
                        "the Visual C++ runtime is too old ({name} {text}, 14.44 is needed), \
                         install it from https://aka.ms/vs/17/release/vc_redist.x64.exe"
                    ))
                );
            }
        }
    }

    #[test]
    fn a_vc_runtime_of_the_same_version_or_a_newer_one_is_fine() {
        for (major, minor) in [(14, 44), (14, 45), (14, 52), (15, 0)] {
            let version = VcVersion(major, minor);
            assert_eq!(vc_runtime_problem(|_| VcFile::Version(version)), None);
        }
    }

    #[test]
    fn a_vc_runtime_with_an_unreadable_version_is_refused() {
        for name in VC_RUNTIME_FILES {
            assert_eq!(
                vc_problem((name, VcFile::Unreadable)),
                Some(format!(
                    "the version of the Visual C++ runtime cannot be read ({name}), \
                     install it from https://aka.ms/vs/17/release/vc_redist.x64.exe"
                ))
            );
        }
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
        let both = ["ORT_DISABLE_TELEMETRY", "ORT_RUNNING_UNIT_TESTS"];
        assert!(telemetry_is_off(|name| both
            .contains(&name)
            .then(|| "1".to_string())));
        for alone in both {
            assert!(!telemetry_is_off(
                |name| (name == alone).then(|| "1".to_string())
            ));
        }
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
        let (hold, pause, addon, vc, env, fits, short, search) = (
            note("hold"),
            note("pause"),
            note("add-on"),
            note("vc"),
            note("env"),
            note("code page"),
            note("short path"),
            note("search"),
        );
        let reads = Reads {
            folder: "dir".into(),
            hold: Box::new(move |_| {
                hold();
                Ok(Vec::new())
            }),
            pause: Box::new(pause),
            addon: Box::new(move || {
                addon();
                AddonState::Ready { dir: "dir".into() }
            }),
            vc_file: Box::new(move |_| {
                vc();
                VcFile::Version(VC_RUNTIME_MINIMUM)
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
            only_system_dlls: Box::new(move || {
                search();
                true
            }),
        };
        (reads, asked)
    }

    /// The answer of [`folder_to_load`] without the held files.
    fn folder(reads: &Reads) -> Result<PathBuf, CpuReason> {
        folder_to_load(reads).map(|folder| folder.path)
    }

    fn fallback(text: &str) -> Result<PathBuf, CpuReason> {
        Err(CpuReason::Fallback(text.to_string()))
    }

    fn damaged(file: &str, problem: FileProblem) -> AddonState {
        AddonState::Damaged {
            file: file.to_string(),
            problem,
        }
    }

    /// Gives the first answer once and then always the second.
    fn first_then<T: Clone + 'static>(first: T, then: T) -> impl Fn() -> T {
        let first = RefCell::new(Some(first));
        move || first.borrow_mut().take().unwrap_or_else(|| then.clone())
    }

    const IN_USE: NotHeld = NotHeld {
        file: "dxcompiler.dll",
        in_use: true,
    };

    #[test]
    fn folder_to_load_passes_when_every_check_does() {
        let (reads, asked) = good();
        assert_eq!(folder(&reads), Ok("dir".into()));
        assert_eq!(
            *asked.borrow(),
            ["hold", "add-on", "vc", "env", "code page", "search"]
        );
    }

    #[test]
    fn folder_to_load_without_an_add_on_asks_nothing_else() {
        let (mut reads, asked) = good();
        reads.addon = Box::new(|| AddonState::Absent);
        reads.hold = Box::new(|_| {
            Err(NotHeld {
                file: "dxcompiler.dll",
                in_use: false,
            })
        });
        assert_eq!(folder(&reads), Err(CpuReason::NoAddon));
        assert!(asked.borrow().is_empty());
    }

    #[test]
    fn folder_to_load_refuses_another_version_and_a_damaged_add_on() {
        let (mut reads, asked) = good();
        reads.addon = Box::new(|| AddonState::OtherVersion {
            found: vec!["ort1".to_string()],
        });
        assert_eq!(
            folder(&reads),
            fallback("gpu add-on is for another version, run crystalline gpu install")
        );
        reads.addon = Box::new(|| damaged("dxcompiler.dll", FileProblem::WrongDigest));
        assert_eq!(
            folder(&reads),
            fallback("gpu add-on is damaged: dxcompiler.dll, run crystalline gpu install")
        );
        // A wrong content does not get better, so nothing waits for it.
        assert_eq!(*asked.borrow(), ["hold"]);
    }

    #[test]
    fn folder_to_load_looks_again_at_a_file_that_was_busy() {
        let (mut reads, asked) = good();
        let hold = first_then(Some(IN_USE), None);
        reads.hold = Box::new(move |_| hold().map_or(Ok(Vec::new()), Err));
        assert_eq!(folder(&reads), Ok("dir".into()));
        assert_eq!(asked.borrow()[..3], ["add-on", "pause", "add-on"]);

        // The check could not read it either.
        let (mut reads, asked) = good();
        let hold = first_then(Some(IN_USE), None);
        reads.hold = Box::new(move |_| hold().map_or(Ok(Vec::new()), Err));
        let state = first_then(
            damaged(
                "dxcompiler.dll",
                FileProblem::Unreadable("busy".to_string()),
            ),
            AddonState::Ready { dir: "dir".into() },
        );
        reads.addon = Box::new(state);
        assert_eq!(folder(&reads), Ok("dir".into()));
        assert_eq!(asked.borrow()[0], "pause");
    }

    #[test]
    fn folder_to_load_says_that_a_file_stays_in_use() {
        for state in [
            AddonState::Ready { dir: "dir".into() },
            damaged(
                "dxcompiler.dll",
                FileProblem::Unreadable("busy".to_string()),
            ),
        ] {
            let (mut reads, asked) = good();
            reads.hold = Box::new(|_| Err(IN_USE));
            reads.addon = Box::new(move || state.clone());
            assert_eq!(
                folder(&reads),
                fallback(
                    "gpu add-on cannot be read now: dxcompiler.dll, maybe another program uses \
                     it, restart Crystalline to try again"
                )
            );
            assert_eq!(*asked.borrow(), ["pause"]);
        }
    }

    #[test]
    fn folder_to_load_calls_a_file_damaged_that_is_not_only_busy() {
        let (mut reads, _) = good();
        reads.hold = Box::new(|_| Err(IN_USE));
        reads.addon = Box::new(|| damaged("onnxruntime.dll", FileProblem::WrongSize));
        assert_eq!(
            folder(&reads),
            fallback("gpu add-on is damaged: onnxruntime.dll, run crystalline gpu install")
        );
        reads.hold = Box::new(|_| {
            Err(NotHeld {
                file: "dxcompiler.dll",
                in_use: false,
            })
        });
        reads.addon = Box::new(|| AddonState::Ready { dir: "dir".into() });
        assert_eq!(
            folder(&reads),
            fallback("gpu add-on is damaged: dxcompiler.dll, run crystalline gpu install")
        );
    }

    #[test]
    fn folder_to_load_names_the_missing_vc_files_and_the_installer() {
        let (mut reads, asked) = good();
        reads.vc_file = Box::new(|name| match name.starts_with("VCRUNTIME") {
            true => VcFile::Missing,
            false => VcFile::Version(VC_RUNTIME_MINIMUM),
        });
        assert_eq!(
            folder(&reads),
            fallback(
                "the Visual C++ runtime is missing (VCRUNTIME140.dll, VCRUNTIME140_1.dll), \
                 install it from https://aka.ms/vs/17/release/vc_redist.x64.exe"
            )
        );
        assert_eq!(*asked.borrow(), ["hold", "add-on"]);
    }

    #[test]
    fn folder_to_load_refuses_when_other_folders_cannot_be_taken_out_of_the_search() {
        let (mut reads, asked) = good();
        reads.only_system_dlls = Box::new(|| false);
        assert_eq!(
            folder(&reads),
            fallback("Windows could not be told to load other libraries from its own folder only")
        );
        assert_eq!(
            *asked.borrow(),
            ["hold", "add-on", "vc", "env", "code page"]
        );
    }

    #[test]
    fn folder_to_load_refuses_without_the_telemetry_switch() {
        let (mut reads, asked) = good();
        for (set, missing) in [
            ("", "ORT_DISABLE_TELEMETRY and ORT_RUNNING_UNIT_TESTS"),
            ("ORT_DISABLE_TELEMETRY", "ORT_RUNNING_UNIT_TESTS"),
            ("ORT_RUNNING_UNIT_TESTS", "ORT_DISABLE_TELEMETRY"),
        ] {
            asked.borrow_mut().clear();
            reads.env = Box::new(move |name| (name == set).then(|| "1".to_string()));
            assert_eq!(
                folder(&reads),
                fallback(&format!(
                    "telemetry could not be switched off ({missing} not set to 1), \
                     the add-on is not loaded"
                ))
            );
            assert_eq!(*asked.borrow(), ["hold", "add-on", "vc"]);
        }
    }

    #[test]
    fn folder_to_load_takes_the_short_path_or_names_the_folder() {
        let (mut reads, _) = good();
        reads.fits_code_page = Box::new(|path| path == Path::new("short"));
        reads.short_path = Box::new(|_| Some("short".into()));
        let folder = folder_to_load(&reads).unwrap();
        assert_eq!((folder.path, folder.no_plug_in), ("short".into(), None));
        // The library itself reads any path.
        reads.short_path = Box::new(|_| None);
        let folder = folder_to_load(&reads).unwrap();
        assert_eq!(folder.path, Path::new("dir"));
        let why = "the add-on folder dir has letters that the graphics plug-in cannot read";
        let why = CpuReason::PlugIn(why.to_string());
        assert_eq!(folder.no_plug_in, Some(why));
    }

    #[test]
    fn folder_to_load_is_for_dlls_that_the_add_on_pins() {
        for name in [RUNTIME_DLL, PLUGIN_DLL] {
            assert!(pinned_files().iter().any(|f| f.name == name), "{name}");
        }
    }
}
