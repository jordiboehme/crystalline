//! The real DLLs of the GPU add-on, on Windows x64 only.
//!
//! `CRYSTALLINE_TEST_GPU_ADDON` names a state folder with the add-on
//! installed (the folder that holds `addons`). Without it these tests say
//! that they skip and pass.
//!
//! A process can load ONNX Runtime once, and the telemetry switch must be
//! there from its start, so the body of every test runs in a child process.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crystalline_core::addon::{self, AddonState};
use crystalline_index::CpuReason;
use crystalline_index::onnx::guard::{
    PLUGIN_DLL, RUNTIME_DLL, Reads, TELEMETRY_SWITCH, VC_RUNTIME_FILES, VC_RUNTIME_INSTALLER,
};
use crystalline_index::onnx::runtime::{Runtime, load_with};
use crystalline_index::onnx::win;

const ADDON: &str = "CRYSTALLINE_TEST_GPU_ADDON";
/// Set in the child process only.
const CHILD: &str = "CRYSTALLINE_TEST_ONNX_CHILD";
/// A load takes far less than a second, and a dialog waits forever.
const LIMIT: Duration = Duration::from_secs(30);

/// Runs `body` with the add-on's state folder in a child process that runs
/// only the test `name`.
fn in_child(name: &str, body: impl FnOnce(&Path)) {
    let Some(state_dir) = std::env::var_os(ADDON).map(PathBuf::from) else {
        eprintln!("SKIPPED {name}: {ADDON} does not name a state folder with the GPU add-on");
        return;
    };
    if std::env::var_os(CHILD).is_some() {
        return body(&state_dir);
    }
    // A wrong folder must not look like a skipped test.
    assert!(
        matches!(addon::inspect(&state_dir), AddonState::Ready { .. }),
        "{ADDON} names {}: {:?}",
        state_dir.display(),
        addon::inspect(&state_dir)
    );
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("child.log");
    let file = std::fs::File::create(&log).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([&format!("onnx_runtime::{name}"), "--exact", "--nocapture"])
        .env(CHILD, "1")
        .env(TELEMETRY_SWITCH.0, TELEMETRY_SWITCH.1)
        .stdin(Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .spawn()
        .unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if started.elapsed() > LIMIT {
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let said = String::from_utf8_lossy(&std::fs::read(&log).unwrap()).into_owned();
    let status = status.unwrap_or_else(|| panic!("the child hangs, a dialog is open?\n{said}"));
    assert!(status.success(), "{status}\n{said}");
    assert!(said.contains("1 passed"), "the child ran the test: {said}");
}

/// The reason text of a load that must fail.
fn refused(loaded: Result<Runtime, CpuReason>) -> String {
    match loaded {
        Err(CpuReason::Fallback(text)) => text,
        other => panic!("{other:?}"),
    }
}

fn nothing_is_loaded() {
    for name in [RUNTIME_DLL, PLUGIN_DLL] {
        assert!(!win::is_loaded(name), "{name} is loaded");
    }
}

/// Copies the installed add-on into a state folder of its own and changes
/// one file of the copy.
fn changed_copy(
    state_dir: &Path,
    file: &str,
    change: impl FnOnce(&mut Vec<u8>),
) -> tempfile::TempDir {
    let copy = tempfile::tempdir().unwrap();
    let to = addon::addon_dir(copy.path());
    std::fs::create_dir_all(&to).unwrap();
    for entry in std::fs::read_dir(addon::addon_dir(state_dir)).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
    let path = to.join(file);
    let mut bytes = std::fs::read(&path).unwrap();
    change(&mut bytes);
    std::fs::write(&path, bytes).unwrap();
    copy
}

#[test]
fn the_runtime_loads_and_lists_a_cpu_device() {
    in_child("the_runtime_loads_and_lists_a_cpu_device", |state_dir| {
        let runtime = load_with(&Reads::system(state_dir)).unwrap();
        assert!(win::is_loaded(RUNTIME_DLL) && win::is_loaded(PLUGIN_DLL));
        let devices = runtime.devices();
        assert!(
            devices
                .iter()
                .any(|d| d.provider == "CPUExecutionProvider" && !d.is_gpu),
            "{devices:?}"
        );
        assert_eq!(
            runtime.cpu_device().unwrap().ep().unwrap(),
            "CPUExecutionProvider"
        );
        assert!(runtime.webgpu_device(u64::MAX).is_err());
        assert_eq!(runtime.developer_mode(), win::read_developer_mode());
        println!("{runtime:?}, Visual C++ {:?}", win::vc_runtime_version());
    });
}

#[test]
fn nobody_can_change_a_dll_between_the_check_and_the_load() {
    in_child(
        "nobody_can_change_a_dll_between_the_check_and_the_load",
        |state_dir| {
            let copy = changed_copy(state_dir, PLUGIN_DLL, |_| {});
            let dir = addon::addon_dir(copy.path());
            let locked = move || {
                for file in addon::pinned_files() {
                    let path = dir.join(file.name);
                    if file.name.ends_with(".dll") {
                        let open = std::fs::OpenOptions::new().write(true).open(&path);
                        assert!(open.is_err(), "{} can be written", file.name);
                        let away = path.with_extension("away");
                        assert!(std::fs::rename(&path, away).is_err(), "{}", file.name);
                    }
                }
                assert!(std::fs::rename(&dir, dir.with_extension("away")).is_err());
            };
            let (root, check) = (copy.path().to_path_buf(), locked.clone());
            let reads = Reads {
                addon: Box::new(move || {
                    let state = addon::inspect(&root);
                    check();
                    state
                }),
                ..Reads::system(copy.path())
            };
            let _runtime = load_with(&reads).unwrap();
            // The shader compiler is not loaded yet, and held all the same.
            locked();
        },
    );
}

#[test]
fn a_damaged_add_on_loads_nothing() {
    in_child("a_damaged_add_on_loads_nothing", |state_dir| {
        for file in [PLUGIN_DLL, RUNTIME_DLL] {
            let copy = changed_copy(state_dir, file, |bytes| {
                let last = bytes.len() - 1;
                bytes[last] ^= 1;
            });
            assert_eq!(
                refused(load_with(&Reads::system(copy.path()))),
                format!("gpu add-on is damaged: {file}")
            );
            nothing_is_loaded();
        }
    });
}

#[test]
fn a_damaged_plugin_is_a_clean_error_with_dialogs_allowed() {
    in_child(
        "a_damaged_plugin_is_a_clean_error_with_dialogs_allowed",
        |state_dir| {
            let copy = changed_copy(state_dir, PLUGIN_DLL, |bytes| bytes[..1024].fill(b'x'));
            let dir = addon::addon_dir(copy.path());
            win::allow_error_dialogs();
            // The check of the files would refuse this one first.
            let reads = Reads {
                addon: Box::new(move || AddonState::Ready { dir: dir.clone() }),
                ..Reads::system(copy.path())
            };
            let why = refused(load_with(&reads));
            assert!(
                why.starts_with("the graphics plug-in did not load: "),
                "{why}"
            );
            assert!(!win::is_loaded(PLUGIN_DLL));
        },
    );
}

#[test]
fn a_missing_vc_file_names_the_file() {
    in_child("a_missing_vc_file_names_the_file", |state_dir| {
        let empty = tempfile::tempdir().unwrap();
        let folder = empty.path().to_path_buf();
        let reads = Reads {
            vc_file: Box::new(move |name| folder.join(name).is_file()),
            ..Reads::system(state_dir)
        };
        let why = refused(load_with(&reads));
        for name in VC_RUNTIME_FILES {
            assert!(why.contains(name), "{name}: {why}");
        }
        assert!(why.contains(VC_RUNTIME_INSTALLER), "{why}");
        nothing_is_loaded();
    });
}

#[test]
fn the_runtime_refuses_to_load_without_the_telemetry_switch() {
    in_child(
        "the_runtime_refuses_to_load_without_the_telemetry_switch",
        |state_dir| {
            // SAFETY: on Windows the environment may be changed at any time.
            unsafe { std::env::remove_var(TELEMETRY_SWITCH.0) };
            assert_eq!(
                refused(load_with(&Reads::system(state_dir))),
                "telemetry could not be switched off, the add-on is not loaded"
            );
            nothing_is_loaded();
        },
    );
}
