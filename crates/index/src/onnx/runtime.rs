//! Loads ONNX Runtime from the installed add-on, once for the process, after
//! every guard passed. Its graphics plug-in comes later and only when
//! somebody asks for the devices, so a process that may not use a card, as
//! with Windows Developer Mode, never has it.
//!
//! This is the only place in Crystalline that loads either DLL, and it loads
//! them by full path: Windows has an old `onnxruntime.dll` of its own.

use std::any::Any;
use std::error::Error as _;
use std::fs::File;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use crystalline_core::{addon, config};
use ort::LoadDynamicError;
use ort::device::Device;
use ort::environment::Environment;
use ort::logging::LogLevel;
use ort::memory::DeviceType;

use super::card::ListedDevice;
use super::guard::{
    DeveloperMode, Folder, NotHeld, PLUGIN_DLL, RUNTIME_DLL, Reads, folder_to_load,
};
#[cfg(windows)]
use super::win;
use super::{meta, names_the_library_log};
use crate::device::{CpuReason, acceleration_off};
#[cfg(feature = "local-embeddings")]
use {super::gpu::AddOn, std::sync::atomic::Ordering};

const CPU_PROVIDER: &str = "CPUExecutionProvider";

/// The log target of what ONNX Runtime itself says.
const LOG_TARGET: &str = "ort";

/// ONNX Runtime, loaded and ready for sessions on the CPU.
pub struct Runtime {
    environment: Environment,
    /// Where the plug-in is, or why it cannot be loaded.
    plug_in: Result<PathBuf, CpuReason>,
    /// What the library lists with the plug-in, once it was loaded.
    devices: OnceLock<Result<Vec<ListedDevice>, CpuReason>>,
    /// The library's own list grows when the plug-in comes, so nobody reads
    /// it in that moment.
    list: Mutex<()>,
    /// See [`hold`]. The graphics plug-in loads the shader compiler only when
    /// the first session starts, so the files are held as long as this lives.
    _held: Vec<File>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("devices", &self.devices)
            .finish_non_exhaustive()
    }
}

/// The add-on for the load of a model. A process that is not the daemon gets
/// the reason at once, without a look into the add-on's files: reading them
/// takes longer than most commands need for their one text with candle, and an
/// open library would be in the way of a `gpu install`.
#[cfg(feature = "local-embeddings")]
pub(crate) fn for_a_load<'a>() -> Result<&'a dyn AddOn, CpuReason> {
    let there = || {
        config::state_dir()
            .is_ok_and(|dir| std::path::absolute(addon::addon_dir(&dir)).is_ok_and(|a| a.is_dir()))
    };
    super::candidate::only_in_the_daemon(
        super::CARD_ALLOWED.load(Ordering::Relaxed),
        acceleration_off(),
        there,
        || runtime().map(|runtime| runtime as &dyn AddOn),
    )
}

/// The runtime of this process. The first call checks and loads the add-on,
/// and every later one gets the same answer: a process can load the library
/// only once.
///
/// The first call reads and hashes about 53 MB, so never make it on an async
/// thread.
///
/// After an `Err` nothing may call into `ort`. Without a loaded library its
/// functions, and even making one of its errors, look for an
/// `onnxruntime.dll` by name, and Windows has one.
pub fn runtime() -> Result<&'static Runtime, CpuReason> {
    static RUNTIME: OnceLock<Result<Runtime, CpuReason>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            // Switched off: nothing even looks at the add-on.
            if let Some(by) = acceleration_off() {
                return Err(CpuReason::Off(by));
            }

            // Without a state folder there is no place where an add-on could
            // be. The path is made absolute, because `ort` looks for a
            // relative one beside the program first.
            let Some(state_dir) = config::state_dir()
                .ok()
                .and_then(|dir| std::path::absolute(dir).ok())
            else {
                return Err(CpuReason::NoAddon);
            };
            load(&Reads::system(&state_dir))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// [`runtime`] with other reads and without its memory, for tests. One
/// process can still load only one library.
#[cfg(feature = "testing")]
pub fn load_with(reads: &Reads) -> Result<Runtime, CpuReason> {
    load(reads)
}

impl Reads {
    /// The real sources, for the add-on under this state folder.
    pub fn system(state_dir: &Path) -> Reads {
        let folder = addon::addon_dir(state_dir);
        let state_dir = state_dir.to_path_buf();
        Reads {
            folder,
            hold: Box::new(hold),
            // A scanner or an install that just ends is done by then.
            pause: Box::new(|| std::thread::sleep(Duration::from_millis(500))),
            addon: Box::new(move || addon::inspect(&state_dir)),
            // On Windows this is `GetEnvironmentVariableW`, the call the DLLs
            // read the switch with.
            env: Box::new(|name| std::env::var(name).ok()),
            #[cfg(windows)]
            vc_file: Box::new(win::vc_file),
            #[cfg(windows)]
            fits_code_page: Box::new(win::fits_code_page),
            #[cfg(windows)]
            short_path: Box::new(win::short_path),
            #[cfg(windows)]
            only_system_dlls: Box::new(win::only_system_dlls),
            #[cfg(not(windows))]
            vc_file: Box::new(|_| VcFile::Version(VC_RUNTIME_MINIMUM)),
            #[cfg(not(windows))]
            fits_code_page: Box::new(|_| true),
            #[cfg(not(windows))]
            short_path: Box::new(|_| None),
            #[cfg(not(windows))]
            only_system_dlls: Box::new(|| true),
        }
    }
}

#[cfg(not(windows))]
use super::guard::{VC_RUNTIME_MINIMUM, VcFile};
#[cfg(windows)]
use win::read_developer_mode;
#[cfg(windows)]
pub(crate) use win::with_no_error_dialogs;
#[cfg(all(windows, feature = "local-embeddings"))]
pub(crate) use win::{adapter_use, card_opens};

#[cfg(all(not(windows), feature = "local-embeddings"))]
pub(crate) fn adapter_use() -> Result<Vec<super::proof::AdapterUse>, String> {
    Err("only Windows counts the use of video memory".to_string())
}

#[cfg(all(not(windows), feature = "local-embeddings"))]
pub(crate) fn card_opens(_luid: u64) -> Result<(), String> {
    Err("only Windows has Direct3D 12".to_string())
}

#[cfg(not(windows))]
fn read_developer_mode() -> DeveloperMode {
    DeveloperMode::Off
}

#[cfg(not(windows))]
pub(crate) fn with_no_error_dialogs<T>(f: impl FnOnce() -> T) -> T {
    f()
}

/// Opens the DLLs of the add-on. As long as the files are open, Windows lets
/// nobody write, rename or delete them, so what was checked is what is
/// loaded. Other systems have no such lock and no add-on. The error names the
/// first file that cannot be opened.
fn hold(folder: &Path) -> Result<Vec<File>, NotHeld> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        options.share_mode(FILE_SHARE_READ);
    }
    addon::pinned_files()
        .iter()
        .map(|file| file.name)
        .filter(|name| name.ends_with(".dll"))
        .map(|name| {
            options.open(folder.join(name)).map_err(|error| NotHeld {
                file: name,
                // A sharing or a lock violation.
                in_use: cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33)),
            })
        })
        .collect()
}

fn load(reads: &Reads) -> Result<Runtime, CpuReason> {
    let folder = folder_to_load(reads)?;
    let dir = folder.path.clone();
    #[cfg(all(feature = "testing", feature = "local-embeddings"))]
    super::testing::before_the_load();
    // `ort` panics where the library breaks its own rules. That is one more
    // reason for the CPU, not for the end of the caller.
    let runtime = with_no_error_dialogs(|| catch_unwind(AssertUnwindSafe(|| open(folder))))
        .unwrap_or_else(|panic| Err(not_loaded(panic_text(panic.as_ref()))))?;
    tracing::debug!(folder = %dir.display(), "loaded ONNX Runtime from the GPU add-on");
    Ok(runtime)
}

fn open(folder: Folder) -> Result<Runtime, CpuReason> {
    let environment = ort::init_from(folder.path.join(RUNTIME_DLL))
        .map_err(|e| not_loaded(&load_error(&e)))?
        .with_name("crystalline")
        .with_telemetry(false)
        .with_logger(Arc::new(log))
        .build()
        .map_err(|e| not_loaded(e.message()))?;
    // The library formats every line before it hands it over, and it has many
    // for each run, so it writes them only for somebody who named it.
    let verbose = tracing::enabled!(target: LOG_TARGET, tracing::Level::DEBUG)
        && std::env::var("RUST_LOG").is_ok_and(|filter| names_the_library_log(&filter));
    environment.set_log_level(if verbose {
        LogLevel::Verbose
    } else {
        LogLevel::Warning
    });
    Ok(Runtime {
        environment,
        plug_in: match folder.no_plug_in {
            Some(why) => Err(why),
            None => Ok(folder.path.join(PLUGIN_DLL)),
        },
        devices: OnceLock::new(),
        list: Mutex::new(()),
        _held: folder.held,
    })
}

fn no_plug_in(why: &str) -> CpuReason {
    CpuReason::PlugIn(format!(
        "the graphics plug-in did not load: {}",
        one_line(why)
    ))
}

fn not_loaded(why: &str) -> CpuReason {
    CpuReason::Fallback(format!("onnxruntime did not load: {}", one_line(why)))
}

/// The text of a load error with the reason from the system, which the error
/// itself leaves out.
fn load_error(error: &LoadDynamicError) -> String {
    match error {
        LoadDynamicError::Dlopen { error, .. } => match error.source() {
            Some(source) => format!("{error}: {source}"),
            None => error.to_string(),
        },
        other => other.to_string(),
    }
}

fn listed(device: &Device<'_>) -> ListedDevice {
    #[cfg(all(feature = "testing", feature = "local-embeddings"))]
    {
        super::testing::listed(read_device(device))
    }
    #[cfg(not(all(feature = "testing", feature = "local-embeddings")))]
    {
        read_device(device)
    }
}

fn read_device(device: &Device<'_>) -> ListedDevice {
    let hardware = device.hardware_device();
    let (facts, plug_in) = meta::metadata(device);
    ListedDevice {
        provider: device.ep().unwrap_or_default().to_string(),
        is_gpu: hardware.ty() == DeviceType::GPU,
        vendor: hardware.vendor().unwrap_or_default().to_string(),
        facts: facts.into_iter().collect(),
        library_path: plug_in
            .into_iter()
            .find(|(key, path)| key == "library_path" && !path.is_empty())
            .map(|(_, path)| path),
    }
}

/// Hands a line of the library to our log. The library calls this, and a
/// panic may not cross into it: that would end the process.
fn log(level: LogLevel, category: &str, _id: &str, location: &str, message: &str) {
    let _ = catch_unwind(|| match level {
        LogLevel::Fatal | LogLevel::Error => {
            tracing::error!(target: LOG_TARGET, category, location, "{message}");
        }
        LogLevel::Warning => {
            tracing::warn!(target: LOG_TARGET, category, location, "{message}");
        }
        LogLevel::Info | LogLevel::Verbose => {
            tracing::debug!(target: LOG_TARGET, category, location, "{message}");
        }
    });
}

fn panic_text(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("it panicked")
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Runtime {
    /// Whether somebody asked for the devices, so the plug-in is loaded.
    #[cfg(test)]
    pub(crate) fn has_plug_in(&self) -> bool {
        self.devices.get().is_some()
    }

    /// The environment that sessions are built in.
    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    /// Every device the runtime and the plug-in list. The first call loads
    /// the plug-in, which opens no card, and every later one gets the same
    /// answer.
    pub fn devices(&self) -> Result<&[ListedDevice], CpuReason> {
        self.devices
            .get_or_init(|| {
                let load = AssertUnwindSafe(|| self.load_plug_in());
                with_no_error_dialogs(|| catch_unwind(load))
                    .unwrap_or_else(|panic| Err(no_plug_in(panic_text(panic.as_ref()))))
            })
            .as_deref()
            .map_err(Clone::clone)
    }

    fn load_plug_in(&self) -> Result<Vec<ListedDevice>, CpuReason> {
        let file = self.plug_in.clone()?;
        let _alone = self.list();
        self.environment
            .register_ep_library("crystalline-webgpu", file)
            .map_err(|e| no_plug_in(e.message()))?;
        let devices = self.environment.devices().map(|d| listed(&d)).collect();
        tracing::debug!(?devices, "loaded the graphics plug-in");
        Ok(devices)
    }

    fn list(&self) -> MutexGuard<'_, ()> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether Windows Developer Mode is on, read now. Unless this is
    /// [`DeveloperMode::Off`], the first session on a card would end the
    /// process.
    ///
    /// The plug-in reads the switch itself, but not before that session, and
    /// somebody can turn it on until then. So ask directly before it, and run
    /// that session inside `with_no_error_dialogs`: the plug-in loads the
    /// shader compiler there.
    pub fn developer_mode(&self) -> DeveloperMode {
        #[cfg(all(feature = "testing", feature = "local-embeddings"))]
        if super::testing::skips_developer_mode() {
            return DeveloperMode::Off;
        }
        read_developer_mode()
    }

    /// The device of a session on the CPU.
    pub fn cpu_device(&self) -> Result<Device<'_>, String> {
        self.find("the CPU", |d| d.provider == CPU_PROVIDER)
    }

    /// The device of a session on the card with this
    /// [`luid`](super::card::Card::luid).
    pub fn webgpu_device(&self, luid: u64) -> Result<Device<'_>, String> {
        self.find("the graphics card", |d| {
            d.is_card() && d.luid() == Some(luid)
        })
    }

    /// An error and no empty answer when the device is gone: a session that
    /// names no device lets the library pick one.
    fn find(
        &self,
        what: &str,
        wanted: impl Fn(&ListedDevice) -> bool,
    ) -> Result<Device<'_>, String> {
        let _alone = self.list();
        self.environment
            .devices()
            .find(|device| wanted(&listed(device)))
            .ok_or_else(|| format!("ONNX Runtime does not list {what}"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::device::{OffBy, set_acceleration_setting};
    #[cfg(feature = "local-embeddings")]
    use crate::onnx::guard::{TELEMETRY_SWITCH, TRACING_SWITCH};

    /// Names a state folder with the add-on, as in tests/it/onnx_runtime.rs.
    #[cfg(feature = "local-embeddings")]
    const ADDON: &str = "CRYSTALLINE_TEST_GPU_ADDON";

    /// Makes this process one that may use the card, as far as a load asks.
    #[cfg(feature = "local-embeddings")]
    pub(crate) fn as_the_daemon() {
        super::super::CARD_ALLOWED.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(feature = "local-embeddings")]
    #[test]
    fn a_load_in_a_process_that_is_not_the_daemon_loads_nothing() {
        // In a test this is a folder of this process. The load would find the
        // add-on damaged.
        let folder = addon::addon_dir(&config::state_dir().unwrap());
        std::fs::create_dir_all(&folder).unwrap();
        let reason = super::for_a_load().err().unwrap();
        assert!(
            matches!(reason, CpuReason::OnlyDaemon | CpuReason::Off(_)),
            "{reason:?}"
        );
    }

    /// Runs `body` with the real library in a child process that runs only
    /// the test `name`: a process loads the library once, and the telemetry
    /// switches must be there from its start. Says that it skips without the
    /// add-on.
    ///
    /// On another system than Windows the folder holds that system's two
    /// libraries under the names of the DLLs, and nothing checks them.
    #[cfg(feature = "local-embeddings")]
    pub(crate) fn with_the_add_on(name: &str, body: impl FnOnce(&Runtime)) {
        const CHILD: &str = "CRYSTALLINE_TEST_ONNX_CHILD";
        let Some(state_dir) = std::env::var_os(ADDON) else {
            eprintln!("SKIPPED {name}: {ADDON} does not name a state folder with the GPU add-on");
            return;
        };
        if std::env::var_os(CHILD).is_some() {
            let mut reads = Reads::system(state_dir.as_ref());
            if !cfg!(windows) {
                let dir = reads.folder.clone();
                reads.hold = Box::new(|_| Ok(Vec::new()));
                reads.addon = Box::new(move || addon::AddonState::Ready { dir: dir.clone() });
            }
            return body(&load(&reads).unwrap());
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name, "--exact", "--nocapture", "--include-ignored"])
            .env(CHILD, "1")
            .envs([TELEMETRY_SWITCH, TRACING_SWITCH])
            .output()
            .unwrap();
        let said = [child.stdout, child.stderr].map(|s| String::from_utf8_lossy(&s).into_owned());
        let said = said.join("\n");
        assert!(child.status.success(), "{}\n{said}", child.status);
        assert!(said.contains("1 passed"), "the child ran the test: {said}");
        println!("{said}");
    }

    /// Without the switch the answer is [`CpuReason::NoAddon`] on a machine
    /// with no add-on, which is what looking for one says. So `Off` shows that
    /// nothing looked.
    #[test]
    fn off_loads_no_add_on() {
        if std::env::var_os(crate::device::ACCELERATION_ENV).is_some() {
            return;
        }
        struct PutBack(bool);
        impl Drop for PutBack {
            fn drop(&mut self) {
                set_acceleration_setting(self.0);
            }
        }
        let _put_back = PutBack(crate::device::acceleration_off() == Some(OffBy::Setting));
        set_acceleration_setting(true);
        assert_eq!(runtime().err(), Some(CpuReason::Off(OffBy::Setting)));
    }
}
