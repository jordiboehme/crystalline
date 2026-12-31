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
        library_path: Some("onnxruntime_providers_webgpu.dll".to_string()),
    };
    vec![
        ListedDevice {
            provider: "CPUExecutionProvider".to_string(),
            is_gpu: false,
            vendor: "a processor".to_string(),
            facts: BTreeMap::new(),
            library_path: None,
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
    let model = crystalline_index::local_model("granite-embedding-97m-multilingual-r2").unwrap();
    file_of(model.into(), "<models>/onnx/model.onnx", state)
}

/// The file of the contradiction model.
fn deberta(state: OnnxFileState) -> ModelFile {
    file_of(
        nli_model(NliProfile::Full).into(),
        "<models>/contradiction/onnx/model.onnx",
        state,
    )
}

fn file_of(model: AddOnModel<'static>, path: &str, state: OnnxFileState) -> ModelFile {
    ModelFile::File {
        model,
        check: OnnxFileCheck {
            path: PathBuf::from(path),
            state,
        },
        base_missing: false,
        user_folder: false,
    }
}

/// How the daemon of a test behaves.
#[derive(Clone, Copy, PartialEq)]
enum Runs {
    No,
    Yes,
    DoesNotEnd,
    DoesNotAnswer,
}

/// A build that does everything with the add-on.
const FULL: BuildUse = BuildUse {
    card: true,
    onnx_cpu: true,
};

/// The four kinds of build.
fn builds() -> [BuildUse; 4] {
    [(true, true), (true, false), (false, true), (false, false)]
        .map(|(card, onnx_cpu)| BuildUse { card, onnx_cpu })
}

struct Fake {
    here: bool,
    state: tempfile::TempDir,
    /// The answer at the terminal, `None` without one.
    answer: Option<bool>,
    download: Result<Vec<u8>, &'static str>,
    model: RefCell<ModelFile>,
    /// `None` while the contradiction check is off.
    contradiction: RefCell<Option<ModelFile>>,
    model_download: Result<(), &'static str>,
    daemon: Cell<Runs>,
    can: BuildUse,
    vc: VcRuntime,
    developer_mode: DeveloperMode,
    off: Option<String>,
    devices: Devices,
    largest_card_mb: Option<u64>,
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
        contradiction: RefCell::default(),
        model_download: Ok(()),
        daemon: Cell::new(Runs::No),
        can: FULL,
        vc: vc(VcVersion(14, 44)),
        developer_mode: DeveloperMode::Off,
        off: None,
        devices: Devices::Listed(laptop()),
        largest_card_mb: Some(7956),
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
    fn build_use(&self) -> BuildUse {
        self.can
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
    fn note_same_files(&self, zip: &[u8]) -> bool {
        addon::note_same_files_with(&table(), zip, self.state.path())
    }
    fn remove_addon(&self) -> std::io::Result<bool> {
        self.did("remove the add-on");
        addon::remove(self.state.path())
    }
    fn remove_other_versions(&self) -> std::io::Result<Vec<String>> {
        addon::remove_other_versions(self.state.path())
    }
    async fn fetch_model_file(&self, model: AddOnModel<'static>) -> anyhow::Result<()> {
        let embeds = matches!(model, AddOnModel::Embedding(_));
        self.did(if embeds {
            "fetch the model file"
        } else {
            "fetch the contradiction model file"
        });
        self.model_download.map_err(anyhow::Error::msg)?;
        if embeds {
            self.model.replace(granite(OnnxFileState::Good));
        } else {
            self.contradiction
                .replace(Some(deberta(OnnxFileState::Good)));
        }
        Ok(())
    }
    fn has_model_files(&self) -> anyhow::Result<bool> {
        Ok(matches!(
            &*self.model.borrow(),
            ModelFile::File {
                check: OnnxFileCheck {
                    state: OnnxFileState::Good | OnnxFileState::WrongContent,
                    ..
                },
                user_folder: false,
                ..
            }
        ))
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
        self.model.replace(granite(OnnxFileState::Missing));
        Ok(Some(true))
    }
    fn marker(&self) -> Option<Marker> {
        addon::read_marker(self.state.path())
    }
    fn forget_bad_ends(&self) -> std::io::Result<bool> {
        self.did("forget");
        addon::retry(self.state.path())
    }
    async fn stop_daemon(&self) -> Stop {
        self.did("stop");
        match self.daemon.get() {
            Runs::No => Stop::None(None),
            Runs::Yes | Runs::DoesNotAnswer => {
                self.daemon.set(Runs::No);
                Stop::Ended(None)
            }
            Runs::DoesNotEnd => Stop::Running(Some(4242)),
        }
    }
    fn examine(&self) -> Examination {
        addon::examine_with(&table(), self.state.path())
    }
    fn model_files(&self) -> anyhow::Result<ModelFiles> {
        Ok(ModelFiles {
            embedding: self.model.borrow().clone(),
            contradiction: self.contradiction.borrow().clone(),
        })
    }
    fn largest_card_mb(&self) -> Option<u64> {
        self.largest_card_mb
    }
    async fn daemon(&self) -> Daemon {
        match self.daemon.get() {
            Runs::No => Daemon::None,
            Runs::DoesNotAnswer => Daemon::Silent,
            Runs::Yes | Runs::DoesNotEnd => Daemon::Answers(daemon_models(&json!({
                "embeddings": {
                    "active_model": "granite-embedding-97m-multilingual-r2",
                    "device": "cpu (onnx runtime; no dedicated card: A is integrated)",
                },
                "contradictions": { "model": "mdeberta-v3-base-xnli-2mil7", "device": null },
            }))),
        }
    }
    async fn facts(&self) -> anyhow::Result<Facts> {
        Ok(Facts {
            folder: addon::addon_dir(self.state.path()),
            addon: self.examine(),
            models: needed_files(self)?,
            vc: self.vc.clone(),
            developer_mode: self.developer_mode,
            telemetry_off: true,
            marker: self.marker(),
            off: self.off.clone(),
            daemon: self.daemon().await,
            can: self.can,
        })
    }
    async fn list_devices(&self) -> Devices {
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
    fake.daemon.set(Runs::Yes);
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
    fake.daemon.set(Runs::Yes);
    install(&fake, None, true).await.unwrap();
    assert_eq!(*fake.done.borrow(), ["fetch the model file", "stop"]);
    let said = fake.said();
    assert!(!said.contains("on GitHub"), "{said}");
    assert!(said.contains("Crystalline starts again"), "{said}");
}

/// `gpu remove` goes over this list, whatever the settings say now.
#[test]
fn every_model_that_has_a_file_for_the_add_on_is_in_the_list() {
    let ids: Vec<&str> = every_model()
        .filter(|model| model.onnx().is_some())
        .map(AddOnModel::id)
        .collect();
    assert_eq!(
        ids,
        [
            "granite-embedding-97m-multilingual-r2",
            "mdeberta-v3-base-xnli-2mil7"
        ]
    );
}

/// Its file is large, so it comes only for somebody who uses the check, after
/// its size was named.
#[tokio::test]
async fn install_brings_the_contradiction_file_only_while_the_check_is_on() {
    let fake = machine();
    install(&fake, None, true).await.unwrap();
    let said = fake.said();
    assert!(!said.contains("mdeberta"), "{said}");
    assert!(
        !fake
            .done
            .borrow()
            .contains(&"fetch the contradiction model file")
    );
    assert!(
        said.contains("Contradiction model file: not needed, evolve.contradictions is off"),
        "{said}"
    );

    // The check was switched on later, and so the command runs again.
    fake.contradiction
        .replace(Some(deberta(OnnxFileState::Missing)));
    fake.done.borrow_mut().clear();
    fake.said.borrow_mut().clear();
    let err = install(&fake, None, false).await.unwrap_err();
    assert_eq!(exit_code(&err), Some(1));
    assert!(fake.done.borrow().is_empty(), "nobody said yes");
    let said = fake.said();
    for words in [
        "the file of the model mdeberta-v3-base-xnli-2mil7 for the add-on, about 1116 MB",
        "The model files take about 2232 MB on the disk",
    ] {
        assert!(said.contains(words), "{words}: {said}");
    }
    install(&fake, None, true).await.unwrap();
    assert_eq!(
        *fake.done.borrow(),
        ["fetch the contradiction model file", "stop"]
    );
}

/// The file has 1.1 GB, so nobody downloads it for nothing.
#[tokio::test]
async fn the_contradiction_file_comes_only_for_a_card_that_can_use_it() {
    const ONLY_A_CARD: &str = "The file of the contradiction model is used only by a dedicated graphics card \
                               with 8 GB or more.";
    const FETCH: &str = "fetch the contradiction model file";
    let card_only = BuildUse {
        card: true,
        onnx_cpu: false,
    };
    for (can, largest_card_mb, comes, says) in [
        (card_only, Some(7956), true, ONLY_A_CARD),
        // Nobody knows the cards, so the user decides.
        (card_only, None, true, ONLY_A_CARD),
        (
            card_only,
            Some(5955),
            false,
            "needs a dedicated graphics card with 8 GB or more, and no card of this machine has \
             more than 5955 MB of video memory. It stays on the CPU, and its file for the \
             add-on is not downloaded.",
        ),
        (
            card_only,
            Some(0),
            false,
            "and this machine has no graphics card with memory of its own.",
        ),
        // There the CPU uses the file too.
        (FULL, Some(0), true, "Installed the GPU add-on"),
    ] {
        let fake = Fake {
            can,
            largest_card_mb,
            contradiction: RefCell::new(Some(deberta(OnnxFileState::Missing))),
            ..machine()
        };
        install(&fake, None, true).await.unwrap();
        let said = fake.said();
        let case = format!("{can:?} {largest_card_mb:?}: {said}");
        assert_eq!(fake.done.borrow().contains(&FETCH), comes, "{case}");
        assert!(said.contains(says), "{case}");
        assert_eq!(said.contains("about 1116 MB"), comes, "{case}");
        assert_eq!(said.contains(ONLY_A_CARD), says == ONLY_A_CARD, "{case}");
        // Nothing sends the user back to the command that leaves it out.
        fake.said.borrow_mut().clear();
        install(&fake, None, true).await.unwrap();
        let said = fake.said();
        assert!(said.contains("Nothing to download."), "{said}");
        assert!(!said.contains("missing, run"), "{said}");
    }

    // A file that is there already stays in use.
    let fake = Fake {
        can: card_only,
        largest_card_mb: Some(0),
        contradiction: RefCell::new(Some(deberta(OnnxFileState::Good))),
        ..installed()
    };
    let models = needed_files(&fake).unwrap();
    assert!(models.contradiction.unwrap().note().is_none());
}

#[tokio::test]
async fn install_names_every_download_of_both_models() {
    let mut contradiction = deberta(OnnxFileState::Missing);
    if let ModelFile::File { base_missing, .. } = &mut contradiction {
        *base_missing = true;
    }
    let fake = Fake {
        contradiction: RefCell::new(Some(contradiction)),
        model_download: Err("no network"),
        ..machine()
    };
    let said = format!("{:#}", install(&fake, None, true).await.unwrap_err());
    // One that fails keeps nobody from the other.
    for model in [
        "granite-embedding-97m-multilingual-r2",
        "mdeberta-v3-base-xnli-2mil7",
    ] {
        let words = format!("the file of the model {model} for the add-on is missing: no network");
        assert!(said.contains(&words), "{said}");
    }
    let said = fake.said();
    for words in [
        "the model mdeberta-v3-base-xnli-2mil7, about 558 MB",
        "about 390 MB",
        // 390 + 558 + 1116, twice.
        "take about 4128 MB on the disk",
    ] {
        assert!(said.contains(words), "{words}: {said}");
    }
}

/// With the embeddings of a service the contradiction model can still run
/// here.
#[tokio::test]
async fn one_model_is_enough_to_use_the_add_on() {
    let fake = Fake {
        model: RefCell::new(ModelFile::Remote),
        contradiction: RefCell::new(Some(deberta(OnnxFileState::Missing))),
        ..machine()
    };
    install(&fake, None, true).await.unwrap();
    let said = fake.said();
    assert!(
        said.contains("The next start of Crystalline uses the add-on."),
        "{said}"
    );
}

/// The card must have room for both models, and the embedding model comes
/// first.
#[tokio::test]
async fn status_says_which_card_each_model_gets() {
    let mut small = laptop();
    small[1]
        .facts
        .insert("DxgiVideoMemory".to_string(), "5955 MB".to_string());
    for (devices, line, card) in [
        (
            laptop(),
            "Card for the contradiction model: The dedicated card.",
            json!("The dedicated card"),
        ),
        (
            small,
            "Card for the contradiction model: none, The dedicated card has 5955 MB of video \
             memory, 6144 MB are needed",
            Value::Null,
        ),
    ] {
        let fake = Fake {
            contradiction: RefCell::new(Some(deberta(OnnxFileState::Good))),
            devices: Devices::Listed(devices),
            ..installed()
        };
        status(&fake, false).await.unwrap();
        let said = fake.said();
        assert!(said.contains(line), "{said}");
        assert!(
            said.contains("Card for the embedding model: The dedicated card."),
            "{said}"
        );
        assert!(said.contains("Contradiction model file: ok, "), "{said}");
        fake.said.borrow_mut().clear();
        status(&fake, true).await.unwrap();
        let answer: Value = serde_json::from_str(&fake.said()).unwrap();
        let choice = &answer["contradiction_choice"];
        assert_eq!(choice["card"], card);
        assert_eq!(choice["needed_memory_mb"], 6144);
        assert_eq!(answer["choice"]["card"], "The dedicated card");
        assert_eq!(answer["contradiction_model_file"]["state"], "ok");
    }
    let fake = installed();
    status(&fake, true).await.unwrap();
    let answer: Value = serde_json::from_str(&fake.said()).unwrap();
    for name in ["contradiction_choice", "contradiction_model_file"] {
        assert_eq!(answer.get(name), Some(&Value::Null), "{name}");
    }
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
        assert!(fake.said().contains("about 780 MB"), "{}", fake.said());
        // And so does what happens to a running one.
        assert!(
            fake.said()
                .contains("A running Crystalline is stopped for a moment."),
            "{}",
            fake.said()
        );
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
    assert!(said.contains("for the add-on is missing"), "{said}");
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
        (
            zip_of(ADDON_VERSION, b"another one"),
            "onnxruntime.dll has the wrong content",
        ),
        (
            zip_of(ADDON_VERSION, b"cut"),
            "onnxruntime.dll has the wrong size",
        ),
        (b"no zip".to_vec(), "not a usable add-on zip"),
        (large, "larger than the add-on"),
    ] {
        std::fs::write(&zip, bytes).unwrap();
        let fake = machine();
        fake.daemon.set(Runs::Yes);
        let said = format!("{:#}", install(&fake, Some(&zip), true).await.unwrap_err());
        assert!(said.contains(words), "{said}");
        // Not even the daemon was stopped.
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
}

#[tokio::test]
async fn a_damaged_folder_is_repaired_after_the_daemon_stopped() {
    let fake = installed();
    std::fs::write(fake.dll(), "damaged").unwrap();
    fake.daemon.set(Runs::Yes);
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
    fake.daemon.set(Runs::DoesNotEnd);
    bad_run(fake.state.path());
    // The daemon counts it when it puts a model on the card.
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
            "uses the add-on on the CPU and not the graphics card: Windows Developer Mode is on.",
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
    fake.daemon.set(Runs::Yes);
    remove(&fake).await.unwrap();
    assert_eq!(
        *fake.done.borrow(),
        ["stop", "remove the add-on", "remove the model file"]
    );
    assert!(!fake.dll().exists());
    insta::assert_snapshot!(fake.said());

    fake.said.borrow_mut().clear();
    remove(&fake).await.unwrap();
    assert!(fake.said().contains("is not installed"), "{}", fake.said());
}

#[tokio::test]
async fn nothing_to_remove_or_to_forget_stops_nothing() {
    let fake = machine();
    fake.daemon.set(Runs::Yes);
    remove(&fake).await.unwrap();
    assert!(fake.done.borrow().is_empty(), "{:?}", fake.done);
    assert_eq!(
        fake.said(),
        "The GPU add-on is not installed. Nothing was changed."
    );
    // The model file alone is something to remove.
    fake.model.replace(granite(OnnxFileState::Good));
    remove(&fake).await.unwrap();
    assert_eq!(fake.done.borrow()[0], "stop");

    let fake = installed();
    fake.daemon.set(Runs::Yes);
    retry(&fake).await.unwrap();
    // A note that a good run left has nothing to forget either.
    let (mut card, _) = CardUse::start(fake.state.path(), ADDON_VERSION, crystalline_core::VERSION);
    card.on_session_open().unwrap();
    card.on_clean_close().unwrap();
    retry(&fake).await.unwrap();
    assert!(fake.done.borrow().is_empty(), "{:?}", fake.done);
    // And neither has the open one of a model that is on the card now.
    card.on_session_open().unwrap();
    for daemon in [Runs::Yes, Runs::DoesNotAnswer] {
        fake.daemon.set(daemon);
        retry(&fake).await.unwrap();
    }
    assert!(fake.done.borrow().is_empty(), "{:?}", fake.done);
    let nothing = "No bad run on the graphics card is noted. Nothing was changed.";
    assert_eq!(fake.said(), [nothing; 4].join("\n"));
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
    fake.daemon.set(Runs::Yes);
    retry(&fake).await.unwrap();
    assert_eq!(*fake.done.borrow(), ["stop", "forget"]);
    assert_eq!(addon::read_marker(fake.state.path()), None);
    insta::assert_snapshot!(fake.said());

    fake.said.borrow_mut().clear();
    retry(&fake).await.unwrap();
    assert!(fake.said().contains("No bad run"), "{}", fake.said());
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
    fake.daemon.set(Runs::Yes);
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
    fake.daemon.set(Runs::Yes);
    status(&fake, false).await.unwrap();
    assert_eq!(
        shown(&fake),
        format!("{start}none ended badly. A model is on the card now")
    );
    fake.daemon.set(Runs::No);
    status(&fake, false).await.unwrap();
    assert_eq!(shown(&fake), format!("{start}1 ended badly"));
    status(&fake, true).await.unwrap();
    let value: Value = serde_json::from_str(&fake.said()).unwrap();
    assert_eq!(value["earlier_runs"]["bad_ends"], 1);
    fake.said.borrow_mut().clear();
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

#[tokio::test]
async fn install_says_that_a_zip_was_not_used() {
    let zip = Path::new("mine.zip");
    for state in [OnnxFileState::Good, OnnxFileState::Missing] {
        let fake = installed();
        fake.model.replace(granite(state));
        install(&fake, Some(zip), true).await.unwrap();
        assert!(
            fake.said()
                .contains("The add-on is complete, so mine.zip was not used."),
            "{}",
            fake.said()
        );
    }
}

/// Then the next update knows the zip and does not fetch it again.
#[tokio::test]
async fn install_notes_another_zip_with_the_same_files() {
    let fake = installed();
    let mut zip = zip::ZipWriter::new_append(std::io::Cursor::new(good_zip())).unwrap();
    zip.set_comment("packed again").unwrap();
    let zip = zip.finish().unwrap().into_inner();
    let path = fake.state.path().join("again.zip");
    std::fs::write(&path, &zip).unwrap();
    let from = || addon::installed_from(fake.state.path());
    assert_ne!(from(), Some(Sha256Digest::of(&zip)));
    install(&fake, Some(&path), true).await.unwrap();
    assert_eq!(from(), Some(Sha256Digest::of(&zip)));
    assert!(fake.done.borrow().is_empty(), "{:?}", fake.done);
}

/// No text promises more than the build does with the add-on.
#[tokio::test]
async fn every_text_follows_what_the_build_does_with_the_add_on() {
    for can in builds() {
        let fake = Fake { can, ..machine() };
        install(&fake, None, true).await.unwrap();
        let said = fake.said();
        assert_eq!(
            said.contains("does not use it yet") || said.contains("the graphics card yet"),
            !can.card,
            "{can:?}: {said}"
        );
        let last = said.lines().last().unwrap();
        let expected = match (can.card, can.onnx_cpu) {
            (true, _) => "The next start of Crystalline uses the add-on.",
            (false, true) => {
                "The next start of Crystalline uses the add-on on the CPU and not the graphics \
                 card: this version of Crystalline does not use the graphics card yet."
            }
            (false, false) => {
                "This version of Crystalline does not use the add-on yet. The models run on the \
                 CPU as before."
            }
        };
        assert_eq!(last, expected, "{can:?}");

        // Developer Mode closes the card, and the rest depends on the CPU path.
        let fake = Fake {
            can,
            developer_mode: DeveloperMode::On,
            ..installed()
        };
        status(&fake, false).await.unwrap();
        let said = fake.said();
        assert_eq!(
            said.contains("The add-on still runs the model on the CPU."),
            can.onnx_cpu,
            "{can:?}: {said}"
        );

        let fake = Fake { can, ..installed() };
        status(&fake, true).await.unwrap();
        let value: Value = serde_json::from_str(&fake.said()).unwrap();
        assert_eq!(value["choice"]["card"].is_string(), can.card, "{value}");
        assert_eq!(value["choice"]["reason"].is_string(), !can.card, "{value}");

        let fake = Fake { can, ..installed() };
        bad_run(fake.state.path());
        retry(&fake).await.unwrap();
        assert_eq!(
            fake.said().contains("tries the graphics card again"),
            can.card,
            "{can:?}: {}",
            fake.said()
        );
    }
}

#[tokio::test]
async fn a_closed_card_without_the_cpu_path_leaves_the_add_on_unused() {
    let fake = Fake {
        can: BuildUse {
            card: true,
            onnx_cpu: false,
        },
        developer_mode: DeveloperMode::On,
        ..machine()
    };
    install(&fake, None, true).await.unwrap();
    assert!(
        fake.said().ends_with(
            "The next start of Crystalline does not use the add-on: Windows Developer Mode is on."
        ),
        "{}",
        fake.said()
    );
}

#[tokio::test]
async fn the_choice_knows_the_model() {
    for (model, why) in [
        (ModelFile::Remote, "come from a service"),
        (
            ModelFile::None {
                model: "x".to_string(),
            },
            "has no file for the add-on",
        ),
        (granite(OnnxFileState::Missing), "its file is missing"),
        (granite(OnnxFileState::WrongContent), "the wrong content"),
        (granite(OnnxFileState::OlderModel), "an older version"),
    ] {
        let fake = installed();
        fake.model.replace(model);
        status(&fake, true).await.unwrap();
        let value: Value = serde_json::from_str(&fake.said()).unwrap();
        assert_eq!(value["choice"]["card"], Value::Null);
        let reason = value["choice"]["reason"].as_str().unwrap();
        assert!(reason.contains(why), "{reason}");
    }
}

#[tokio::test]
async fn a_daemon_that_does_not_answer_is_shown_as_running() {
    let fake = installed();
    fake.daemon.set(Runs::DoesNotAnswer);
    status(&fake, false).await.unwrap();
    let said = fake.said();
    assert!(
        said.ends_with("Running Crystalline: running, but it does not answer"),
        "{said}"
    );
    fake.said.borrow_mut().clear();
    status(&fake, true).await.unwrap();
    let value: Value = serde_json::from_str(&fake.said()).unwrap();
    assert_eq!(
        value["daemon"],
        json!({ "running": true, "answers": false, "models": [] })
    );
}

#[tokio::test]
async fn a_daemon_is_asked_for_a_limited_time() {
    let wait = Duration::from_millis(50);
    let asked = daemon_answer(std::future::pending(), wait).await;
    assert_eq!(asked, Daemon::Silent);
    let long = Duration::from_secs(60);
    let asked = daemon_answer(async { Ok(None) }, long).await;
    assert_eq!(asked, Daemon::None);
    let asked = daemon_answer(async { bail!("broken") }, long).await;
    assert_eq!(asked, Daemon::Silent);
    let asked = daemon_answer(async { Ok(Some(json!({}))) }, long).await;
    assert_eq!(asked, Daemon::Answers(Vec::new()));
}

#[test]
fn a_model_file_is_fetched_only_where_it_can_be_used() {
    for (state, user_folder, step) in [
        (None, false, FileStep::Nothing),
        (Some(OnnxFileState::Good), false, FileStep::Nothing),
        (Some(OnnxFileState::OlderModel), false, FileStep::Nothing),
        (Some(OnnxFileState::Missing), true, FileStep::Download),
        (Some(OnnxFileState::WrongContent), false, FileStep::Replace),
        (Some(OnnxFileState::WrongContent), true, FileStep::Refuse),
    ] {
        assert_eq!(file_step(state, user_folder), step, "{state:?}");
    }
}

/// A process that lists the cards and does as `script` says.
#[cfg(unix)]
async fn lister(script: &str, wait: Duration) -> Devices {
    let mut command = tokio::process::Command::new("sh");
    command.args(["-c", script]);
    ask_lister(command, wait).await
}

#[cfg(unix)]
#[tokio::test]
async fn a_driver_that_ends_the_listing_process_is_a_reason() {
    let long = Duration::from_secs(60);
    let answer = serde_json::to_string(&Devices::Listed(laptop())).unwrap();
    assert!(!answer.contains('\n'));
    // A driver prints around the answer, and ends the process after it.
    let script = format!("echo a driver; echo '{answer}'; echo more; kill -9 $$");
    assert_eq!(lister(&script, long).await, Devices::Listed(laptop()));

    let reason = |devices: Devices| match devices {
        Devices::Unknown(why) => why,
        Devices::Listed(_) => panic!("{devices:?}"),
    };
    // Or it hangs in the driver after the answer.
    let script = format!("echo '{answer}'; exec sleep 60");
    let started = std::time::Instant::now();
    assert_eq!(lister(&script, long).await, Devices::Listed(laptop()));
    assert!(started.elapsed() < Duration::from_secs(30));

    let why = reason(lister("kill -9 $$", long).await);
    assert!(why.contains("crashed"), "{why}");
    assert!(why.contains("driver"), "{why}");
    // An end of its own says nothing about a driver.
    for script in ["echo nothing useful", "exit 1"] {
        let why = reason(lister(script, long).await);
        assert!(why.contains("gave no answer"), "{why}");
        assert!(!why.contains("driver"), "{why}");
    }
    let why = reason(lister("exec sleep 60", Duration::from_secs(1)).await);
    assert!(why.contains("did not end within 1 seconds"), "{why}");
    let missing = tokio::process::Command::new("/nowhere/crystalline");
    let why = reason(ask_lister(missing, long).await);
    assert!(why.contains("could not start"), "{why}");
}

#[test]
fn only_an_error_of_the_system_is_a_crash() {
    for (code, is) in [
        (None, true),
        (Some(0xC000_0005_u32.cast_signed()), true),
        (Some(0xC000_0409_u32.cast_signed()), true),
        (Some(0), false),
        (Some(1), false),
        (Some(101), false),
    ] {
        assert_eq!(crashed(code), is, "{code:?}");
    }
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
    fake.daemon.set(Runs::Yes);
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
