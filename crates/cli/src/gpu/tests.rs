//! The four commands on a machine made of a temporary folder and answers from
//! the test: the add-on's folder is a real one with a small table of files,
//! the network, the daemon and Windows are not.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::Write;

use crystalline_core::addon::{CardUse, PinnedFile};
use crystalline_core::update::Sha256Digest;
use crystalline_index::addon_facts::OnCard;
use crystalline_index::onnx::guard::{VC_RUNTIME_FILES, VcVersion};
use crystalline_index::onnx::proof::{CardCheck, Rise};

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

/// [`granite`] in a model folder of the user.
fn in_own_folder(state: OnnxFileState) -> ModelFile {
    let mut file = granite(state);
    if let ModelFile::File { user_folder, .. } = &mut file {
        *user_folder = true;
    }
    file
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
    /// How often the daemon was asked.
    asked: Cell<usize>,
    /// What a running daemon says.
    answer_of_daemon: Value,
    can: BuildUse,
    vc: VcRuntime,
    developer_mode: DeveloperMode,
    off: Option<OffBy>,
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
        asked: Cell::new(0),
        answer_of_daemon: json!({
            "embeddings": {
                "active_model": "granite-embedding-97m-multilingual-r2",
                "device": "cpu (onnx runtime; no dedicated card: A is integrated)",
            },
            "contradictions": { "model": "mdeberta-v3-base-xnli-2mil7", "device": null },
        }),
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
        self.asked.set(self.asked.get() + 1);
        match self.daemon.get() {
            Runs::No => Daemon::None,
            Runs::DoesNotAnswer => Daemon::Silent,
            Runs::Yes | Runs::DoesNotEnd => Daemon::Answers(daemon_models(&self.answer_of_daemon)),
        }
    }
    fn facts_beside(&self, daemon: Daemon) -> anyhow::Result<Facts> {
        Ok(Facts {
            folder: addon::addon_dir(self.state.path()),
            addon: self.examine(),
            models: needed_files(self)?,
            largest_card_mb: self.largest_card_mb,
            vc: self.vc.clone(),
            developer_mode: self.developer_mode,
            telemetry_off: true,
            marker: self.marker(),
            off: self.off,
            daemon,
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
            "stays on the CPU, and its file for the add-on is not downloaded: no dedicated card: \
             the largest one has 5955 MB of video memory, 6145 MB are needed. A dedicated \
             graphics card with 8 GB or more is large enough.",
        ),
        (
            card_only,
            Some(0),
            false,
            "no dedicated card: no graphics card was found.",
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
        let words =
            format!("the file of the model {model} for the add-on is not ready: no network");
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
            "Card for the contradiction model: none, no dedicated card: The dedicated card has \
             5955 MB of video memory, 6145 MB are needed",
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
        assert_eq!(choice["needed_memory_mb"], 6145);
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
    assert_eq!(
        said,
        "the file of the model granite-embedding-97m-multilingual-r2 for the add-on is not ready: \
         no network. A model without its file runs on the CPU. Run crystalline gpu install again"
    );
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
            "uses the add-on on the CPU and not the graphics card: Windows Developer Mode is on, \
             the graphics card cannot be used with it.",
        ),
        (
            Fake {
                off: Some(OffBy::Setting),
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

/// Whatever keeps the library out keeps ONNX Runtime on the CPU away too, so
/// no text promises it.
#[tokio::test]
async fn nothing_promises_onnx_runtime_when_the_library_is_not_loaded() {
    let mut facts = installed().facts().await.unwrap();
    facts.developer_mode = DeveloperMode::On;
    assert!(next_start(&facts).contains("uses the add-on on the CPU"));

    facts.telemetry_off = false;
    let next = next_start(&facts);
    assert!(
        next.contains("does not use the add-on: telemetry"),
        "{next}"
    );
}

/// Nothing on disk says that ONNX Runtime gave wrong results, only the daemon
/// does.
#[tokio::test]
async fn onnx_runtime_on_the_cpu_is_named_when_the_daemon_says_so() {
    let mut fake = installed();
    fake.developer_mode = DeveloperMode::On;
    let mode = CpuReason::DeveloperMode(DeveloperModeWhy::On);
    let onnx = format!("cpu (onnx runtime; {mode})");
    let candle = format!("cpu ({mode}; fallback: onnx runtime vectors differ by 1.0e-2)");
    let later = "cpu (onnx runtime failed at runtime: lost)".to_string();
    for (device, daemon, named) in [
        (&onnx, Runs::Yes, true),
        (&onnx, Runs::No, false),
        (&onnx, Runs::DoesNotAnswer, false),
        (&candle, Runs::Yes, false),
        (&later, Runs::Yes, false),
    ] {
        fake.daemon.set(daemon);
        fake.answer_of_daemon = json!({ "embeddings": { "active_model": "x", "device": device } });
        let facts = fake.facts().await.unwrap();
        let said = render_devices(&facts, &fake.devices);
        assert_eq!(
            said.contains("ONNX Runtime runs it on the CPU."),
            named,
            "{said}"
        );
        // Every reason is in the daemon's own line.
        let line = format!("embedding model x: {device}");
        assert_eq!(said.contains(&line), daemon == Runs::Yes, "{said}");
    }
}

/// Without a card the add-on is of use all the same, and nobody else says it
/// while no daemon answers.
#[tokio::test]
async fn without_an_answer_status_says_what_the_next_start_tries() {
    let next = "The next start tries it on the CPU with ONNX Runtime.";
    let says = |facts: &Facts| render_devices(facts, &Devices::Listed(Vec::new())).contains(next);
    let mut fake = installed();
    for (daemon, said) in [
        (Runs::No, true),
        (Runs::DoesNotAnswer, true),
        (Runs::Yes, false),
    ] {
        fake.daemon.set(daemon);
        assert_eq!(says(&fake.facts().await.unwrap()), said);
    }
    fake.daemon.set(Runs::No);
    let mut facts = fake.facts().await.unwrap();
    for file in [
        granite(OnnxFileState::Missing),
        granite(OnnxFileState::Unreadable),
        ModelFile::Remote,
        ModelFile::None {
            model: "x".to_string(),
        },
    ] {
        facts.models.embedding = file;
        assert!(!says(&facts), "{:?}", facts.models.embedding);
    }
    // What keeps the library out keeps this away too.
    fake.off = Some(OffBy::Setting);
    assert!(!says(&fake.facts().await.unwrap()));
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

/// A daemon with the embedding model on the card.
fn on_the_card() -> Fake {
    let mut fake = installed();
    fake.daemon.set(Runs::Yes);
    // Written by the function the daemon uses.
    let check = CardCheck {
        what: "embedding model".to_string(),
        card: "The dedicated card".to_string(),
        luid: 120327,
        took: Duration::from_millis(1500),
        largest_difference: 0.0000021,
        rises: vec![Rise {
            luid: 120327,
            name: "The dedicated card".to_string(),
            software: false,
            local_mb: 812,
            non_local_mb: 3,
        }],
        proven: true,
    };
    addon_facts::note_device(
        &mut fake.answer_of_daemon["embeddings"],
        OnCard::Embedding,
        Some(&DeviceReport::webgpu("The dedicated card")),
        &[check],
    );
    fake
}

#[tokio::test]
async fn status_shows_what_the_check_on_the_card_measured() {
    let mut fake = on_the_card();
    status(&fake, false).await.unwrap();
    let said = fake.said();
    let shown = said.split("Running Crystalline:\n").nth(1).unwrap();
    assert_eq!(
        shown,
        "  embedding model granite-embedding-97m-multilingual-r2: webgpu (The dedicated card)\n    \
         Its results on the card differ from the expected ones by 0.0000021 at most. The card's \
         memory use changed by +815 MB when the first model was loaded on it.\n  \
         contradiction model mdeberta-v3-base-xnli-2mil7: not loaded"
    );
    fake.said.borrow_mut().clear();
    status(&fake, true).await.unwrap();
    let value: Value = serde_json::from_str(&fake.said()).unwrap();
    let models = &value["daemon"]["models"];
    assert_eq!(models[0]["card_check"]["memory_rise"][0]["local_mb"], 812);
    assert_eq!(models[1]["card_check"], Value::Null);

    // Kept by a tester although nothing proved the card.
    let check = &mut fake.answer_of_daemon["embeddings"]["card_check"];
    check["proven"] = json!(false);
    check["memory_rise"] = json!([]);
    fake.said.borrow_mut().clear();
    status(&fake, false).await.unwrap();
    assert!(
        fake.said().contains(
            "How the card's memory use changed is not known, which does not prove that it is \
             this card."
        ),
        "{}",
        fake.said()
    );
}

#[test]
fn a_small_number_is_written_out() {
    for (number, text) in [
        (0.0, "0"),
        (0.0000021, "0.0000021"),
        (0.001, "0.0010"),
        (0.25, "0.25"),
        (3.0, "3.0"),
        (f32::NAN, "NaN"),
    ] {
        assert_eq!(plain_number(number), text);
    }
}

/// A machine where a load ends with this reason, and whether the reason is
/// known before the cards are.
fn machines_with_a_reason() -> Vec<(Fake, CpuReason)> {
    let fallback = |why: &str| CpuReason::Fallback(why.to_string());
    let mut all = Vec::new();
    for by in [OffBy::Environment, OffBy::Setting] {
        let fake = Fake {
            off: Some(by),
            ..installed()
        };
        all.push((fake, CpuReason::Off(by)));
    }
    let fake = installed();
    let ours = addon::addon_dir(fake.state.path());
    std::fs::rename(&ours, ours.with_file_name("ort1.0.0-webgpu0.1.0")).unwrap();
    all.push((
        fake,
        fallback("gpu add-on is for another version, run crystalline gpu install"),
    ));
    let fake = installed();
    std::fs::write(fake.dll(), "damaged").unwrap();
    all.push((
        fake,
        fallback("gpu add-on is damaged: onnxruntime.dll, run crystalline gpu install"),
    ));
    for found in [
        VcFile::Missing,
        VcFile::Unreadable,
        VcFile::Version(VcVersion(14, 20)),
    ] {
        let mut runtime = vc(VcVersion(14, 44));
        runtime.files[1].1 = found;
        let why = fallback(&runtime.problem().unwrap());
        let fake = Fake {
            vc: runtime,
            ..installed()
        };
        all.push((fake, why));
    }
    let fake = installed();
    bad_run(fake.state.path());
    bad_run(fake.state.path());
    all.push((fake, CpuReason::BadEnds));
    for (developer_mode, why) in [
        (DeveloperMode::On, DeveloperModeWhy::On),
        (DeveloperMode::Unknown, DeveloperModeWhy::Unknown),
    ] {
        let fake = Fake {
            developer_mode,
            ..installed()
        };
        all.push((fake, CpuReason::DeveloperMode(why)));
    }
    for state in [
        OnnxFileState::Missing,
        OnnxFileState::WrongContent,
        OnnxFileState::Unreadable,
        OnnxFileState::OlderModel,
    ] {
        let fake = installed();
        fake.model.replace(granite(state));
        let why = addon_facts::model_file_problem(state, false).unwrap();
        all.push((fake, why));
    }
    let fake = installed();
    fake.model
        .replace(in_own_folder(OnnxFileState::WrongContent));
    let why = addon_facts::model_file_problem(OnnxFileState::WrongContent, true).unwrap();
    assert!(why.words().contains("delete the file yourself"), "{why}");
    all.push((fake, why));
    all
}

/// `crystalline status` prints the device of the loaded model, which is the
/// reason itself. The other two commands work it out from the machine and
/// must come to the same words, for both models.
#[tokio::test]
async fn status_gpu_status_and_doctor_say_the_same_about_every_reason() {
    let mut golden = Vec::new();
    for (mut fake, reason) in machines_with_a_reason() {
        // The contradiction model alone has the file of this case.
        let state = match &*fake.model.borrow() {
            ModelFile::File { check, .. } => check.state,
            _ => unreachable!(),
        };
        let own = matches!(
            &*fake.model.borrow(),
            ModelFile::File {
                user_folder: true,
                ..
            }
        );
        let mut other = deberta(state);
        if let ModelFile::File { user_folder, .. } = &mut other {
            *user_folder = own;
        }
        let of_the_file = state != OnnxFileState::Good;
        for contradiction in [false, true] {
            if contradiction {
                fake.contradiction = RefCell::new(Some(other.clone()));
                if of_the_file {
                    fake.model.replace(granite(OnnxFileState::Good));
                }
            }
            let facts = fake.facts().await.unwrap();
            let Devices::Listed(cards) = &fake.devices else {
                unreachable!()
            };
            let look = doctor::judge(&facts).unwrap();
            let onnx = matches!(reason, CpuReason::BadEnds | CpuReason::DeveloperMode(_));
            let start = if onnx { "cpu (onnx runtime; " } else { "cpu (" };
            for (kind, file, need_mb) in facts.models.with_needs() {
                let chosen = choice(&facts, file, need_mb, cards);
                let (embeds, device) = match kind {
                    "embedding" => (true, look.embedding.as_ref()),
                    _ => (false, look.contradiction.as_ref()),
                };
                let device = device.unwrap();
                if contradiction && of_the_file && embeds {
                    assert!(chosen.is_ok(), "{chosen:?}");
                    assert!(device.starts_with("webgpu or cpu ("), "{device}");
                    continue;
                }
                assert_eq!(chosen, Err(reason.words()), "{kind}");
                assert_eq!(*device, format!("{start}{reason})"), "{kind}");
            }
            assert_eq!(look.contradiction.is_some(), contradiction);
            let warnings = match reason {
                // Somebody chose it.
                CpuReason::Off(_) => Vec::new(),
                _ if contradiction && of_the_file => {
                    vec![format!("contradiction model: {}", reason.explained())]
                }
                // Once, although it holds for both models.
                _ => vec![reason.explained()],
            };
            assert_eq!(look.said.warnings, warnings, "{reason}");
            assert_eq!(look.said.hint, None);
            if !contradiction {
                golden.push(format!("device: {}", look.embedding.unwrap()));
                golden.extend(look.said.lines());
            }
        }
    }
    insta::assert_snapshot!(golden.join("\n"));
}

/// `gpu install` leaves the large file out there, so nobody is sent back to
/// it, and the words are those of `gpu status`.
#[tokio::test]
async fn doctor_and_gpu_status_say_that_the_card_is_too_small_for_the_contradiction_model() {
    let card_only = BuildUse {
        card: true,
        onnx_cpu: false,
    };
    let why = "no dedicated card: the largest one has 5955 MB of video memory, 6145 MB are needed";
    for state in [OnnxFileState::Missing, OnnxFileState::Good] {
        let fake = Fake {
            can: card_only,
            largest_card_mb: Some(5955),
            contradiction: RefCell::new(Some(deberta(state))),
            ..installed()
        };
        let facts = fake.facts().await.unwrap();
        let look = doctor::judge(&facts).unwrap();
        assert!(look.embedding.unwrap().starts_with("webgpu or cpu ("));
        assert_eq!(look.contradiction.unwrap(), format!("cpu ({why})"));
        assert_eq!(look.said, doctor::GpuDoctor::default());
        if state == OnnxFileState::Missing {
            let file = facts.models.contradiction.as_ref().unwrap();
            assert!(file.note().unwrap().contains(why));
            let chosen = choice(&facts, file, CONTRADICTION_CARD_MEMORY_MB, &laptop());
            assert_eq!(chosen, Err(why.to_string()));
            fake.said.borrow_mut().clear();
            status(&fake, true).await.unwrap();
            let answer: Value = serde_json::from_str(&fake.said()).unwrap();
            let file = &answer["contradiction_model_file"];
            assert_eq!(file["state"], "no_card_for_this_model");
        }
    }
}

/// With the embeddings of a service doctor still answers for the other model,
/// and about a check that is off it says nothing.
#[tokio::test]
async fn doctor_answers_for_each_model_that_runs_here() {
    let fake = installed();
    fake.model.replace(ModelFile::Remote);
    assert_eq!(doctor::judge(&fake.facts().await.unwrap()), None);
    fake.contradiction
        .replace(Some(deberta(OnnxFileState::Missing)));
    let look = doctor::judge(&fake.facts().await.unwrap()).unwrap();
    assert_eq!(look.embedding, None);
    let device = look.contradiction.unwrap();
    assert!(device.contains("the model file for the add-on is missing"));
    assert_eq!(look.said.warnings.len(), 1);

    // No card here helps, so nobody is told to install something.
    let fake = Fake {
        can: BuildUse {
            card: true,
            onnx_cpu: false,
        },
        largest_card_mb: Some(0),
        ..machine()
    };
    assert_eq!(
        doctor::judge(&fake.facts().await.unwrap()).unwrap().said,
        doctor::GpuDoctor::default()
    );
}

/// The file of one model keeps the other from nothing.
#[tokio::test]
async fn a_contradiction_file_that_cannot_be_read_is_left_alone() {
    let unreadable = || RefCell::new(Some(deberta(OnnxFileState::Unreadable)));
    let fake = Fake {
        contradiction: unreadable(),
        ..installed()
    };
    let err = install(&fake, None, true).await.unwrap_err().to_string();
    assert!(
        err.starts_with(
            "mdeberta-v3-base-xnli-2mil7: the model file for the add-on cannot be read"
        ),
        "{err}"
    );
    assert!(fake.done.borrow().is_empty(), "{:?}", fake.done);
    status(&fake, true).await.unwrap();
    let answer: Value = serde_json::from_str(&fake.said()).unwrap();
    assert_eq!(answer["contradiction_model_file"]["state"], "unreadable");

    let fake = Fake {
        contradiction: unreadable(),
        ..installed()
    };
    fake.model.replace(granite(OnnxFileState::Missing));
    install(&fake, None, true).await.unwrap();
    assert_eq!(*fake.done.borrow(), ["fetch the model file", "stop"]);
    let said = fake.said();
    assert!(
        said.contains("Contradiction model file: cannot be read now"),
        "{said}"
    );
    assert!(
        said.contains("The next start of Crystalline uses the add-on."),
        "{said}"
    );
}

#[tokio::test]
async fn only_the_cards_can_say_that_there_is_no_dedicated_one() {
    let fake = installed();
    let facts = fake.facts().await.unwrap();
    let why = choice(
        &facts,
        &facts.models.embedding,
        EMBEDDING_CARD_MEMORY_MB,
        &laptop()[..1],
    )
    .unwrap_err();
    assert!(why.starts_with("no dedicated card: "), "{why}");
    // So doctor leaves it open.
    let doctor::Look {
        embedding, said, ..
    } = doctor::judge(&facts).unwrap();
    let device = embedding.unwrap();
    assert!(device.starts_with("webgpu or cpu ("), "{device}");
    assert_eq!(said, doctor::GpuDoctor::default());
}

#[test]
fn doctor_names_everything_that_is_wrong_loads_nothing_and_asks_nobody() {
    let mut fake = installed();
    std::fs::write(fake.dll(), "damaged").unwrap();
    bad_run(fake.state.path());
    bad_run(fake.state.path());
    fake.developer_mode = DeveloperMode::On;
    fake.vc.files.clear();
    fake.daemon.set(Runs::DoesNotAnswer);
    let doctor::Look {
        embedding, said, ..
    } = doctor::look_at(&fake, None, false).unwrap().unwrap();
    let device = embedding.unwrap();
    assert!(device.contains("damaged"), "{device}");
    assert_eq!(said.warnings.len(), 4, "{:?}", said.warnings);
    assert!(fake.done.borrow().is_empty(), "nothing is loaded");
    assert_eq!(fake.asked.get(), 0);
}

/// An open note beside a daemon that does not answer is no bad end.
#[test]
fn doctor_counts_no_bad_end_while_a_daemon_runs() {
    let fake = installed();
    bad_run(fake.state.path());
    bad_run(fake.state.path());
    let said = |runs| doctor::look_at(&fake, None, runs).unwrap().unwrap().said;
    assert_eq!(said(true).warnings, Vec::<String>::new());
    assert_eq!(said(false).warnings, [CpuReason::BadEnds.explained()]);
}

#[test]
fn doctor_says_when_a_warning_holds_while_the_model_is_on_the_card() {
    let mut fake = on_the_card();
    fake.developer_mode = DeveloperMode::On;
    let status = fake.answer_of_daemon.clone();
    let said = doctor::look_at(&fake, Some(&status), true)
        .unwrap()
        .unwrap()
        .said;
    assert_eq!(said.warnings.len(), 1);
    assert!(
        said.warnings[0].starts_with(
            "the model is on the graphics card now, this holds from the next start of \
             Crystalline on: Windows Developer Mode is on"
        ),
        "{:?}",
        said.warnings
    );
}

/// The daemon can have another environment than doctor.
#[test]
fn doctor_says_nothing_about_an_add_on_the_daemon_has_switched_off() {
    let mut damaged = installed();
    std::fs::write(damaged.dll(), "damaged").unwrap();
    damaged.developer_mode = DeveloperMode::On;
    for fake in [machine(), damaged] {
        for by in [OffBy::Environment, OffBy::Setting] {
            let device = format!("cpu ({})", CpuReason::Off(by));
            let status = json!({ "embeddings": { "active_model": "x", "device": device } });
            let found = doctor::look_at(&fake, Some(&status), true).unwrap();
            let look = doctor::Look {
                embedding: Some(device),
                ..doctor::Look::default()
            };
            assert_eq!(found, Some(look));
        }
    }
}

#[tokio::test]
async fn a_model_file_that_cannot_be_read_is_left_alone() {
    let fake = installed();
    fake.model.replace(granite(OnnxFileState::Unreadable));
    let err = install(&fake, None, true).await.unwrap_err().to_string();
    assert!(err.contains("cannot be read now"), "{err}");
    assert!(fake.done.borrow().is_empty(), "{:?}", fake.done);

    // The add-on itself is still brought.
    let fake = machine();
    fake.model.replace(granite(OnnxFileState::Unreadable));
    install(&fake, None, true).await.unwrap();
    assert_eq!(*fake.done.borrow(), ["fetch the add-on", "stop", "install"]);
    let said = fake.said();
    let last = said.lines().last().unwrap();
    assert!(
        last.contains("does not use the add-on: the model file"),
        "{said}"
    );
}

/// On Postgres the settings are in the database. Only a real one shows the
/// difference, and only Windows runs these commands, so this reads the code.
#[test]
fn the_commands_that_follow_settings_read_all_of_them() {
    let source = include_str!("../gpu.rs").replace("\r\n", "\n");
    let (_, run) = source.split_once("\npub(crate) async fn run(").unwrap();
    for command in ["Install {", "Status {", "ListCards {"] {
        let (_, arm) = run.split_once(&format!("\n        {command}")).unwrap();
        let arm = arm.split("Here::").nth(1).unwrap();
        assert!(arm.starts_with("with_all_settings("), "{command}");
    }
}

#[test]
fn an_add_on_that_cannot_be_read_is_not_called_damaged() {
    let state = AddonState::Damaged {
        file: "a.dll".to_string(),
        problem: FileProblem::Unreadable("busy".to_string()),
    };
    assert_eq!(
        addon_line(&state),
        "a.dll cannot be read: busy. Maybe another program uses it, restart Crystalline to try \
         again"
    );
}

#[tokio::test]
async fn doctor_hints_at_the_add_on_only_where_it_helps() {
    for can in builds() {
        let fake = Fake { can, ..machine() };
        let found = doctor::judge(&fake.facts().await.unwrap());
        if !can.card && !can.onnx_cpu {
            assert_eq!(found, None);
            continue;
        }
        let doctor::Look {
            embedding, said, ..
        } = found.unwrap();
        assert_eq!(embedding.unwrap(), "cpu");
        assert_eq!(said.warnings, Vec::<String>::new());
        let hint = said.hint.unwrap();
        assert!(hint.contains("run crystalline gpu install"), "{hint}");
        // Only a dedicated card is promised without the way over the CPU.
        assert!(
            hint.contains("dedicated graphics card") || !can.card,
            "{hint}"
        );
        assert_eq!(hint.contains("on the CPU"), can.onnx_cpu, "{hint}");
    }
    let hint = |fake: Fake| async move {
        let found = doctor::judge(&fake.facts().await.unwrap());
        found.and_then(|look| look.said.hint)
    };
    let fake = Fake {
        developer_mode: DeveloperMode::On,
        ..machine()
    };
    let said = hint(fake).await.unwrap();
    assert!(said.contains("turn Developer Mode off"), "{said}");

    let off = Fake {
        off: Some(OffBy::Setting),
        ..machine()
    };
    assert_eq!(hint(off).await, None);
    for model in [
        ModelFile::Remote,
        ModelFile::None {
            model: "x".to_string(),
        },
    ] {
        let fake = machine();
        fake.model.replace(model);
        assert_eq!(hint(fake).await, None);
    }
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
        assert!(
            said.contains("the models run on the CPU until then"),
            "{said}"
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
            "The next start of Crystalline does not use the add-on: Windows Developer Mode is on, \
             the graphics card cannot be used with it."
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
        (granite(OnnxFileState::Missing), "add-on is missing"),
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
        (Some(OnnxFileState::Unreadable), false, FileStep::Wait),
        (Some(OnnxFileState::Unreadable), true, FileStep::Wait),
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
    let fake = on_the_card();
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
