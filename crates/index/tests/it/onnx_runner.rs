//! Child processes for the tests of the GPU add-on that change the machine:
//! Developer Mode, the registry, a trace session of Windows. They run only on
//! a machine that GitHub makes for one job and throws away.
//!
//! The job sets [`RUNNER`]. Without it these tests say that they skip and
//! pass. With it on any other machine they fail before they change anything.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crystalline_core::addon::{self, AddonState};
use crystalline_index::onnx::guard::{
    DEVELOPER_MODE_POLICY_KEY, DEVELOPER_MODE_SETTINGS_KEY, DEVELOPER_MODE_VALUE, TELEMETRY_SWITCH,
    TRACING_SWITCH,
};
use crystalline_index::onnx::testing::ACCEPT_SOFTWARE_ENV;

/// Set to `1` by the CI job alone.
const RUNNER: &str = "CRYSTALLINE_TEST_GPU_RUNNER";
/// Names a state folder with the add-on, as in `onnx_runtime.rs`.
const ADDON: &str = "CRYSTALLINE_TEST_GPU_ADDON";
/// Which part of a test a child process runs.
const CASE: &str = "CRYSTALLINE_TEST_ONNX_CASE";
/// What the parent wrote into [`TOKEN_FILE`] for this one child.
const TOKEN: &str = "CRYSTALLINE_TEST_ONNX_TOKEN";
/// In the home of the child, which the parent made for it.
const TOKEN_FILE: &str = "parent.token";

/// The variables that a Windows program needs to run at all. A child gets
/// these and what its test adds, so nothing tells it that it runs in CI.
const KEPT: [&str; 14] = [
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PATH",
    "PATHEXT",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "CommonProgramFiles",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "RUST_BACKTRACE",
];

/// The add-on's state folder, or `None` with a line that says so when this is
/// not the CI job.
pub fn on_the_runner(name: &str) -> Option<PathBuf> {
    if std::env::var_os(RUNNER).is_none() {
        eprintln!("SKIPPED {name}: it changes the machine and runs only in the CI job gpu-addon");
        return None;
    }
    for (variable, value) in [
        (RUNNER, "1"),
        ("GITHUB_ACTIONS", "true"),
        ("RUNNER_ENVIRONMENT", "github-hosted"),
        ("RUNNER_OS", "Windows"),
    ] {
        assert_eq!(
            std::env::var(variable).as_deref(),
            Ok(value),
            "{RUNNER} is set, and {variable} says that this is no machine of GitHub's"
        );
    }
    let state_dir = PathBuf::from(std::env::var_os(ADDON).expect(ADDON));
    let state = addon::inspect(&state_dir);
    assert!(matches!(state, AddonState::Ready { .. }), "{state:?}");
    Some(state_dir)
}

/// The part this process runs, when it is a child of a test.
///
/// Only a parent that passed [`on_the_runner`] starts one, and the token shows
/// it. Somebody who sets [`CASE`] by hand gets a panic: one of the parts sends
/// real telemetry.
pub fn case() -> Option<String> {
    let case = std::env::var(CASE).ok()?;
    let token = std::env::var(TOKEN).unwrap_or_default();
    let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
    let written = std::fs::read_to_string(home.join(TOKEN_FILE)).unwrap_or_default();
    assert!(
        !token.is_empty() && token == written,
        "{CASE} is set, and no test started this process"
    );
    Some(case)
}

/// The folders of a user who does not exist, with the add-on installed.
pub struct Home {
    /// Deleted when the test ends.
    _root: tempfile::TempDir,
    path: PathBuf,
}

impl Home {
    pub fn new(add_on: &Path) -> Home {
        Home::in_folder(add_on, "home")
    }

    /// With a name for the user's folder.
    pub fn in_folder(add_on: &Path, name: &str) -> Home {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(name);
        for folder in ["roaming", "local", "temp"] {
            std::fs::create_dir_all(path.join(folder)).unwrap();
        }
        let home = Home { _root: root, path };
        let to = addon::addon_dir(&home.state_dir());
        std::fs::create_dir_all(&to).unwrap();
        for entry in std::fs::read_dir(addon::addon_dir(add_on)).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
        home
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn state_dir(&self) -> PathBuf {
        self.path.join("roaming").join("crystalline")
    }
}

/// How a child ended and what it said.
pub struct Ended {
    pub status: ExitStatus,
    pub pid: u32,
    pub said: String,
}

impl Ended {
    /// The child ran its part and every assertion in it held.
    #[track_caller]
    pub fn well(self) -> Ended {
        assert!(self.status.success(), "{}\n{}", self.status, self.said);
        assert!(self.said.contains("1 passed"), "{}", self.said);
        self
    }
}

/// A child process of a test.
pub struct Child<'a> {
    pub home: &'a Home,
    pub variables: BTreeMap<String, OsString>,
    pub limit: Duration,
}

impl<'a> Child<'a> {
    /// With the telemetry switches, as `main` sets them.
    pub fn new(home: &'a Home) -> Child<'a> {
        Child {
            home,
            variables: BTreeMap::new(),
            limit: Duration::from_secs(60),
        }
        .with(TELEMETRY_SWITCH.0, TELEMETRY_SWITCH.1)
        .with(TRACING_SWITCH.0, TRACING_SWITCH.1)
    }

    pub fn with(mut self, name: &str, value: impl Into<OsString>) -> Self {
        self.variables.insert(name.to_string(), value.into());
        self
    }

    pub fn without(mut self, name: &str) -> Self {
        self.variables.remove(name);
        self
    }

    /// The software adapter counts as a dedicated card, and a tester keeps it
    /// although the tiny model is too small to prove it.
    pub fn with_the_software_card(self) -> Self {
        self.with(ACCEPT_SOFTWARE_ENV, "1")
            .with("CRYSTALLINE_GPU_TRUST_PICK", "1")
    }

    /// Runs the part `case` of the test `test`, a full name in this binary.
    pub fn run(self, test: &str, case: &str) -> Ended {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args([test, "--exact", "--nocapture", "--include-ignored"]);
        let token = format!("{:016x}", RandomState::new().build_hasher().finish());
        std::fs::write(self.home.path().join(TOKEN_FILE), &token).unwrap();
        self.with(CASE, case).with(TOKEN, token).start(command)
    }

    /// Runs any program with this home and these variables alone.
    pub fn start(self, mut command: Command) -> Ended {
        let home = self.home.path();
        command.env_clear();
        for name in KEPT {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .env("USERPROFILE", home)
            .env("APPDATA", home.join("roaming"))
            .env("LOCALAPPDATA", home.join("local"))
            // The guard that keeps tests out of the user's folders takes only
            // a state folder that lies in the temporary one.
            .env("TEMP", home)
            .env("TMP", home)
            .envs(&self.variables);
        let log = home.join("temp").join("child.log");
        let file = std::fs::File::create(&log).unwrap();
        let mut child = command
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
            if started.elapsed() > self.limit {
                child.kill().unwrap();
                child.wait().unwrap();
                break None;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let said = String::from_utf8_lossy(&std::fs::read(&log).unwrap()).into_owned();
        println!("--- the child {} said:\n{said}---", child.id());
        Ended {
            status: status.unwrap_or_else(|| panic!("the child hangs\n{said}")),
            pid: child.id(),
            said,
        }
    }
}

/// Runs a program of Windows and gives what it printed; `Err` when it failed.
pub fn windows_tool(program: &str, args: &[&str]) -> Result<String, String> {
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let output = Command::new(system.join(program))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = [output.stdout, output.stderr].map(|s| String::from_utf8_lossy(&s).into_owned());
    if output.status.success() {
        Ok(said.concat())
    } else {
        Err(said.concat())
    }
}

/// Developer Mode for the time of a test. The machine is off before and after
/// it: the job turns it off, because GitHub's image has it on.
pub struct DeveloperModeKeys;

impl DeveloperModeKeys {
    /// Writes the switch of the settings, and the policy when there is one.
    pub fn set(settings: u32, policy: Option<u32>) -> DeveloperModeKeys {
        let keys = DeveloperModeKeys;
        write_mode(DEVELOPER_MODE_SETTINGS_KEY, settings);
        if let Some(policy) = policy {
            write_mode(DEVELOPER_MODE_POLICY_KEY, policy);
        }
        keys
    }
}

impl Drop for DeveloperModeKeys {
    fn drop(&mut self) {
        write_mode(DEVELOPER_MODE_SETTINGS_KEY, 0);
        let policy = format!(r"HKLM\{DEVELOPER_MODE_POLICY_KEY}");
        let _ = windows_tool("reg.exe", &["delete", &policy, "/f", "/reg:64"]);
    }
}

fn write_mode(key: &str, value: u32) {
    let key = format!(r"HKLM\{key}");
    let value = value.to_string();
    let args = [
        "add",
        &key,
        "/v",
        DEVELOPER_MODE_VALUE,
        "/t",
        "REG_DWORD",
        "/d",
        &value,
        "/f",
        "/reg:64",
    ];
    windows_tool("reg.exe", &args).unwrap();
}
