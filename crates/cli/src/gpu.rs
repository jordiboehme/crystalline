//! `crystalline gpu install | remove | status | retry`: the optional GPU
//! add-on for Windows x64.
//!
//! Each command is a plain course of steps over a [`Machine`], so all of them
//! are tested on every system. [`Here`] is the real one. Nothing in this file
//! loads a DLL but the hidden `gpu list-cards`, a process of its own that
//! `gpu status` starts: a driver that ends it takes no answer away.
//!
//! Windows does not replace or delete a DLL that a program has loaded. So
//! whatever changes the add-on's folder stops the daemon first and waits until
//! its process is gone, and changes nothing when it does not end.
//!
//! What a complete add-on is used for depends on the build ([`BuildUse`]), and
//! every text about it asks for that.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use crystalline_core::addon::{
    self, ADDON_VERSION, AddonError, AddonState, Examination, FileProblem, GpuAllowed, Marker,
};
use crystalline_core::config::{self, EmbeddingsConfig};
use crystalline_core::update::display_path;
use crystalline_index::addon_facts::{
    self, ADDON_EXISTS_HERE, BuildUse, EMBEDDING_CARD_MEMORY_MB, Known, Measured, VcRuntime,
};
use crystalline_index::device::{CpuReason, DeveloperModeWhy, OffBy};
use crystalline_index::onnx::card::{Card, CardChoice, ListedDevice, choose_card};
use crystalline_index::onnx::guard::{
    DeveloperMode, VC_RUNTIME_INSTALLER, VC_RUNTIME_MINIMUM, VcFile,
};
use crystalline_index::{LocalModel, OnnxFileCheck, OnnxFileState, SnapshotChoice};
use crystalline_service::instance::{DaemonStop, SessionsHeld};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ExitWith;

pub(crate) mod doctor;

/// The exit code on a system without an add-on.
const EXIT_NOT_HERE: u8 = 2;

const NOT_HERE: &str =
    "The GPU add-on exists only for Windows on x64 processors. Nothing was changed.";

/// The approximate size of the add-on's zip, in megabytes.
const ADDON_DOWNLOAD_MB: u64 = 21;

const FROM_HINT: &str =
    "If you have the zip of the add-on, install it with: crystalline gpu install --from <zip>";

const NOTHING_NOTED: &str = "No bad run on the graphics card is noted. Nothing was changed.";

const FILES_IN_USE: &str = "Windows does not change files that are in use";

const TAKES_LONGER: &str = "Waiting for the running Crystalline to end. It finishes a share that \
     runs first, so this can take over a minute.";

/// How long the daemon may take to say its status.
const STATUS_WAIT: Duration = Duration::from_secs(5);

/// How long the process that lists the graphics cards may take.
const LIST_WAIT: Duration = Duration::from_secs(30);

const NO_CARD_YET: &str = "this version of Crystalline does not use the graphics card yet";

const NOT_USED_YET: &str = "This version of Crystalline does not use the add-on yet. The models \
     run on the CPU as before.";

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
    /// Whether `gpu install` must bring something.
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

    /// The words for a file that cannot be read now. It may be a good one, so
    /// nothing replaces it.
    fn unreadable(&self) -> Option<String> {
        match self {
            ModelFile::File { check, .. } if check.state == OnnxFileState::Unreadable => {
                addon_facts::model_file_problem(check.state, false).map(|why| why.words())
            }
            _ => None,
        }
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
    /// None ran. Connected sessions start none while the value lives.
    None(#[allow(dead_code)] Option<SessionsHeld>),
    /// It ended. Connected sessions wait while the value lives.
    Ended(#[allow(dead_code)] Option<SessionsHeld>),
    /// It is still there.
    Running(Option<u32>),
}

/// What a running daemon says about one model.
#[derive(Debug, Clone, PartialEq)]
struct DaemonModel {
    /// `embedding` or `contradiction`.
    kind: &'static str,
    model: String,
    /// Where it runs, in the words of `crystalline status`; `None` while it is
    /// not loaded.
    device: Option<String>,
    /// What its check on the graphics card measured, while it is there.
    measured: Option<Measured>,
}

/// The running daemon, as far as it answers.
#[derive(Debug, Clone, PartialEq)]
enum Daemon {
    /// None runs.
    None,
    /// It runs and does not say its status.
    Silent,
    Answers(Vec<DaemonModel>),
}

/// What the graphics cards were asked. It is also the answer of the process
/// that lists them, one line of JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    /// Who switched the graphics card off.
    off: Option<OffBy>,
    daemon: Daemon,
    /// What this build does with the add-on.
    can: BuildUse,
}

/// Everything the commands do to the machine.
trait Machine {
    fn addon_exists_here(&self) -> bool;
    fn build_use(&self) -> BuildUse;
    fn say(&self, text: &str);
    /// Asks a question at the terminal; `None` when there is no terminal.
    fn ask(&self, question: &str) -> Option<bool>;
    fn read_zip(&self, path: &Path) -> anyhow::Result<Vec<u8>>;
    async fn fetch_zip(&self) -> anyhow::Result<Vec<u8>>;
    fn check_zip(&self, zip: &[u8]) -> Result<(), AddonError>;
    fn install_zip(&self, zip: &[u8]) -> Result<PathBuf, AddonError>;
    /// Notes a zip that holds the very files that are installed.
    fn note_same_files(&self, zip: &[u8]) -> bool;
    fn remove_addon(&self) -> std::io::Result<bool>;
    fn remove_other_versions(&self) -> std::io::Result<Vec<String>>;
    /// Fetches what is missing of the model's files and checks it.
    async fn fetch_model_file(&self) -> anyhow::Result<()>;
    /// Whether the model cache holds files that only the add-on needs; never
    /// in a folder the user provides.
    fn has_model_files(&self) -> anyhow::Result<bool>;
    /// Removes the add-on's model files; `None` in a folder the user provides.
    fn remove_model_files(&self) -> anyhow::Result<Option<bool>>;
    /// The note about the earlier runs, as it is on disk.
    fn marker(&self) -> Option<Marker>;
    fn forget_bad_ends(&self) -> std::io::Result<bool>;
    async fn stop_daemon(&self) -> Stop;
    fn examine(&self) -> Examination;
    fn model_file(&self) -> anyhow::Result<ModelFile>;
    /// Asks the running daemon for its status, for a few seconds at most.
    async fn daemon(&self) -> Daemon;
    async fn facts(&self) -> anyhow::Result<Facts> {
        self.facts_beside(self.daemon().await)
    }
    /// [`facts`](Self::facts) with what the daemon said already.
    fn facts_beside(&self, daemon: Daemon) -> anyhow::Result<Facts>;
    /// Lists the graphics cards in a process of its own. Only `gpu status`
    /// may, because that process loads the add-on.
    async fn list_devices(&self) -> Devices;
}

fn only_here(machine: &impl Machine) -> anyhow::Result<()> {
    if machine.addon_exists_here() {
        return Ok(());
    }
    // An error of its own exit code, so the line goes out here.
    eprintln!("{NOT_HERE}");
    Err(ExitWith(EXIT_NOT_HERE).into())
}

/// Stops the daemon before `what` changes, and says `why`. The caller keeps
/// the answer until its change is done.
async fn stop_before(machine: &impl Machine, what: &str, why: &str) -> anyhow::Result<Stop> {
    let stop = machine.stop_daemon().await;
    if let Stop::Running(pid) = stop {
        let process = pid
            .map(|pid| format!(" (process {pid})"))
            .unwrap_or_default();
        bail!(
            "Crystalline is still running{process}, and {why}. {what} was not changed. It may \
             still finish a share, so try again in a few minutes. If it stays, close your AI \
             tools, run crystalline ctl shutdown, and try again"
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
    let can = machine.build_use();
    let state = machine.examine().state;
    let addon_ready = matches!(state, AddonState::Ready { .. });
    let model = machine.model_file()?;
    if addon_ready && let Some(path) = from {
        // Noted, so the next update knows this zip. One that cannot be read
        // is no loss here.
        if let Ok(zip) = machine.read_zip(path) {
            machine.note_same_files(&zip);
        }
        machine.say(&format!(
            "The add-on is complete, so {} was not used.",
            display_path(path)
        ));
    }
    if addon_ready && let Some(why) = model.unreadable() {
        bail!("{why}. Nothing was changed");
    }
    if addon_ready && !model.must_be_fetched() {
        machine.say(&format!(
            "The GPU add-on {ADDON_VERSION} is installed and complete. Nothing to download."
        ));
        remove_others(machine);
        machine.say(&render_checks(&machine.facts().await?));
        return Ok(());
    }

    machine.say(&introduction(can, addon_ready, from, &model));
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

    let facts = machine.facts().await?;
    machine.say(&render_checks(&facts));
    if let Some(err) = model_error {
        bail!(
            "the model file for the add-on is not ready: {err:#}. Run crystalline gpu install \
             again"
        );
    }
    machine.say(&next_start(&facts));
    if matches!(stopped, Stop::Ended(_)) {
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

/// What the add-on is for, as far as this build goes.
fn purpose(can: BuildUse) -> &'static str {
    match (can.card, can.onnx_cpu) {
        (true, true) => {
            "The GPU add-on lets the embedding model run on a dedicated graphics card. Without a \
             fitting card it runs the model on the CPU."
        }
        (true, false) => {
            "The GPU add-on lets the embedding model run on a dedicated graphics card."
        }
        (false, true) => {
            "The GPU add-on runs the embedding model on the CPU with ONNX Runtime. This version \
             of Crystalline does not use the graphics card yet."
        }
        (false, false) => {
            "The GPU add-on is there to run the embedding model on a dedicated graphics card. \
             This version of Crystalline does not use it yet. The models run on the CPU as \
             before."
        }
    }
}

fn introduction(
    can: BuildUse,
    addon_ready: bool,
    from: Option<&Path>,
    model: &ModelFile,
) -> String {
    let mut lines = vec![
        purpose(can).to_string(),
        "It holds ONNX Runtime and its WebGPU plug-in from Microsoft. It is optional, needs no \
         account and sends nothing."
            .to_string(),
    ];
    let mut downloads = Vec::new();
    let mut model_mb = 0;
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
        model_mb = onnx.download_mb;
        if *base_missing {
            model_mb += local.download_mb;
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
    if model_mb > 0 {
        lines.push(format!(
            "The model files take about {} MB on the disk, because the model cache keeps two \
             copies of each file on Windows.",
            2 * model_mb
        ));
    }
    lines.extend(model.note());
    lines.push("A running Crystalline is stopped for a moment.".to_string());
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
    let BuildUse { card, onnx_cpu } = facts.can;
    if facts.model.note().is_some() {
        return "No model of this setup uses the add-on.".to_string();
    }
    if !card && !onnx_cpu {
        return NOT_USED_YET.to_string();
    }
    if let Some(off) = facts.off {
        let off = CpuReason::Off(off);
        return format!("The graphics card is {off}, so the next start does not use the add-on.");
    }
    if facts.vc.problem().is_some() {
        return "The next start uses the add-on when the Visual C++ runtime is installed."
            .to_string();
    }
    if let Some(why) = facts.model.unreadable() {
        return format!("The next start of Crystalline does not use the add-on: {why}.");
    }
    match (card_closed(facts), onnx_cpu) {
        (None, _) => "The next start of Crystalline uses the add-on.".to_string(),
        (Some(why), true) => format!(
            "The next start of Crystalline uses the add-on on the CPU and not the graphics card: \
             {why}."
        ),
        (Some(why), false) => {
            format!("The next start of Crystalline does not use the add-on: {why}.")
        }
    }
}

// --- remove and retry ------------------------------------------------------------

async fn remove(machine: &impl Machine) -> anyhow::Result<()> {
    only_here(machine)?;
    if matches!(machine.examine().state, AddonState::Absent) && !machine.has_model_files()? {
        // What a run that died left behind, and nothing a program has loaded.
        remove_others(machine);
        machine.say("The GPU add-on is not installed. Nothing was changed.");
        return Ok(());
    }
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
    if earlier_runs(machine.marker(), &machine.daemon().await).0 == 0 {
        machine.say(NOTHING_NOTED);
        return Ok(());
    }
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
    machine.say(match (forgot, machine.build_use().card) {
        (true, true) => "The next start of Crystalline tries the graphics card again.",
        (true, false) => {
            "The bad runs are forgotten. This version of Crystalline does not use the graphics \
             card yet."
        }
        // Another run of this command was faster.
        (false, _) => NOTHING_NOTED,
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
    let devices = if matches!(facts.addon.state, AddonState::Ready { .. }) {
        machine.list_devices().await
    } else {
        Devices::Unknown("the add-on is not ready".to_string())
    };
    if as_json {
        machine.say(&status_json(&facts, &devices).to_string());
    } else {
        machine.say(&render_facts(&facts));
        machine.say(&render_devices(&facts, &devices));
    }
    Ok(())
}

/// What the next start would make of the note: how many runs ended badly, the
/// last one among them, and whether the card may be used. A note that is open
/// while a daemon runs is that daemon's and no bad end.
fn earlier_runs(mut marker: Option<Marker>, daemon: &Daemon) -> (u32, GpuAllowed) {
    if let Some(marker) = &mut marker
        && *daemon != Daemon::None
    {
        marker.open = false;
    }
    let (marker, allowed) = addon::on_start(marker, ADDON_VERSION, crystalline_core::VERSION);
    (marker.bad_ends, allowed)
}

/// Every reason against the graphics card that is known without a DLL.
fn problems(facts: &Facts) -> Vec<CpuReason> {
    addon_facts::problems(&Known {
        off: facts.off,
        folder: &facts.folder,
        addon: &facts.addon.state,
        vc: &facts.vc,
        telemetry_off: facts.telemetry_off,
        bad_ends: earlier_runs(facts.marker.clone(), &facts.daemon).1 == GpuAllowed::No,
        developer_mode: facts.developer_mode,
    })
}

/// Why no graphics card is used, whatever cards there are; `None` when the
/// cards decide.
fn card_closed(facts: &Facts) -> Option<String> {
    if !facts.can.card {
        return Some(NO_CARD_YET.to_string());
    }
    problems(facts).first().map(CpuReason::words)
}

/// Which card the rule takes for the embedding model, or why none. The order
/// is that of a load, which looks at the model's file last.
fn choice(facts: &Facts, listed: &[ListedDevice]) -> Result<Card, String> {
    let (file, own_folder) = match &facts.model {
        ModelFile::Remote => return Err("the embeddings come from a service".to_string()),
        ModelFile::None { .. } => return Err("this model has no file for the add-on".to_string()),
        ModelFile::File {
            check, user_folder, ..
        } => (check.state, *user_folder),
    };
    if let Some(why) = card_closed(facts) {
        return Err(why);
    }
    let card = match choose_card(listed, EMBEDDING_CARD_MEMORY_MB) {
        CardChoice::Card(card) => card,
        CardChoice::None(why) => return Err(CpuReason::NoCard(why.to_string()).words()),
    };
    match addon_facts::model_file_problem(file, own_folder) {
        Some(why) => Err(why.words()),
        None => Ok(card),
    }
}

fn vc_line(vc: &VcRuntime) -> String {
    match (vc.problem(), &vc.version) {
        (Some(problem), _) => format!("{problem} (until then the add-on is not used)"),
        (None, Some(version)) => format!("ok ({version})"),
        (None, None) => "ok".to_string(),
    }
}

fn developer_mode_line(mode: DeveloperMode) -> String {
    let (start, why) = match mode {
        DeveloperMode::Off => return "off".to_string(),
        DeveloperMode::On => (
            "on. The plug-in for the card would end Crystalline with it, so",
            DeveloperModeWhy::On,
        ),
        DeveloperMode::Unknown => ("could not be read,", DeveloperModeWhy::Unknown),
    };
    let advice = CpuReason::DeveloperMode(why).advice().unwrap_or_default();
    format!("{start} {advice}")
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
        OnnxFileState::WrongContent => format!(
            "wrong content, {}: {path}",
            addon_facts::wrong_content_advice(*user_folder)
        ),
        OnnxFileState::Unreadable => {
            format!(
                "cannot be read now, maybe another program uses it, restart Crystalline to try \
                 again: {path}"
            )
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
        AddonState::Damaged {
            file,
            problem: problem @ FileProblem::Unreadable(_),
        } => format!(
            "{file} {problem}. Maybe another program uses it, restart Crystalline to try again"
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
    let mut line = match earlier_runs(facts.marker.clone(), &facts.daemon) {
        (0, _) => "none ended badly".to_string(),
        (n, GpuAllowed::Yes) => format!("{n} ended badly"),
        (n, GpuAllowed::No) => format!(
            "{n} ended badly, so the card is not used. To try it again, run: crystalline gpu retry"
        ),
    };
    if facts.daemon != Daemon::None && facts.marker.as_ref().is_some_and(|marker| marker.open) {
        line.push_str(". A model is on the card now");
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
        Daemon::None => lines.push("Running Crystalline: none".to_string()),
        Daemon::Silent => {
            lines.push("Running Crystalline: running, but it does not answer".to_string());
        }
        Daemon::Answers(models) if models.is_empty() => {
            lines.push("Running Crystalline: running, it names no model".to_string());
        }
        Daemon::Answers(models) => {
            lines.push("Running Crystalline:".to_string());
            for model in models {
                lines.push(format!(
                    "  {} model {}: {}",
                    model.kind,
                    model.model,
                    model.device.as_deref().unwrap_or("not loaded")
                ));
                lines.extend(model.measured.as_ref().map(measured_line));
            }
        }
    }
    lines.join("\n")
}

/// What the check of a model on the card measured, in one line.
fn measured_line(measured: &Measured) -> String {
    let memory = match measured.rise_mb() {
        Some(mb) => format!(
            "The card's memory use changed by {mb:+} MB when the first model was loaded on it"
        ),
        None => "How the card's memory use changed is not known".to_string(),
    };
    let proven = if measured.proven {
        ""
    } else {
        ", which does not prove that it is this card"
    };
    format!(
        "    Its results on the card differ from the expected ones by {} at most. {memory}{proven}.",
        plain_number(measured.largest_difference)
    )
}

/// A small number without an exponent, with two digits that count.
fn plain_number(number: f32) -> String {
    if number == 0.0 || !number.is_finite() {
        return number.to_string();
    }
    let zeros = (-number.abs().log10().floor()).max(0.0) as usize;
    format!("{number:.*}", zeros + 1)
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
                OnnxFileState::Unreadable => "unreadable",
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
    let (bad_ends, card_allowed) = earlier_runs(facts.marker.clone(), &facts.daemon);
    let models = match &facts.daemon {
        Daemon::Answers(models) => &models[..],
        Daemon::None | Daemon::Silent => &[],
    };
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
        "switched_off": facts.off.map(|by| CpuReason::Off(by).to_string()),
        "earlier_runs": {
            "bad_ends": bad_ends,
            "open": facts.marker.as_ref().is_some_and(|marker| marker.open),
            "card_allowed": card_allowed == GpuAllowed::Yes,
        },
        "cards": cards,
        "cards_not_listed": not_listed,
        "choice": {
            "needed_memory_mb": EMBEDDING_CARD_MEMORY_MB,
            "card": chosen.as_ref().and_then(|c| c.as_ref().ok()).map(|card| card.name.clone()),
            "reason": chosen.as_ref().and_then(|c| c.as_ref().err()),
        },
        "daemon": {
            "running": facts.daemon != Daemon::None,
            "answers": matches!(facts.daemon, Daemon::Answers(_)),
            "models": models.iter().map(|model| json!({
                "kind": model.kind,
                "model": model.model,
                "device": model.device,
                "card_check": model.measured,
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
            // An older daemon has none, a newer one may say it another way.
            measured: Measured::deserialize(&part["card_check"]).ok(),
        })
    })
    .collect()
}

// --- the real machine --------------------------------------------------------------

/// This machine with the configuration of this run.
struct Here {
    /// The config file somebody named, for the process that lists the cards.
    config: Option<PathBuf>,
    state_dir: PathBuf,
    cache_dir: PathBuf,
    models_dir: PathBuf,
    user_folder: bool,
    embeddings: EmbeddingsConfig,
}

impl Here {
    /// With the settings of the config file and the environment. Enough for a
    /// command that no setting changes.
    fn new(config: Option<&Path>) -> anyhow::Result<Self> {
        Self::with(config, &crate::cmd::load(config)?.effective)
    }

    /// With the settings the running Crystalline has: on Postgres they are in
    /// the database, and doctor reads them the same way.
    async fn with_all_settings(config: Option<&Path>) -> anyhow::Result<Self> {
        let loaded = crystalline_service::config_for_report(config).await?;
        Self::with(config, &loaded.effective)
    }

    fn with(config: Option<&Path>, cfg: &config::GlobalConfig) -> anyhow::Result<Self> {
        crystalline_index::device::set_acceleration_setting(cfg.acceleration_off());
        Ok(Self {
            config: config.map(Path::to_path_buf),
            state_dir: std::path::absolute(config::state_dir()?)?,
            cache_dir: config::cache_dir()?,
            models_dir: config::models_dir()?,
            user_folder: config::models_dir_is_user_provided(),
            embeddings: crate::cmd::embeddings_config(cfg),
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

    fn build_use(&self) -> BuildUse {
        addon_facts::build_use()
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

    fn note_same_files(&self, zip: &[u8]) -> bool {
        addon::note_same_files(zip, &self.state_dir)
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
        // For the whole time, and before the first download.
        let lock = match self.user_folder {
            true => None,
            false => Some(crystalline_index::lock_onnx_files(&self.models_dir)?),
        };
        crystalline_index::download_local_model(&self.embeddings).await?;
        if let Some(lock) = &lock {
            crystalline_index::settle_new_files(lock, &self.models_dir, model)?;
        }
        let check = || crystalline_index::check_onnx_file(&self.models_dir, model);
        // Looked at only now: with the model's own files there, the index may
        // turn out to use an older version, which has no such file.
        match file_step(check().map(|found| found.state), self.user_folder) {
            FileStep::Nothing => return Ok(()),
            FileStep::Refuse => {
                bail!("the model file in your own model folder has the wrong content, delete it")
            }
            FileStep::Wait => bail!(
                "it cannot be read now, maybe another program uses it, so it was not replaced"
            ),
            // The bad one goes after the new one was checked.
            FileStep::Replace => {
                if let Some(lock) = &lock {
                    crystalline_index::replace_onnx_file(lock, &self.models_dir, model).await?;
                }
                return Ok(());
            }
            FileStep::Download => {}
        }
        crystalline_index::download_onnx_file(&self.models_dir, model).await?;
        match check().map(|found| found.state) {
            Some(OnnxFileState::Good | OnnxFileState::OlderModel) | None => Ok(()),
            Some(OnnxFileState::Missing) => bail!("the download did not arrive in the model cache"),
            Some(OnnxFileState::Unreadable) => bail!("the downloaded file cannot be read now"),
            Some(OnnxFileState::WrongContent) => {
                if !self.user_folder {
                    let _ = crystalline_index::remove_onnx_file(&self.models_dir, model);
                }
                bail!("the downloaded file has the wrong content")
            }
        }
    }

    fn has_model_files(&self) -> anyhow::Result<bool> {
        if self.user_folder {
            return Ok(false);
        }
        for model in &crystalline_index::embed::LOCAL_MODELS {
            if !crystalline_index::onnx_files_in_cache(&self.models_dir, model)?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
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

    fn marker(&self) -> Option<Marker> {
        addon::read_marker(&self.state_dir)
    }

    fn forget_bad_ends(&self) -> std::io::Result<bool> {
        addon::retry(&self.state_dir)
    }

    async fn stop_daemon(&self) -> Stop {
        match crystalline_service::instance::stop_daemon(|| self.say(TAKES_LONGER)).await {
            DaemonStop::None(held) => Stop::None(Some(held)),
            DaemonStop::Stopped(held) => Stop::Ended(Some(held)),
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

    async fn daemon(&self) -> Daemon {
        let ask = json!({ "v": 1, "cmd": "status" });
        daemon_answer(
            crystalline_service::client::ctl_if_running_passive(ask),
            STATUS_WAIT,
        )
        .await
    }

    fn facts_beside(&self, daemon: Daemon) -> anyhow::Result<Facts> {
        Ok(Facts {
            folder: addon::addon_dir(&self.state_dir),
            addon: self.examine(),
            model: self.model_file()?,
            vc: addon_facts::vc_runtime(),
            developer_mode: addon_facts::developer_mode(),
            telemetry_off: addon_facts::telemetry_is_off(),
            marker: self.marker(),
            off: crystalline_index::device::acceleration_off(),
            daemon,
            can: self.build_use(),
        })
    }

    async fn list_devices(&self) -> Devices {
        let program = match std::env::current_exe() {
            Ok(program) => program,
            Err(err) => return Devices::Unknown(format!("{NOT_STARTED}: {err}")),
        };
        let mut command = tokio::process::Command::new(program);
        command.args(["gpu", "list-cards"]);
        if let Some(config) = &self.config {
            command.arg("--config").arg(config);
        }
        ask_lister(command, LIST_WAIT).await
    }
}

/// What a daemon says about itself, waiting `wait` at most.
async fn daemon_answer(
    ask: impl Future<Output = anyhow::Result<Option<Value>>>,
    wait: Duration,
) -> Daemon {
    match tokio::time::timeout(wait, ask).await {
        Ok(Ok(None)) => Daemon::None,
        Ok(Ok(Some(answer))) => Daemon::Answers(daemon_models(&answer)),
        Ok(Err(_)) | Err(_) => Daemon::Silent,
    }
}

/// What to do about the add-on's model file in a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileStep {
    Nothing,
    Download,
    /// Download a new one, then remove the bad one.
    Replace,
    /// It cannot be read now, and it may be a good one.
    Wait,
    /// A bad one in a folder the user provides.
    Refuse,
}

fn file_step(state: Option<OnnxFileState>, user_folder: bool) -> FileStep {
    match state {
        None | Some(OnnxFileState::Good | OnnxFileState::OlderModel) => FileStep::Nothing,
        Some(OnnxFileState::Missing) => FileStep::Download,
        Some(OnnxFileState::Unreadable) => FileStep::Wait,
        Some(OnnxFileState::WrongContent) if user_folder => FileStep::Refuse,
        Some(OnnxFileState::WrongContent) => FileStep::Replace,
    }
}

const NOT_STARTED: &str = "the process that lists them could not start";

/// Runs `command`, which prints its [`Devices`] in one line, and takes the
/// first answer. Whatever happens to the process ends as a reason here.
async fn ask_lister(mut command: tokio::process::Command, wait: Duration) -> Devices {
    use std::process::Stdio;
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // A driver may write here, and none of it is for a person.
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => return Devices::Unknown(format!("{NOT_STARTED}: {err}")),
    };
    // With an answer or at the timeout the child is dropped, which ends the
    // process: a driver can hang while it exits.
    match tokio::time::timeout(wait, first_answer(&mut child)).await {
        Ok(Ok(devices)) => devices,
        Ok(Err(err)) => Devices::Unknown(format!(
            "the process that lists them could not be read: {err}"
        )),
        Err(_) => Devices::Unknown(format!(
            "the process that lists them did not end within {} seconds",
            wait.as_secs()
        )),
    }
}

/// The first line of the child that is an answer, or how it ended without one.
async fn first_answer(child: &mut tokio::process::Child) -> std::io::Result<Devices> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    if let Some(stdout) = child.stdout.take() {
        // As bytes: a driver may print in any code page.
        let mut lines = BufReader::new(stdout).split(b'\n');
        while let Some(line) = lines.next_segment().await? {
            if let Ok(devices) = serde_json::from_slice(&line) {
                return Ok(devices);
            }
        }
    }
    let status = child.wait().await?;
    Ok(Devices::Unknown(if crashed(status.code()) {
        format!(
            "the process that lists them crashed ({status}), maybe through the driver of a \
             graphics card"
        )
    } else {
        format!("the process that lists them gave no answer ({status})")
    }))
}

/// Whether an exit code is a crash and no answer of the program: Windows ends
/// a crashed process with an error of the system, from 0xC0000000 on, and
/// elsewhere a signal leaves no code.
fn crashed(code: Option<i32>) -> bool {
    code.is_none_or(|code| code.cast_unsigned() >= 0xC000_0000)
}

/// Loads the add-on into this process and lists the graphics cards.
fn list_here() -> Devices {
    match addon_facts::list_devices() {
        Ok(listed) => Devices::Listed(listed),
        Err(why) => Devices::Unknown(why.words()),
    }
}

/// `crystalline gpu <command>`.
pub(crate) async fn run(command: crate::GpuCommand, json: bool) -> anyhow::Result<()> {
    use crate::GpuCommand::{Install, ListCards, Remove, Retry, Status};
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
            let here = Here::with_all_settings(config.as_deref()).await?;
            install(&here, from.as_deref(), yes).await
        }
        Remove { config } => remove(&Here::new(config.as_deref())?).await,
        Status { config } => status(&Here::with_all_settings(config.as_deref()).await?, json).await,
        ListCards { config } => {
            // For the settings that switch the card off.
            Here::with_all_settings(config.as_deref()).await?;
            println!("{}", serde_json::to_string(&list_here())?);
            Ok(())
        }
        Retry { config } => retry(&Here::new(config.as_deref())?).await,
    }
}

#[cfg(test)]
mod tests;
