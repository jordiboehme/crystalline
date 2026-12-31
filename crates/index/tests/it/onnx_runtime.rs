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
use crystalline_core::config;
use crystalline_index::CpuReason;
use crystalline_index::onnx::guard::{
    PLUGIN_DLL, RUNTIME_DLL, Reads, TELEMETRY_SWITCH, TRACING_SWITCH, VC_RUNTIME_FILES,
    VC_RUNTIME_INSTALLER, VC_RUNTIME_MINIMUM, VcFile, VcVersion,
};
use crystalline_index::onnx::runtime::{Runtime, load_with, runtime};
use crystalline_index::onnx::win;

/// The shader compiler, which the plug-in loads when the first session starts.
const COMPILER_DLL: &str = "dxcompiler.dll";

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
        .envs([TELEMETRY_SWITCH, TRACING_SWITCH])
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
    println!("{said}");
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

/// Copies the installed add-on into another state folder.
fn copy_add_on(state_dir: &Path, other: &Path) {
    let to = addon::addon_dir(other);
    std::fs::create_dir_all(&to).unwrap();
    for entry in std::fs::read_dir(addon::addon_dir(state_dir)).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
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
    copy_add_on(state_dir, copy.path());
    let path = addon::addon_dir(copy.path()).join(file);
    let mut bytes = std::fs::read(&path).unwrap();
    change(&mut bytes);
    std::fs::write(&path, bytes).unwrap();
    copy
}

/// The version of the linker that made a DLL, from its header.
fn linker_version(dll: &Path) -> VcVersion {
    let bytes = std::fs::read(dll).unwrap();
    let header = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
    assert_eq!(&bytes[header..header + 4], b"PE\0\0", "{}", dll.display());
    // After the mark come 20 bytes of the file header and a number of two.
    VcVersion(bytes[header + 26].into(), bytes[header + 27].into())
}

#[test]
fn the_runtime_loads_and_lists_a_cpu_device() {
    in_child("the_runtime_loads_and_lists_a_cpu_device", |state_dir| {
        let runtime = load_with(&Reads::system(state_dir)).unwrap();
        assert!(win::is_loaded(RUNTIME_DLL));
        // The CPU needs no plug-in, and neither it nor the compiler comes.
        assert!(runtime.cpu_device().is_ok());
        assert!(!win::is_loaded(PLUGIN_DLL) && !win::is_loaded(COMPILER_DLL));
        let devices = runtime.devices().unwrap();
        assert!(win::is_loaded(PLUGIN_DLL));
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
        println!(
            "{runtime:?}, Developer Mode {:?}, Visual C++ {:?}",
            runtime.developer_mode(),
            win::vc_runtime_version()
        );
        for name in VC_RUNTIME_FILES {
            println!("{name} {:?}", win::vc_file(name));
        }
    });
}

#[test]
fn two_threads_get_the_one_runtime_and_the_process_ends_well() {
    in_child(
        "two_threads_get_the_one_runtime_and_the_process_ends_well",
        |state_dir| {
            // In a test this is a new folder of this process.
            copy_add_on(state_dir, &config::state_dir().unwrap());
            let start = std::sync::Barrier::new(2);
            let load = || {
                start.wait();
                let runtime = runtime().unwrap();
                runtime.devices().unwrap();
                std::ptr::from_ref(runtime) as usize
            };
            let (a, b) = std::thread::scope(|threads| {
                let (a, b) = (threads.spawn(load), threads.spawn(load));
                (a.join().unwrap(), b.join().unwrap())
            });
            assert_eq!(a, b);
            assert!(win::is_loaded(RUNTIME_DLL) && win::is_loaded(PLUGIN_DLL));
            // Nothing ever drops the runtime. The process now ends with both
            // DLLs loaded, and the parent looks at its exit code.
        },
    );
}

#[test]
fn a_library_without_a_path_comes_from_windows_only() {
    in_child(
        "a_library_without_a_path_comes_from_windows_only",
        |state_dir| {
            let (here, on_path) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let added = tempfile::tempdir().unwrap();
            let system = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32");
            let any_dll = system.join("version.dll");
            for (dir, name) in [
                (&here, "ct_here_before.dll"),
                (&here, "ct_here_after.dll"),
                (&on_path, "ct_path_before.dll"),
                (&on_path, "ct_path_after.dll"),
                (&added, "ct_added.dll"),
            ] {
                std::fs::copy(&any_dll, dir.path().join(name)).unwrap();
            }
            // Beside this program, and gone when the test ends.
            let program = std::env::current_exe().unwrap();
            let beside = ["ct_beside_before.dll", "ct_beside_after.dll"].map(|name| {
                let path = program.with_file_name(name);
                std::fs::copy(&any_dll, &path).unwrap();
                tempfile::TempPath::try_from_path(path).unwrap()
            });
            std::env::set_current_dir(here.path()).unwrap();
            let mut path = on_path.path().as_os_str().to_owned();
            path.push(";");
            path.push(std::env::var_os("PATH").unwrap_or_default());
            // SAFETY: on Windows the environment may be changed at any time.
            unsafe { std::env::set_var("PATH", path) };

            // Without the setting Windows finds all three, so the test can
            // fail.
            assert!(win::load_by_name("ct_here_before.dll"));
            assert!(win::load_by_name("ct_path_before.dll"));
            assert!(win::load_by_name("ct_beside_before.dll"));

            let _runtime = load_with(&Reads::system(state_dir)).unwrap();
            assert!(!win::load_by_name("ct_here_after.dll"));
            assert!(!win::load_by_name("ct_path_after.dll"));
            assert!(!win::load_by_name("ct_beside_after.dll"));
            drop(beside);
            // A folder that somebody added on purpose is still searched.
            assert!(!win::load_by_name("ct_added.dll"));
            assert!(win::add_library_folder(added.path()));
            assert!(win::load_by_name("ct_added.dll"));
            // A DLL of Windows still loads by its name.
            assert!(win::load_by_name("cabinet.dll"));

            foreign_dxil(state_dir, here.path());
            load_the_compiler(state_dir);
            assert_eq!(win::is_loaded(DXIL_DLL), system.join(DXIL_DLL).is_file());
        },
    );
}

/// The library that the shader compiler asks for by its plain name while it
/// is loaded. The add-on has none.
const DXIL_DLL: &str = "dxil.dll";

/// Puts a library of that name into `folder` which the compiler accepts:
/// another copy of itself. It drops one without the right function again.
fn foreign_dxil(state_dir: &Path, folder: &Path) {
    let compiler = addon::addon_dir(state_dir).join(COMPILER_DLL);
    std::fs::copy(compiler, folder.join(DXIL_DLL)).unwrap();
}

fn load_the_compiler(state_dir: &Path) {
    let compiler = addon::addon_dir(state_dir).join(COMPILER_DLL);
    assert!(win::load_like_the_plugin(&compiler));
}

/// Why `only_system_dlls` is there. When this fails, the compiler of a new
/// version of the add-on may no longer do it.
#[test]
fn the_shader_compiler_alone_takes_a_library_from_the_current_folder() {
    in_child(
        "the_shader_compiler_alone_takes_a_library_from_the_current_folder",
        |state_dir| {
            let here = tempfile::tempdir().unwrap();
            foreign_dxil(state_dir, here.path());
            std::env::set_current_dir(here.path()).unwrap();
            load_the_compiler(state_dir);
            assert!(win::is_loaded(DXIL_DLL));
        },
    );
}

#[test]
fn the_minimum_is_the_newest_linker_version() {
    in_child("the_minimum_is_the_newest_linker_version", |state_dir| {
        let newest = addon::pinned_files()
            .iter()
            .filter(|file| file.name.ends_with(".dll"))
            .map(|file| linker_version(&addon::addon_dir(state_dir).join(file.name)))
            .max();
        assert_eq!(newest, Some(VC_RUNTIME_MINIMUM));
    });
}

// Each of the next three looks at the add-on twice, which hashes all of it
// twice. So each has a child, and its time limit, of its own.

/// A load while another program has a DLL open like this.
fn refused_while_open(state_dir: &Path, write: bool, share: u32) {
    use std::os::windows::fs::OpenOptionsExt;
    let copy = changed_copy(state_dir, PLUGIN_DLL, |_| {});
    let dll = addon::addon_dir(copy.path()).join(PLUGIN_DLL);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(write).share_mode(share);
    let _open = options.open(&dll).unwrap();
    assert_eq!(
        refused(load_with(&Reads::system(copy.path()))),
        format!(
            "gpu add-on cannot be read now: {PLUGIN_DLL}, maybe another program uses it, \
             restart Crystalline to try again"
        )
    );
    nothing_is_loaded();
}

#[test]
fn a_dll_that_another_program_writes_is_in_use_and_not_damaged() {
    in_child(
        "a_dll_that_another_program_writes_is_in_use_and_not_damaged",
        // Shared with everybody (1 + 2 + 4).
        |state_dir| refused_while_open(state_dir, true, 7),
    );
}

#[test]
fn a_dll_that_another_program_shares_with_nobody_is_in_use_and_not_damaged() {
    in_child(
        "a_dll_that_another_program_shares_with_nobody_is_in_use_and_not_damaged",
        |state_dir| refused_while_open(state_dir, false, 0),
    );
}

#[test]
fn a_dll_that_another_program_closes_in_time_is_loaded() {
    in_child(
        "a_dll_that_another_program_closes_in_time_is_loaded",
        |state_dir| {
            let copy = changed_copy(state_dir, PLUGIN_DLL, |_| {});
            let dll = addon::addon_dir(copy.path()).join(PLUGIN_DLL);
            // Closed while the load waits to look again.
            let open = std::cell::RefCell::new(Some(
                std::fs::OpenOptions::new().write(true).open(&dll).unwrap(),
            ));
            let reads = Reads {
                pause: Box::new(move || drop(open.borrow_mut().take())),
                ..Reads::system(copy.path())
            };
            load_with(&reads).unwrap();
        },
    );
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
            // The plug-in is not loaded yet, and held all the same.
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
                format!("gpu add-on is damaged: {file}, run crystalline gpu install")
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
            // The library itself is fine, so the CPU can still be used.
            let runtime = load_with(&reads).unwrap();
            let Err(CpuReason::Fallback(why)) = runtime.devices() else {
                panic!("{:?}", runtime.devices());
            };
            assert!(runtime.cpu_device().is_ok());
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
            vc_file: Box::new(move |name| match folder.join(name).is_file() {
                true => VcFile::Unreadable,
                false => VcFile::Missing,
            }),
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
fn an_old_vc_runtime_loads_nothing() {
    in_child("an_old_vc_runtime_loads_nothing", |state_dir| {
        let reads = Reads {
            vc_file: Box::new(|_| VcFile::Version(VcVersion(14, 36))),
            ..Reads::system(state_dir)
        };
        let why = refused(load_with(&reads));
        assert!(why.contains("MSVCP140.dll 14.36"), "{why}");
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
            unsafe { std::env::remove_var(TRACING_SWITCH.0) };
            assert_eq!(
                refused(load_with(&Reads::system(state_dir))),
                "telemetry could not be switched off (ORT_RUNNING_UNIT_TESTS not set to 1), \
                 the add-on is not loaded"
            );
            nothing_is_loaded();
        },
    );
}
