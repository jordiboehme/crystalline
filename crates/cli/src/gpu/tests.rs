//! The four commands on a machine made of a temporary folder and answers from
//! the test: the add-on's folder is a real one with a small table of files,
//! the network, the daemon and Windows are not.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::Write;

use crystalline_core::addon::{CardUse, PinnedFile};
use crystalline_core::update::Sha256Digest;
use crystalline_index::onnx::guard::{VC_RUNTIME_FILES, VcVersion};

use super::*;

const RUNTIME: &[u8] = b"the runtime";
const LICENCE: &[u8] = b"the licence";

fn table() -> Vec<PinnedFile> {
    [("onnxruntime.dll", RUNTIME), ("LICENSE.txt", LICENCE)]
        .into_iter()
        .map(|(name, bytes)| PinnedFile {
            name,
            sha256: Sha256Digest::of(bytes),
            bytes: bytes.len() as u64,
        })
        .collect()
}

fn zip_of(version: &str, runtime: &[u8]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let manifest = format!(r#"{{"version": "{version}"}}"#);
    for (name, bytes) in [
        ("manifest.json", manifest.as_bytes()),
        ("onnxruntime.dll", runtime),
        ("LICENSE.txt", LICENCE),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn good_zip() -> Vec<u8> {
    zip_of(ADDON_VERSION, RUNTIME)
}

/// The laptop of issue #274, which lists its integrated card twice.
fn laptop() -> Vec<ListedDevice> {
    let card = |vendor: &str, facts: &[(&str, &str)]| ListedDevice {
        provider: "WebGpuExecutionProvider".to_string(),
        is_gpu: true,
        vendor: vendor.to_string(),
        facts: facts
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
    };
    vec![
        ListedDevice {
            provider: "CPUExecutionProvider".to_string(),
            is_gpu: false,
            vendor: "a processor".to_string(),
            facts: BTreeMap::new(),
        },
        card(
            "0x10de",
            &[
                ("Description", "The dedicated card"),
                ("Discrete", "1"),
                ("DxgiHighPerformanceIndex", "0"),
                ("DxgiVideoMemory", "7956 MB"),
                ("LUID", "120327"),
            ],
        ),
        card(
            "0x8086",
            &[
                ("Description", "The integrated card"),
                ("Discrete", "0"),
                ("DxgiHighPerformanceIndex", "1"),
                ("DxgiVideoMemory", "128 MB"),
                ("LUID", "114516"),
            ],
        ),
        card(
            "0x8086",
            &[
                ("Description", "The integrated card"),
                ("DxgiHighPerformanceIndex", "3"),
                ("DxgiVideoMemory", "128 MB"),
                ("LUID", "252475"),
            ],
        ),
    ]
}

fn vc(version: VcVersion) -> VcRuntime {
    VcRuntime {
        version: Some("14.44.35211.0".to_string()),
        files: VC_RUNTIME_FILES
            .into_iter()
            .map(|name| (name, VcFile::Version(version)))
            .collect(),
    }
}

fn granite(state: OnnxFileState) -> ModelFile {
    ModelFile::File {
        model: crystalline_index::local_model("granite-embedding-97m-multilingual-r2").unwrap(),
        check: OnnxFileCheck {
            path: PathBuf::from("<models>/onnx/model.onnx"),
            state,
        },
        base_missing: false,
        user_folder: false,
    }
}

/// How the daemon of a test behaves.
#[derive(Clone, Copy, PartialEq)]
enum Daemon {
    None,
    Runs,
    DoesNotEnd,
}

struct Fake {
    here: bool,
    state: tempfile::TempDir,
    /// The answer at the terminal, `None` without one.
    answer: Option<bool>,
    download: Result<Vec<u8>, &'static str>,
    model: RefCell<ModelFile>,
    model_download: Result<(), &'static str>,
    daemon: Cell<Daemon>,
    vc: VcRuntime,
    developer_mode: DeveloperMode,
    off: Option<String>,
    devices: Devices,
    said: RefCell<Vec<String>>,
    /// The steps that change something, in their order.
    done: RefCell<Vec<&'static str>>,
}

fn machine() -> Fake {
    Fake {
        here: true,
        state: tempfile::tempdir().unwrap(),
        answer: None,
        download: Ok(good_zip()),
        model: RefCell::new(granite(OnnxFileState::Missing)),
        model_download: Ok(()),
        daemon: Cell::new(Daemon::None),
        vc: vc(VcVersion(14, 44)),
        developer_mode: DeveloperMode::Off,
        off: None,
        devices: Devices::Listed(laptop()),
        said: RefCell::default(),
        done: RefCell::default(),
    }
}

/// A machine with everything installed.
fn installed() -> Fake {
    let fake = machine();
    addon::install_from_zip_with(&table(), &good_zip(), fake.state.path()).unwrap();
    fake.model.replace(granite(OnnxFileState::Good));
    fake
}

impl Fake {
    fn did(&self, what: &'static str) {
        self.done.borrow_mut().push(what);
    }

    /// What was said, without the path of the temporary folder.
    fn said(&self) -> String {
        self.plain(&self.said.borrow().join("\n"))
    }

    fn plain(&self, text: &str) -> String {
        let state = self.state.path().display().to_string();
        text.replace(&state.replace('\\', "\\\\"), "<state>")
            .replace(&state, "<state>")
            .replace("\\\\", "/")
            .replace('\\', "/")
    }

    fn dll(&self) -> PathBuf {
        addon::addon_dir(self.state.path()).join("onnxruntime.dll")
    }
}

impl Machine for Fake {
    fn addon_exists_here(&self) -> bool {
        self.here
    }
    fn say(&self, text: &str) {
        self.said.borrow_mut().push(text.to_string());
    }
    fn ask(&self, question: &str) -> Option<bool> {
        self.answer.inspect(|_| self.say(question))
    }
    fn read_zip(&self, path: &Path) -> anyhow::Result<Vec<u8>> {
        read_zip_file(path, 10_000)
    }
    async fn fetch_zip(&self) -> anyhow::Result<Vec<u8>> {
        self.did("fetch the add-on");
        self.download.clone().map_err(anyhow::Error::msg)
    }
    fn check_zip(&self, zip: &[u8]) -> Result<(), AddonError> {
        addon::check_zip_with(&table(), zip)
    }
    fn install_zip(&self, zip: &[u8]) -> Result<PathBuf, AddonError> {
        self.did("install");
        addon::install_from_zip_with(&table(), zip, self.state.path())
    }
    fn remove_addon(&self) -> std::io::Result<bool> {
        self.did("remove the add-on");
        addon::remove(self.state.path())
    }
    fn remove_other_versions(&self) -> std::io::Result<Vec<String>> {
        addon::remove_other_versions(self.state.path())
    }
    async fn fetch_model_file(&self) -> anyhow::Result<()> {
        self.did("fetch the model file");
        self.model_download.map_err(anyhow::Error::msg)?;
        self.model.replace(granite(OnnxFileState::Good));
        Ok(())
    }
    fn remove_model_files(&self) -> anyhow::Result<Option<bool>> {
        if matches!(
            &*self.model.borrow(),
            ModelFile::File {
                user_folder: true,
                ..
            }
        ) {
            return Ok(None);
        }
        self.did("remove the model file");
        Ok(Some(true))
    }
    fn forget_bad_ends(&self) -> std::io::Result<bool> {
        self.did("forget");
        addon::retry(self.state.path())
    }
    async fn stop_daemon(&self) -> Stop {
        self.did("stop");
        match self.daemon.get() {
            Daemon::None => Stop::None,
            Daemon::Runs => {
                self.daemon.set(Daemon::None);
                Stop::Ended(None)
            }
            Daemon::DoesNotEnd => Stop::Running(Some(4242)),
        }
    }
    fn examine(&self) -> Examination {
        addon::examine_with(&table(), self.state.path())
    }
    fn model_file(&self) -> anyhow::Result<ModelFile> {
        Ok(self.model.borrow().clone())
    }
    async fn facts(&self) -> anyhow::Result<Facts> {
        let daemon = (self.daemon.get() != Daemon::None).then(|| {
            daemon_models(&json!({
                "embeddings": {
                    "active_model": "granite-embedding-97m-multilingual-r2",
                    "device": "cpu (onnx runtime; no dedicated card: A is integrated)",
                },
                "contradictions": { "model": "mdeberta-v3-base-xnli-2mil7", "device": null },
            }))
        });
        Ok(Facts {
            folder: addon::addon_dir(self.state.path()),
            addon: self.examine(),
            model: self.model_file()?,
            vc: self.vc.clone(),
            developer_mode: self.developer_mode,
            telemetry_off: true,
            marker: addon::read_marker(self.state.path()),
            off: self.off.clone(),
            daemon,
        })
    }
    fn list_devices(&self) -> Devices {
        self.did("load the add-on");
        self.devices.clone()
    }
}

fn exit_code(err: &anyhow::Error) -> Option<u8> {
    err.downcast_ref::<ExitWith>().map(|exit| exit.0)
}

/// A run on the card that ends badly.
fn bad_run(state: &Path) {
    CardUse::start(state, ADDON_VERSION, crystalline_core::VERSION)
        .0
        .on_session_open()
        .unwrap();
}

// --- install -------------------------------------------------------------------

#[tokio::test]
async fn install_brings_everything_and_says_each_step() {
    let fake = machine();
    install(&fake, None, true).await.unwrap();
    assert_eq!(
        *fake.done.borrow(),
        [
            "fetch the add-on",
            "fetch the model file",
            "stop",
            "install"
        ]
    );
    assert!(fake.dll().is_file());
    insta::assert_snapshot!(fake.said());
}

#[tokio::test]
async fn install_again_downloads_nothing_and_says_so() {
    let fake = machine();
    install(&fake, None, true).await.unwrap();
    fake.done.borrow_mut().clear();
    fake.said.borrow_mut().clear();
    fake.daemon.set(Daemon::Runs);
    // Neither a question nor a stop of the daemon.
    install(&fake, None, false).await.unwrap();
    assert!(fake.done.borrow().is_empty(), "{:?}", fake.done);
    assert!(
        fake.said()
            .contains("is installed and complete. Nothing to download."),
        "{}",
        fake.said()
    );
}

#[tokio::test]
async fn install_brings_back_only_the_model_file_when_only_that_is_gone() {
    let fake = installed();
    fake.model.replace(granite(OnnxFileState::Missing));
    fake.daemon.set(Daemon::Runs);
    install(&fake, None, true).await.unwrap();
    assert_eq!(*fake.done.borrow(), ["fetch the model file", "stop"]);
    let said = fake.said();
    assert!(!said.contains("on GitHub"), "{said}");
    assert!(said.contains("Crystalline starts again"), "{said}");
}

#[tokio::test]
async fn install_asks_and_a_no_changes_nothing() {
    for (answer, words) in [
        (Some(false), "Nothing was changed."),
        (None, "crystalline gpu install --yes"),
    ] {
        let fake = Fake {
            answer,
            ..machine()
        };
        let err = install(&fake, None, false).await.unwrap_err();
        assert_eq!(exit_code(&err), Some(1));
        assert!(fake.done.borrow().is_empty());
        assert!(fake.said().contains(words), "{}", fake.said());
        // The sizes come before the question.
        assert!(fake.said().contains("about 21 MB"), "{}", fake.said());
        assert!(fake.said().contains("about 390 MB"), "{}", fake.said());
    }
    let fake = Fake {
        answer: Some(true),
        ..machine()
    };
    install(&fake, None, false).await.unwrap();
    assert!(fake.dll().is_file());
}

#[tokio::test]
async fn a_failed_download_names_the_way_with_a_zip() {
    for reason in [
        "verification failed: x",
        "the release of this version has no GPU add-on that can be checked",
    ] {
        let fake = Fake {
            download: Err(reason),
            ..machine()
        };
        let said = format!("{:#}", install(&fake, None, true).await.unwrap_err());
        assert!(said.contains(reason), "{said}");
        assert!(
            said.contains("crystalline gpu install --from <zip>"),
            "{said}"
        );
        assert_eq!(*fake.done.borrow(), ["fetch the add-on"]);
        assert!(!fake.dll().exists());
    }
}

#[tokio::test]
async fn install_from_a_zip_needs_no_network() {
    let folder = tempfile::tempdir().unwrap();
    let zip = folder.path().join("addon.zip");
    std::fs::write(&zip, good_zip()).unwrap();
    let fake = Fake {
        download: Err("no network"),
        model_download: Err("no network"),
        ..machine()
    };
    // The add-on is in, and the missing model file is the error.
    let err = install(&fake, Some(&zip), true).await.unwrap_err();
    let said = format!("{err:#}");
    assert!(
        said.contains("the model file for the add-on is missing"),
        "{said}"
    );
    assert!(said.contains("no network"), "{said}");
    assert!(fake.dll().is_file());
    assert!(!fake.done.borrow().contains(&"fetch the add-on"));

    let fake = Fake {
        download: Err("no network"),
        model: RefCell::new(granite(OnnxFileState::Good)),
        ..machine()
    };
    install(&fake, Some(&zip), true).await.unwrap();
    assert!(fake.dll().is_file());
}

#[tokio::test]
async fn a_bad_zip_changes_nothing_and_stops_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let zip = folder.path().join("addon.zip");
    let large = vec![0; 10_001];
    for (bytes, words) in [
        (zip_of("another", RUNTIME), "holds the add-on another"),
        (b"no zip".to_vec(), "not a usable add-on zip"),
        (large, "larger than the add-on"),
    ] {
        std::fs::write(&zip, bytes).unwrap();
        let fake = machine();
        fake.daemon.set(Daemon::Runs);
        let said = format!("{:#}", install(&fake, Some(&zip), true).await.unwrap_err());
        assert!(said.contains(words), "{said}");
        assert!(fake.done.borrow().is_empty(), "{:?}", fake.done);
    }
    for (path, words) in [
        (folder.path().join("none.zip"), "could not be read"),
        (folder.path().to_path_buf(), "is not a file"),
    ] {
        let fake = machine();
        let said = format!("{:#}", install(&fake, Some(&path), true).await.unwrap_err());
        assert!(said.contains(words), "{said}");
    }
    // A wrong content shows only while it is unpacked.
    std::fs::write(&zip, zip_of(ADDON_VERSION, b"another one")).unwrap();
    let fake = machine();
    let said = format!("{:#}", install(&fake, Some(&zip), true).await.unwrap_err());
    assert!(
        said.contains("onnxruntime.dll has the wrong content"),
        "{said}"
    );
    assert!(!fake.dll().exists());
}

#[tokio::test]
async fn a_damaged_folder_is_repaired_after_the_daemon_stopped() {
    let fake = installed();
    std::fs::write(fake.dll(), "damaged").unwrap();
    fake.daemon.set(Daemon::Runs);
    install(&fake, None, true).await.unwrap();
    assert_eq!(*fake.done.borrow(), ["fetch the add-on", "stop", "install"]);
    assert_eq!(std::fs::read(fake.dll()).unwrap(), RUNTIME);
    let said = fake.said();
    assert!(said.contains("Stopped the running Crystalline"), "{said}");
}

#[tokio::test]
async fn a_daemon_that_does_not_end_keeps_every_file() {
    let fake = installed();
    std::fs::write(fake.dll(), "damaged").unwrap();
    fake.daemon.set(Daemon::DoesNotEnd);
    bad_run(fake.state.path());
    let errors = [
        install(&fake, None, true).await.unwrap_err(),
        remove(&fake).await.unwrap_err(),
        retry(&fake).await.unwrap_err(),
    ];
    for err in errors {
        let said = err.to_string();
        assert!(said.contains("still running (process 4242)"), "{said}");
        assert!(said.contains("was not changed"), "{said}");
        assert!(said.contains("crystalline ctl shutdown"), "{said}");
    }
    assert_eq!(std::fs::read(fake.dll()).unwrap(), b"damaged");
    assert!(addon::read_marker(fake.state.path()).is_some());
    for step in [
        "install",
        "remove the add-on",
        "remove the model file",
        "forget",
    ] {
        assert!(!fake.done.borrow().contains(&step), "{step}");
    }
}

#[tokio::test]
async fn install_removes_an_older_version() {
    let fake = machine();
    let older = addon::addon_root(fake.state.path()).join("ort1.0.0-webgpu0.1.0");
    std::fs::create_dir_all(&older).unwrap();
    install(&fake, None, true).await.unwrap();
    assert!(!older.exists());
    assert!(fake.dll().is_file());
}

#[tokio::test]
async fn install_says_what_keeps_the_add_on_or_the_card_from_being_used() {
    let mut no_vc = vc(VcVersion(14, 44));
    no_vc.files[0].1 = VcFile::Missing;
    let cases = [
        (
            Fake {
                vc: no_vc,
                ..machine()
            },
            "is missing (MSVCP140.dll), install it from https://aka.ms/",
        ),
        (
            Fake {
                vc: vc(VcVersion(14, 38)),
                ..machine()
            },
            "is too old (MSVCP140.dll 14.38",
        ),
        (
            Fake {
                developer_mode: DeveloperMode::On,
                ..machine()
            },
            "Windows Developer Mode: on. The graphics card is not used",
        ),
        (
            Fake {
                off: Some("off by embeddings.acceleration".to_string()),
                ..machine()
            },
            "The graphics card is off by embeddings.acceleration",
        ),
        (
            Fake {
                model: RefCell::new(ModelFile::Remote),
                ..machine()
            },
            "No model of this setup uses the add-on.",
        ),
    ];
    for (fake, words) in cases {
        install(&fake, None, true).await.unwrap();
        assert!(fake.said().contains(words), "{words}: {}", fake.said());
    }
    let fake = machine();
    bad_run(fake.state.path());
    bad_run(fake.state.path());
    install(&fake, None, true).await.unwrap();
    assert!(
        fake.said().contains("crystalline gpu retry"),
        "{}",
        fake.said()
    );
}

// --- remove and retry ------------------------------------------------------------

#[tokio::test]
async fn remove_stops_the_daemon_first_and_takes_both_parts() {
    let fake = installed();
    fake.daemon.set(Daemon::Runs);
    remove(&fake).await.unwrap();
    assert_eq!(
        *fake.done.borrow(),
        ["stop", "remove the add-on", "remove the model file"]
    );
    assert!(!fake.dll().exists());
    insta::assert_snapshot!(fake.said());

    fake.said.borrow_mut().clear();
    remove(&fake).await.unwrap();
    assert!(fake.said().contains("was not installed"), "{}", fake.said());
}

#[tokio::test]
async fn remove_leaves_a_model_folder_of_the_user_alone() {
    let fake = installed();
    let ModelFile::File { model, check, .. } = granite(OnnxFileState::Good) else {
        unreachable!()
    };
    fake.model.replace(ModelFile::File {
        model,
        check,
        base_missing: false,
        user_folder: true,
    });
    remove(&fake).await.unwrap();
    assert_eq!(*fake.done.borrow(), ["stop", "remove the add-on"]);
    assert!(
        fake.said().contains("CRYSTALLINE_MODELS_DIR"),
        "{}",
        fake.said()
    );
}

#[tokio::test]
async fn retry_forgets_the_bad_runs_after_the_daemon_stopped() {
    let fake = installed();
    bad_run(fake.state.path());
    bad_run(fake.state.path());
    fake.daemon.set(Daemon::Runs);
    retry(&fake).await.unwrap();
    assert_eq!(*fake.done.borrow(), ["stop", "forget"]);
    assert_eq!(addon::read_marker(fake.state.path()), None);
    insta::assert_snapshot!(fake.said());

    fake.said.borrow_mut().clear();
    retry(&fake).await.unwrap();
    assert!(fake.said().contains("nothing to forget"), "{}", fake.said());
}

// --- status ----------------------------------------------------------------------

/// Both forms of `gpu status`, the JSON indented.
async fn both(fake: &Fake) -> String {
    status(fake, false).await.unwrap();
    let text = fake.said();
    fake.said.borrow_mut().clear();
    status(fake, true).await.unwrap();
    let value: Value = serde_json::from_str(&fake.said.borrow().join("\n")).unwrap();
    let pretty = serde_json::to_string_pretty(&value).unwrap();
    // The version of this build does not belong into a golden file.
    format!("{text}\n\n{}", fake.plain(&pretty))
}

#[tokio::test]
async fn status_without_the_add_on() {
    let fake = machine();
    let shown = both(&fake).await;
    assert!(fake.done.borrow().is_empty(), "nothing is loaded");
    insta::assert_snapshot!(shown);
}

#[tokio::test]
async fn status_of_a_damaged_add_on() {
    let fake = installed();
    std::fs::write(fake.dll(), "damaged").unwrap();
    std::fs::write(fake.dll().with_file_name("extra.dll"), "").unwrap();
    let shown = both(&fake).await;
    assert!(fake.done.borrow().is_empty(), "nothing is loaded");
    insta::assert_snapshot!(shown);
}

#[tokio::test]
async fn status_of_a_good_add_on_on_a_laptop() {
    let fake = installed();
    fake.daemon.set(Daemon::Runs);
    insta::assert_snapshot!(both(&fake).await);
}

#[tokio::test]
async fn status_with_developer_mode_on() {
    let fake = Fake {
        developer_mode: DeveloperMode::On,
        ..installed()
    };
    insta::assert_snapshot!(both(&fake).await);
}

#[tokio::test]
async fn status_with_an_unreadable_developer_mode() {
    let fake = Fake {
        developer_mode: DeveloperMode::Unknown,
        ..installed()
    };
    insta::assert_snapshot!(both(&fake).await);
}

#[tokio::test]
async fn status_without_a_visual_c_file() {
    let mut missing = vc(VcVersion(14, 44));
    missing.files[1].1 = VcFile::Missing;
    missing.files[2].1 = VcFile::Unreadable;
    let why = missing.problem().unwrap();
    let fake = Fake {
        vc: missing,
        devices: Devices::Unknown(why),
        ..installed()
    };
    insta::assert_snapshot!(both(&fake).await);
}

#[tokio::test]
async fn status_tells_an_open_run_from_a_bad_one() {
    let fake = installed();
    let shown = |fake: &Fake| {
        let line = fake
            .said()
            .lines()
            .find(|line| line.starts_with("Earlier runs"))
            .unwrap()
            .to_string();
        fake.said.borrow_mut().clear();
        line
    };
    let start = "Earlier runs on the graphics card: ";
    bad_run(fake.state.path());
    fake.daemon.set(Daemon::Runs);
    status(&fake, false).await.unwrap();
    assert_eq!(
        shown(&fake),
        format!("{start}none ended badly. A model is on the card now")
    );
    fake.daemon.set(Daemon::None);
    status(&fake, false).await.unwrap();
    assert_eq!(
        shown(&fake),
        format!("{start}none ended badly, and the last one did not end cleanly")
    );
    bad_run(fake.state.path());
    status(&fake, false).await.unwrap();
    assert!(shown(&fake).contains("crystalline gpu retry"));
    status(&fake, true).await.unwrap();
    let value: Value = serde_json::from_str(&fake.said()).unwrap();
    assert_eq!(value["earlier_runs"]["card_allowed"], false);
    assert_eq!(value["choice"]["card"], Value::Null);
}

#[tokio::test]
async fn status_names_a_missing_model_file_and_the_way_to_get_it() {
    let fake = installed();
    fake.model.replace(granite(OnnxFileState::Missing));
    status(&fake, false).await.unwrap();
    let said = fake.said();
    assert!(
        said.contains(
            "Model file: missing, run crystalline gpu install to download it: \
             <models>/onnx/model.onnx"
        ),
        "{said}"
    );
}

/// Every name in the JSON is in the help text, which is its documentation.
#[tokio::test]
async fn the_help_names_every_field_of_the_json() {
    fn names(value: &Value, into: &mut Vec<String>) {
        match value {
            Value::Object(fields) => {
                for (name, value) in fields {
                    into.push(name.clone());
                    names(value, into);
                }
            }
            Value::Array(items) => items.iter().for_each(|item| names(item, into)),
            _ => {}
        }
    }
    let fake = installed();
    fake.daemon.set(Daemon::Runs);
    status(&fake, true).await.unwrap();
    let mut found = Vec::new();
    names(&serde_json::from_str(&fake.said()).unwrap(), &mut found);
    assert!(found.len() > 30, "{found:?}");
    let mut command = <crate::Cli as clap::CommandFactory>::command();
    let help = command
        .find_subcommand_mut("gpu")
        .and_then(|gpu| gpu.find_subcommand_mut("status"))
        .unwrap()
        .render_long_help()
        .to_string();
    let words: Vec<&str> = help
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .collect();
    for name in found {
        assert!(words.contains(&name.as_str()), "{name} is not in the help");
        assert!(
            name.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
            "{name}"
        );
    }
}

#[tokio::test]
async fn every_command_on_another_system_changes_nothing() {
    let fake = Fake {
        here: false,
        ..machine()
    };
    for result in [
        install(&fake, None, true).await,
        remove(&fake).await,
        status(&fake, false).await,
        status(&fake, true).await,
        retry(&fake).await,
    ] {
        assert_eq!(exit_code(&result.unwrap_err()), Some(2));
    }
    assert!(fake.done.borrow().is_empty());
    assert!(fake.said().is_empty());
}
