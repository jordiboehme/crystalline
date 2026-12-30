//! `crystalline gpu install | remove | status | retry`: the optional GPU
//! add-on for Windows x64.
//!
//! Each command is a plain course of steps over a [`Machine`], so all of them
//! are tested on every system. [`Here`] is the real one. Nothing in this file
//! loads a DLL but `gpu status`, which lists the graphics cards and ends.
//!
//! Windows does not replace or delete a DLL that a program has loaded. So
//! whatever changes the add-on's folder stops the daemon first and waits until
//! its process is gone, and changes nothing when it does not end.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use crystalline_core::addon::{
    self, ADDON_VERSION, AddonError, AddonState, Examination, FileProblem, GpuAllowed, Marker,
};
use crystalline_core::config::{self, EmbeddingsConfig};
use crystalline_core::update::display_path;
use crystalline_index::addon_facts::{
    self, ADDON_EXISTS_HERE, EMBEDDING_CARD_MEMORY_MB, VcRuntime,
};
use crystalline_index::onnx::card::{Card, CardChoice, ListedDevice, choose_card};
use crystalline_index::onnx::guard::{
    DeveloperMode, VC_RUNTIME_INSTALLER, VC_RUNTIME_MINIMUM, VcFile,
};
use crystalline_index::{LocalModel, OnnxFileCheck, OnnxFileState, SnapshotChoice};
use crystalline_service::instance::{DaemonStop, StoppedDaemon};
use serde_json::{Value, json};

use crate::ExitWith;

/// The exit code on a system without an add-on.
const EXIT_NOT_HERE: u8 = 2;

const NOT_HERE: &str =
    "The GPU add-on exists only for Windows on x64 processors. Nothing was changed.";

/// The approximate size of the add-on's zip, in megabytes.
const ADDON_DOWNLOAD_MB: u64 = 21;

const FROM_HINT: &str =
    "If you have the zip of the add-on, install it with: crystalline gpu install --from <zip>";

const FILES_IN_USE: &str = "Windows does not change files that are in use";

const STARTS_AGAIN: &str = "Crystalline starts again with the next session of your AI tool. \
     If you started it yourself, start it again the same way.";

/// The model file that the add-on runs, as this setup needs it.
#[derive(Debug, Clone)]
enum ModelFile {
    /// The embeddings come from a service, so no model runs here.
    Remote,
    /// This model has no file for the add-on.
    None { model: String },
    /// This one has.
    File {
        model: &'static LocalModel,
        check: OnnxFileCheck,
        /// Whether the model's own files must be downloaded too.
        base_missing: bool,
        /// Whether the user provides the model folder.
        user_folder: bool,
    },
}

impl ModelFile {
    /// Whether `gpu install` can bring something.
    fn must_be_fetched(&self) -> bool {
        matches!(
            self,
            ModelFile::File {
                check: OnnxFileCheck {
                    state: OnnxFileState::Missing | OnnxFileState::WrongContent,
                    ..
                },
                ..
            }
        )
    }

    /// The setup in one line, `None` when the file is there or can be fetched.
    fn note(&self) -> Option<String> {
        match self {
            ModelFile::Remote => Some(
                "The embeddings come from a service on the network, so the embedding model does \
                 not run on this machine."
                    .to_string(),
            ),
            ModelFile::None { model } => Some(format!(
                "The model {model} has no file for the add-on. It stays on the CPU."
            )),
            ModelFile::File { model, check, .. } if check.state == OnnxFileState::OlderModel => {
                Some(format!(
                    "The index uses an older version of the model {}, and the add-on has no \
                     file for that one. It stays on the CPU.",
                    model.id
                ))
            }
            ModelFile::File { .. } => None,
        }
    }
}

/// What happened to a running daemon.
enum Stop {
    /// None ran.
    None,
    /// It ended. Connected sessions wait while the value lives.
    Ended(#[allow(dead_code)] Option<StoppedDaemon>),
    /// It is still there.
    Running(Option<u32>),
}

/// What a running daemon says about one model.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonModel {
    /// `embedding` or `contradiction`.
    kind: &'static str,
    model: String,
    /// Where it runs, in the words of `crystalline status`; `None` while it is
    /// not loaded. What a card proved about itself (the difference of its
    /// vectors, its memory) belongs here once the daemon's status carries it.
    device: Option<String>,
}

/// What the graphics cards were asked.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Devices {
    Listed(Vec<ListedDevice>),
    /// They could not be listed, or nobody asked: why.
    Unknown(String),
}

/// The facts of `gpu status` that need no DLL.
#[derive(Debug, Clone)]
struct Facts {
    folder: PathBuf,
    addon: Examination,
    model: ModelFile,
    vc: VcRuntime,
    developer_mode: DeveloperMode,
    telemetry_off: bool,
    marker: Option<Marker>,
    /// Who switched the graphics card off, in the words of the device line.
    off: Option<String>,
    /// The models of the running daemon, `None` when none runs.
    daemon: Option<Vec<DaemonModel>>,
}

/// Everything the commands do to the machine.
trait Machine {
    fn addon_exists_here(&self) -> bool;
    fn say(&self, text: &str);
    /// Asks a question at the terminal; `None` when there is no terminal.
    fn ask(&self, question: &str) -> Option<bool>;
    fn read_zip(&self, path: &Path) -> anyhow::Result<Vec<u8>>;
    async fn fetch_zip(&self) -> anyhow::Result<Vec<u8>>;
    fn check_zip(&self, zip: &[u8]) -> Result<(), AddonError>;
    fn install_zip(&self, zip: &[u8]) -> Result<PathBuf, AddonError>;
    fn remove_addon(&self) -> std::io::Result<bool>;
    fn remove_other_versions(&self) -> std::io::Result<Vec<String>>;
    /// Fetches what is missing of the model's files and checks it.
    async fn fetch_model_file(&self) -> anyhow::Result<()>;
    /// Removes the add-on's model files; `None` in a folder the user provides.
    fn remove_model_files(&self) -> anyhow::Result<Option<bool>>;
    fn forget_bad_ends(&self) -> std::io::Result<bool>;
    async fn stop_daemon(&self) -> Stop;
    fn examine(&self) -> Examination;
    fn model_file(&self) -> anyhow::Result<ModelFile>;
    async fn facts(&self) -> anyhow::Result<Facts>;
    /// Loads the add-on to list the graphics cards. Only `gpu status` may.
    fn list_devices(&self) -> Devices;
}

fn only_here(machine: &impl Machine) -> anyhow::Result<()> {
    if machine.addon_exists_here() {
        return Ok(());
    }
    // An error of its own exit code, so the line goes out here.
    eprintln!("{NOT_HERE}");
    Err(ExitWith(EXIT_NOT_HERE).into())
}

/// Stops the daemon before `what` changes, and says `why`. The caller keeps the answer until
/// its change is done.
async fn stop_before(machine: &impl Machine, what: &str, why: &str) -> anyhow::Result<Stop> {
    let stop = machine.stop_daemon().await;
    if let Stop::Running(pid) = stop {
        let process = pid
            .map(|pid| format!(" (process {pid})"))
            .unwrap_or_default();
        bail!(
            "Crystalline is still running{process}, and {why}. \
             {what} was not changed. Close your AI tools, run crystalline ctl shutdown, and try \
             again"
        );
    }
    if matches!(stop, Stop::Ended(_)) {
        machine.say(&format!("Stopped the running Crystalline, because {why}."));
    }
    Ok(stop)
}

// --- install -------------------------------------------------------------------

async fn install(machine: &impl Machine, from: Option<&Path>, yes: bool) -> anyhow::Result<()> {
    only_here(machine)?;
    let state = machine.examine().state;
    let addon_ready = matches!(state, AddonState::Ready { .. });
    let model = machine.model_file()?;
    if addon_ready && !model.must_be_fetched() {
        machine.say(&format!(
            "The GPU add-on {ADDON_VERSION} is installed and complete. Nothing to download."
        ));
        remove_others(machine);
        machine.say(&render_checks(&machine.facts().await?));
        return Ok(());
    }

    machine.say(&introduction(addon_ready, from, &model));
    if !yes {
        match machine.ask("Install it now? [y/N] ") {
            Some(true) => {}
            Some(false) => {
                machine.say("Nothing was changed.");
                return Err(ExitWith(1).into());
            }
            None => {
                machine.say(
                    "Nothing was changed. To go on without a question, run: \
                     crystalline gpu install --yes",
                );
                return Err(ExitWith(1).into());
            }
        }
    }

    // Everything is fetched and looked at before the daemon stops, so it is
    // away for a moment only and a bad file never stops it.
    let zip = match (addon_ready, from) {
        (true, _) => None,
        (false, Some(path)) => Some(machine.read_zip(path)?),
        (false, None) => {
            machine.say("Downloading the GPU add-on");
            let zip = machine.fetch_zip().await;
            Some(zip.with_context(|| {
                format!("The GPU add-on was not downloaded. {FROM_HINT}. The reason")
            })?)
        }
    };
    if let Some(zip) = &zip {
        machine.check_zip(zip)?;
    }
    // Without a network the add-on itself still installs from a zip, so this
    // reason waits until the end.
    let model_error = if model.must_be_fetched() {
        machine.fetch_model_file().await.err()
    } else {
        None
    };

    let stopped = stop_before(machine, "The add-on", FILES_IN_USE).await?;
    if let Some(zip) = &zip {
        let folder = machine.install_zip(zip)?;
        machine.say(&format!(
            "Installed the GPU add-on {ADDON_VERSION} in {}",
            display_path(&folder)
        ));
    }
    remove_others(machine);
    let was_running = matches!(stopped, Stop::Ended(_));
    drop(stopped);

    let facts = machine.facts().await?;
    machine.say(&render_checks(&facts));
    if let Some(err) = model_error {
        bail!(
            "the model file for the add-on is missing: {err:#}. The model stays on the CPU until \
             it is there. Run crystalline gpu install again when the network works"
        );
    }
    machine.say(&next_start(&facts));
    if was_running {
        machine.say(STARTS_AGAIN);
    }
    Ok(())
}

fn remove_others(machine: &impl Machine) {
    match machine.remove_other_versions() {
        Ok(left) if left.is_empty() => {}
        Ok(left) => machine.say(&format!(
            "Older versions of the add-on are still in use and stay for now: {}",
            left.join(", ")
        )),
        Err(err) => machine.say(&format!(
            "Older versions of the add-on could not be removed: {err}"
        )),
    }
}

fn introduction(addon_ready: bool, from: Option<&Path>, model: &ModelFile) -> String {
    let mut lines = vec![
        "The GPU add-on lets the embedding model run on a dedicated graphics card. It holds \
         ONNX Runtime and its WebGPU plug-in from Microsoft."
            .to_string(),
        "It is optional, needs no account and sends nothing.".to_string(),
    ];
    let mut downloads = Vec::new();
    if !addon_ready {
        match from {
            Some(path) => lines.push(format!(
                "The add-on {ADDON_VERSION} comes from {}",
                display_path(path)
            )),
            None => downloads.push(format!(
                "  the add-on {ADDON_VERSION}, about {ADDON_DOWNLOAD_MB} MB, from the release of \
                 this version on GitHub"
            )),
        }
    }
    if let ModelFile::File {
        model: local,
        base_missing,
        ..
    } = model
        && model.must_be_fetched()
        && let Some(onnx) = &local.onnx
    {
        if *base_missing {
            downloads.push(format!(
                "  the model {}, about {} MB, from Hugging Face",
                local.id, local.download_mb
            ));
        }
        downloads.push(format!(
            "  the file of the model {} for the add-on, about {} MB, from Hugging Face",
            local.id, onnx.download_mb
        ));
    }
    if !downloads.is_empty() {
        lines.push("It downloads:".to_string());
        lines.append(&mut downloads);
    }
    lines.extend(model.note());
    lines.join("\n")
}

/// The checks that need no DLL, as `gpu install` prints them.
fn render_checks(facts: &Facts) -> String {
    let mut lines = vec![
        "Checks:".to_string(),
        format!("  Folder: {}", display_path(&facts.folder)),
        format!("  Visual C++ runtime: {}", vc_line(&facts.vc)),
        format!(
            "  Windows Developer Mode: {}",
            developer_mode_line(facts.developer_mode)
        ),
    ];
    lines.push(format!("  Model file: {}", model_line(&facts.model)));
    lines.join("\n")
}

/// What the next start does with a complete install.
fn next_start(facts: &Facts) -> String {
    if facts.model.note().is_some() {
        "No model of this setup uses the add-on.".to_string()
    } else if let Some(off) = &facts.off {
        format!("The graphics card is {off}, so the next start does not use the add-on.")
    } else if facts.vc.problem().is_some() {
        "The next start uses the add-on when the Visual C++ runtime is installed.".to_string()
    } else if card_allowed(facts) == GpuAllowed::No {
        "The next start uses the add-on, but not the graphics card, because two runs on it ended \
         badly. To try the card again, run: crystalline gpu retry"
            .to_string()
    } else {
        "The next start of Crystalline uses the add-on.".to_string()
    }
}

// --- remove and retry ------------------------------------------------------------

async fn remove(machine: &impl Machine) -> anyhow::Result<()> {
    only_here(machine)?;
    let stopped = stop_before(machine, "The add-on", FILES_IN_USE).await?;
    let addon = machine
        .remove_addon()
        .context("The add-on was not removed")?;
    machine.say(if addon {
        "Removed the GPU add-on."
    } else {
        "The GPU add-on was not installed."
    });
    match machine
        .remove_model_files()
        .context("The model file for the add-on was not removed")?
    {
        Some(true) => machine.say("Removed the model file for the add-on."),
        Some(false) => {}
        None => machine.say(
            "The model folder is your own (CRYSTALLINE_MODELS_DIR), so nothing in it was removed.",
        ),
    }
    machine.say("The models run on the CPU.");
    if matches!(stopped, Stop::Ended(_)) {
        machine.say(STARTS_AGAIN);
    }
    Ok(())
}

async fn retry(machine: &impl Machine) -> anyhow::Result<()> {
    only_here(machine)?;
    // A daemon that uses the card writes its own count again when it stops,
    // so it goes first.
    let stopped = stop_before(
        machine,
        "The count of bad runs",
        "it reads the count of bad runs only when it starts",
    )
    .await?;
    let forgot = machine
        .forget_bad_ends()
        .context("The count of bad runs could not be removed")?;
    machine.say(if forgot {
        "The next start of Crystalline tries the graphics card again."
    } else {
        "No run on the graphics card was noted, so there was nothing to forget."
    });
    if matches!(stopped, Stop::Ended(_)) {
        machine.say(STARTS_AGAIN);
    }
    Ok(())
}

// --- status ----------------------------------------------------------------------

async fn status(machine: &impl Machine, as_json: bool) -> anyhow::Result<()> {
    only_here(machine)?;
    let facts = machine.facts().await?;
    if as_json {
        machine.say(&status_json(&facts, &devices(machine, &facts)).to_string());
        return Ok(());
    }
    // A driver that ends the process while it lists its cards takes only the
    // second part away.
    machine.say(&render_facts(&facts));
    machine.say(&render_devices(&facts, &devices(machine, &facts)));
    Ok(())
}

fn devices(machine: &impl Machine, facts: &Facts) -> Devices {
    if matches!(facts.addon.state, AddonState::Ready { .. }) {
        machine.list_devices()
    } else {
        Devices::Unknown("the add-on is not ready".to_string())
    }
}

/// Whether the earlier runs allow the card at the next start. A note that is
/// open while a daemon runs is that daemon's and no bad end.
fn card_allowed(facts: &Facts) -> GpuAllowed {
    let mut marker = facts.marker.clone();
    if let Some(marker) = &mut marker
        && facts.daemon.is_some()
    {
        marker.open = false;
    }
    addon::on_start(marker, ADDON_VERSION, crystalline_core::VERSION).1
}

/// Which card the rule takes for the embedding model, or why none.
fn choice(facts: &Facts, listed: &[ListedDevice]) -> Result<Card, String> {
    if let Some(off) = &facts.off {
        return Err(off.clone());
    }
    match facts.developer_mode {
        DeveloperMode::Off => {}
        DeveloperMode::On => return Err("Windows Developer Mode is on".to_string()),
        DeveloperMode::Unknown => {
            return Err("could not read whether Windows Developer Mode is on".to_string());
        }
    }
    if card_allowed(facts) == GpuAllowed::No {
        return Err("two runs on the card ended badly, run crystalline gpu retry".to_string());
    }
    match choose_card(listed, EMBEDDING_CARD_MEMORY_MB) {
        CardChoice::Card(card) => Ok(card),
        CardChoice::None(why) => Err(why.to_string()),
    }
}

fn vc_line(vc: &VcRuntime) -> String {
    match (vc.problem(), &vc.version) {
        (Some(problem), _) => format!("{problem} (until then the add-on is not used)"),
        (None, Some(version)) => format!("ok ({version})"),
        (None, None) => "ok".to_string(),
    }
}

fn developer_mode_line(mode: DeveloperMode) -> &'static str {
    match mode {
        DeveloperMode::Off => "off",
        DeveloperMode::On => {
            "on. The graphics card is not used, because the plug-in would end Crystalline. The \
             add-on still runs the model on the CPU."
        }
        DeveloperMode::Unknown => {
            "could not be read. That counts as on: the graphics card is not used, and the add-on \
             still runs the model on the CPU."
        }
    }
}

fn model_line(model: &ModelFile) -> String {
    if let Some(note) = model.note() {
        return note;
    }
    let ModelFile::File {
        check, user_folder, ..
    } = model
    else {
        return String::new();
    };
    let path = display_path(&check.path);
    match check.state {
        OnnxFileState::Good => format!("ok, {path}"),
        OnnxFileState::Missing => {
            format!("missing, run crystalline gpu install to download it: {path}")
        }
        OnnxFileState::WrongContent if *user_folder => format!(
            "wrong content. The folder is your own, so delete the file yourself, then run \
             crystalline gpu install: {path}"
        ),
        OnnxFileState::WrongContent => {
            format!("wrong content, run crystalline gpu install to replace it: {path}")
        }
        // `note` has said it.
        OnnxFileState::OlderModel => String::new(),
    }
}

fn addon_line(state: &AddonState) -> String {
    let install = "run: crystalline gpu install";
    match state {
        AddonState::Absent => format!("not installed. To install it, {install}"),
        AddonState::OtherVersion { found } => format!(
            "not installed for this version of Crystalline (found {}). To install it, {install}",
            found.join(", ")
        ),
        AddonState::Damaged { file, problem } => {
            format!("damaged, {file} {problem}. To repair it, {install}")
        }
        AddonState::Ready { .. } => "installed".to_string(),
    }
}

fn vc_file_text(found: &VcFile) -> String {
    match found {
        VcFile::Missing => "missing".to_string(),
        VcFile::Version(version) => version.to_string(),
        VcFile::Unreadable => "version cannot be read".to_string(),
    }
}

fn earlier_runs_line(facts: &Facts) -> String {
    let bad_ends = facts.marker.as_ref().map_or(0, |marker| marker.bad_ends);
    let open = facts.marker.as_ref().is_some_and(|marker| marker.open);
    let mut line = match (bad_ends, card_allowed(facts)) {
        (0, _) => "none ended badly".to_string(),
        (n, GpuAllowed::Yes) => format!("{n} ended badly"),
        (n, GpuAllowed::No) => format!(
            "{n} ended badly, so the card is not used. To try it again, run: crystalline gpu retry"
        ),
    };
    if open {
        line = match (&facts.daemon, card_allowed(facts)) {
            (Some(_), _) => format!("{line}. A model is on the card now"),
            (None, GpuAllowed::Yes) => {
                format!("{line}, and the last one did not end cleanly")
            }
            (None, GpuAllowed::No) => "the last ones ended badly, so the card is not used. To try \
                 it again, run: crystalline gpu retry"
                .to_string(),
        };
    }
    line
}

/// The first part of `gpu status`: what is known without a DLL.
fn render_facts(facts: &Facts) -> String {
    let mut lines = vec![
        format!(
            "GPU add-on {ADDON_VERSION}: {}",
            addon_line(&facts.addon.state)
        ),
        format!("  Folder: {}", display_path(&facts.folder)),
    ];
    for file in &facts.addon.files {
        lines.push(match &file.problem {
            None => format!("  {}: ok", file.name),
            Some(problem) => format!("  {} {problem}", file.name),
        });
    }
    lines.push(format!("Model file: {}", model_line(&facts.model)));
    lines.push(format!("Visual C++ runtime: {}", vc_line(&facts.vc)));
    for (name, found) in &facts.vc.files {
        lines.push(format!("  {name}: {}", vc_file_text(found)));
    }
    lines.push(format!(
        "Windows Developer Mode: {}",
        developer_mode_line(facts.developer_mode)
    ));
    lines.push(format!(
        "Telemetry of ONNX Runtime: {}",
        if facts.telemetry_off {
            "off for this process"
        } else {
            "not off for this process, so the add-on is not loaded"
        }
    ));
    lines.push(format!(
        "Earlier runs on the graphics card: {}",
        earlier_runs_line(facts)
    ));
    lines.join("\n")
}

/// The second part: the cards, the choice, and the running daemon.
fn render_devices(facts: &Facts, devices: &Devices) -> String {
    let mut lines = Vec::new();
    match devices {
        Devices::Unknown(why) => lines.push(format!("Graphics cards: not listed, {why}")),
        Devices::Listed(listed) => {
            let cards: Vec<_> = listed.iter().filter(|device| device.is_gpu).collect();
            if cards.is_empty() {
                lines.push("Graphics cards: none found".to_string());
            } else {
                lines.push("Graphics cards:".to_string());
            }
            lines.extend(
                cards
                    .into_iter()
                    .map(|card| format!("  {}", card_line(card))),
            );
            lines.push(match choice(facts, listed) {
                Ok(card) => format!(
                    "Card for the embedding model: {}. Crystalline uses it only after it gave \
                     the right results.",
                    card.name
                ),
                Err(why) => format!("Card for the embedding model: none, {why}"),
            });
        }
    }
    match &facts.daemon {
        None => lines.push("Running Crystalline: none".to_string()),
        Some(models) => {
            lines.push("Running Crystalline:".to_string());
            lines.extend(models.iter().map(|model| {
                format!(
                    "  {} model {}: {}",
                    model.kind,
                    model.model,
                    model.device.as_deref().unwrap_or("not loaded")
                )
            }));
        }
    }
    lines.join("\n")
}

fn card_line(card: &ListedDevice) -> String {
    let mut parts = vec![
        match card.dedicated() {
            Some(true) => "dedicated",
            Some(false) => "integrated",
            None => "not said whether dedicated",
        }
        .to_string(),
    ];
    if let Some(mb) = card.video_memory_mb() {
        parts.push(format!("{mb} MB of video memory"));
    }
    if let Some(place) = card.place() {
        parts.push(format!("place {} for high performance", place + 1));
    }
    if let Some(luid) = card.luid() {
        parts.push(format!("adapter {luid}"));
    }
    format!("{} ({}): {}", card.name(), card.vendor, parts.join(", "))
}

/// `gpu status --json`. Other programs read it: a name in here stays, and the
/// help text of the command lists them.
fn status_json(facts: &Facts, devices: &Devices) -> Value {
    let problem = |problem: &Option<FileProblem>| problem.as_ref().map(ToString::to_string);
    let (state, found) = match &facts.addon.state {
        AddonState::Absent => ("not_installed", &[][..]),
        AddonState::OtherVersion { found } => ("other_version", &found[..]),
        AddonState::Damaged { .. } => ("damaged", &[][..]),
        AddonState::Ready { .. } => ("ready", &[][..]),
    };
    let files: Vec<Value> = facts
        .addon
        .files
        .iter()
        .map(|file| {
            json!({
                "name": file.name,
                "state": file_state(&file.problem),
                "problem": problem(&file.problem),
            })
        })
        .collect();
    let (model, model_state, model_path) = match &facts.model {
        ModelFile::Remote => (None, "not_needed", None),
        ModelFile::None { model } => (Some(model.as_str()), "none_for_this_model", None),
        ModelFile::File { model, check, .. } => (
            Some(model.id),
            match check.state {
                OnnxFileState::Good => "ok",
                OnnxFileState::Missing => "missing",
                OnnxFileState::WrongContent => "wrong_content",
                OnnxFileState::OlderModel => "older_model",
            },
            Some(display_path(&check.path)),
        ),
    };
    let vc_files: Vec<Value> = facts
        .vc
        .files
        .iter()
        .map(|(name, found)| {
            let (state, version) = match found {
                VcFile::Missing => ("missing", None),
                VcFile::Unreadable => ("unreadable", None),
                VcFile::Version(version) if *version < VC_RUNTIME_MINIMUM => {
                    ("too_old", Some(version.to_string()))
                }
                VcFile::Version(version) => ("ok", Some(version.to_string())),
            };
            json!({ "name": name, "state": state, "version": version })
        })
        .collect();
    let (listed, not_listed) = match devices {
        Devices::Listed(listed) => (&listed[..], None),
        Devices::Unknown(why) => (&[][..], Some(why)),
    };
    let cards: Vec<Value> = listed
        .iter()
        .filter(|device| device.is_gpu)
        .map(|card| {
            json!({
                "name": card.name(),
                "vendor": card.vendor,
                "provider": card.provider,
                "dedicated": card.dedicated(),
                "video_memory_mb": card.video_memory_mb(),
                "high_performance_place": card.place(),
                "adapter": card.luid().map(|luid| luid.to_string()),
            })
        })
        .collect();
    let chosen = not_listed.is_none().then(|| choice(facts, listed));
    json!({
        "addon": {
            "version": ADDON_VERSION,
            "state": state,
            "found": found,
            "folder": display_path(&facts.folder),
            "files": files,
        },
        "model_file": { "model": model, "state": model_state, "path": model_path },
        "vc_runtime": {
            "usable": facts.vc.problem().is_none(),
            "version": facts.vc.version,
            "needed": VC_RUNTIME_MINIMUM.to_string(),
            "files": vc_files,
            "problem": facts.vc.problem(),
            "installer": VC_RUNTIME_INSTALLER,
        },
        "developer_mode": match facts.developer_mode {
            DeveloperMode::Off => "off",
            DeveloperMode::On => "on",
            DeveloperMode::Unknown => "unreadable",
        },
        "telemetry_off": facts.telemetry_off,
        "switched_off": facts.off,
        "earlier_runs": {
            "bad_ends": facts.marker.as_ref().map_or(0, |marker| marker.bad_ends),
            "open": facts.marker.as_ref().is_some_and(|marker| marker.open),
            "card_allowed": card_allowed(facts) == GpuAllowed::Yes,
        },
        "cards": cards,
        "cards_not_listed": not_listed,
        "choice": {
            "needed_memory_mb": EMBEDDING_CARD_MEMORY_MB,
            "card": chosen.as_ref().and_then(|c| c.as_ref().ok()).map(|card| card.name.clone()),
            "reason": chosen.as_ref().and_then(|c| c.as_ref().err()),
        },
        "daemon": {
            "running": facts.daemon.is_some(),
            "models": facts.daemon.iter().flatten().map(|model| json!({
                "kind": model.kind,
                "model": model.model,
                "device": model.device,
            })).collect::<Vec<_>>(),
        },
    })
}

fn file_state(problem: &Option<FileProblem>) -> &'static str {
    match problem {
        None => "ok",
        Some(FileProblem::Missing) => "missing",
        Some(FileProblem::WrongSize) => "wrong_size",
        Some(FileProblem::WrongDigest) => "wrong_content",
        Some(FileProblem::Foreign) => "foreign",
        Some(FileProblem::Unreadable(_)) => "unreadable",
    }
}

/// The models in the status answer of a daemon.
fn daemon_models(status: &Value) -> Vec<DaemonModel> {
    [
        ("embedding", &status["embeddings"], "active_model"),
        ("contradiction", &status["contradictions"], "model"),
    ]
    .into_iter()
    .filter_map(|(kind, part, key)| {
        Some(DaemonModel {
            kind,
            model: part[key].as_str()?.to_string(),
            device: part["device"].as_str().map(str::to_string),
        })
    })
    .collect()
}

// --- the real machine --------------------------------------------------------------

/// This machine with the configuration of this run.
struct Here {
    state_dir: PathBuf,
    cache_dir: PathBuf,
    models_dir: PathBuf,
    user_folder: bool,
    embeddings: EmbeddingsConfig,
}

impl Here {
    fn new(config: Option<&Path>) -> anyhow::Result<Self> {
        let cfg = crate::cmd::load(config)?.effective;
        crystalline_index::device::set_acceleration_setting(cfg.acceleration_off());
        Ok(Self {
            state_dir: std::path::absolute(config::state_dir()?)?,
            cache_dir: config::cache_dir()?,
            models_dir: config::models_dir()?,
            user_folder: config::models_dir_is_user_provided(),
            embeddings: crate::cmd::embeddings_config(&cfg),
        })
    }

    /// The local embedding model of this setup, or what there is instead.
    fn local_model(&self) -> Result<&'static LocalModel, ModelFile> {
        if self.embeddings.provider.trim() != "local" {
            return Err(ModelFile::Remote);
        }
        let model = crystalline_index::configured_model_id(Some(&self.embeddings));
        match crystalline_index::local_model(&model) {
            Some(known) if known.onnx.is_some() => Ok(known),
            _ => Err(ModelFile::None { model }),
        }
    }
}

/// Reads a zip a person named, and no more of it than an add-on can have.
fn read_zip_file(path: &Path, limit: u64) -> anyhow::Result<Vec<u8>> {
    let shown = display_path(path);
    let read = || -> std::io::Result<Option<Vec<u8>>> {
        // Asked first: opening a pipe would wait for its other end.
        if !std::fs::metadata(path)?.is_file() {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    };
    match read().with_context(|| format!("{shown} could not be read"))? {
        None => bail!("{shown} is not a file. Name the zip of the add-on"),
        Some(bytes) if bytes.len() as u64 > limit => {
            bail!("{shown} is larger than the add-on, so it is not its zip")
        }
        Some(bytes) => Ok(bytes),
    }
}

impl Machine for Here {
    fn addon_exists_here(&self) -> bool {
        ADDON_EXISTS_HERE
    }

    fn say(&self, text: &str) {
        println!("{text}");
    }

    fn ask(&self, question: &str) -> Option<bool> {
        use std::io::IsTerminal;
        let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
        terminal.then(|| crate::update::ask_at_terminal(question))
    }

    fn read_zip(&self, path: &Path) -> anyhow::Result<Vec<u8>> {
        read_zip_file(path, addon::max_zip_bytes())
    }

    async fn fetch_zip(&self) -> anyhow::Result<Vec<u8>> {
        use crystalline_service::update::{ReleaseSource, fetch_addon, release_by_tag};
        let release = release_by_tag(&format!("v{}", crystalline_core::VERSION)).await?;
        let verified = fetch_addon(&ReleaseSource::here(), &release, &self.cache_dir).await?;
        // The install takes the checked bytes, so the file is of no more use.
        let _ = std::fs::remove_file(&verified.path);
        Ok(verified.bytes)
    }

    fn check_zip(&self, zip: &[u8]) -> Result<(), AddonError> {
        addon::check_zip(zip)
    }

    fn install_zip(&self, zip: &[u8]) -> Result<PathBuf, AddonError> {
        addon::install_from_zip(zip, &self.state_dir)
    }

    fn remove_addon(&self) -> std::io::Result<bool> {
        addon::remove(&self.state_dir)
    }

    fn remove_other_versions(&self) -> std::io::Result<Vec<String>> {
        addon::remove_other_versions(&self.state_dir)
    }

    async fn fetch_model_file(&self) -> anyhow::Result<()> {
        let Ok(model) = self.local_model() else {
            return Ok(());
        };
        crystalline_index::download_local_model(&self.embeddings).await?;
        let check = || crystalline_index::check_onnx_file(&self.models_dir, model);
        if check().is_some_and(|found| found.state == OnnxFileState::WrongContent) {
            if self.user_folder {
                bail!("the model file in your own model folder has the wrong content, delete it");
            }
            crystalline_index::remove_onnx_file(&self.models_dir, model)?;
        }
        crystalline_index::download_onnx_file(&self.models_dir, model).await?;
        match check().map(|found| found.state) {
            Some(OnnxFileState::Good | OnnxFileState::OlderModel) | None => Ok(()),
            Some(OnnxFileState::Missing) => bail!("the download did not arrive in the model cache"),
            Some(OnnxFileState::WrongContent) => {
                if !self.user_folder {
                    let _ = crystalline_index::remove_onnx_file(&self.models_dir, model);
                }
                bail!("the downloaded file has the wrong content")
            }
        }
    }

    fn remove_model_files(&self) -> anyhow::Result<Option<bool>> {
        if self.user_folder {
            return Ok(None);
        }
        // Of every model, so a change of the model leaves nothing behind.
        let mut removed = false;
        for model in &crystalline_index::embed::LOCAL_MODELS {
            removed |= crystalline_index::remove_onnx_file(&self.models_dir, model)?;
        }
        Ok(Some(removed))
    }

    fn forget_bad_ends(&self) -> std::io::Result<bool> {
        addon::retry(&self.state_dir)
    }

    async fn stop_daemon(&self) -> Stop {
        match crystalline_service::instance::stop_daemon().await {
            DaemonStop::None => Stop::None,
            DaemonStop::Stopped(stopped) => Stop::Ended(Some(stopped)),
            DaemonStop::StillRunning { pid } => Stop::Running(pid),
        }
    }

    fn examine(&self) -> Examination {
        addon::examine(&self.state_dir)
    }

    fn model_file(&self) -> anyhow::Result<ModelFile> {
        let model = match self.local_model() {
            Ok(model) => model,
            Err(instead) => return Ok(instead),
        };
        let check = crystalline_index::check_onnx_file(&self.models_dir, model)
            .context("the model has no file for the add-on")?;
        let base_missing = !matches!(
            crystalline_index::choose_snapshot(&self.models_dir, model),
            SnapshotChoice::Pinned { .. }
        );
        Ok(ModelFile::File {
            model,
            check,
            base_missing,
            user_folder: self.user_folder,
        })
    }

    async fn facts(&self) -> anyhow::Result<Facts> {
        let ask = json!({ "v": 1, "cmd": "status" });
        let daemon = match crystalline_service::client::ctl_if_running_passive(ask).await {
            Ok(answer) => answer.map(|answer| daemon_models(&answer)),
            // It is there and does not answer.
            Err(_) => Some(Vec::new()),
        };
        Ok(Facts {
            folder: addon::addon_dir(&self.state_dir),
            addon: self.examine(),
            model: self.model_file()?,
            vc: addon_facts::vc_runtime(),
            developer_mode: addon_facts::developer_mode(),
            telemetry_off: addon_facts::telemetry_is_off(),
            marker: addon::read_marker(&self.state_dir),
            off: crystalline_index::device::acceleration_off()
                .map(|by| crystalline_index::CpuReason::Off(by).to_string()),
            daemon,
        })
    }

    fn list_devices(&self) -> Devices {
        match addon_facts::list_devices() {
            Ok(listed) => Devices::Listed(listed),
            Err(crystalline_index::CpuReason::NoAddon) => {
                Devices::Unknown("the add-on is not installed".to_string())
            }
            Err(crystalline_index::CpuReason::Fallback(why)) => Devices::Unknown(why),
            Err(why) => Devices::Unknown(why.to_string()),
        }
    }
}

/// `crystalline gpu <command>`.
pub(crate) async fn run(command: crate::GpuCommand, json: bool) -> anyhow::Result<()> {
    use crate::GpuCommand::{Install, Remove, Retry, Status};
    // Before the configuration: this answer needs none.
    if !ADDON_EXISTS_HERE {
        eprintln!("{NOT_HERE}");
        return Err(ExitWith(EXIT_NOT_HERE).into());
    }
    if json && !matches!(command, Status { .. }) {
        bail!("only crystalline gpu status has a JSON output");
    }
    match command {
        Install { from, yes, config } => {
            install(&Here::new(config.as_deref())?, from.as_deref(), yes).await
        }
        Remove { config } => remove(&Here::new(config.as_deref())?).await,
        Status { config } => status(&Here::new(config.as_deref())?, json).await,
        Retry { config } => retry(&Here::new(config.as_deref())?).await,
    }
}

#[cfg(test)]
mod tests;
