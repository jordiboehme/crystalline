//! Where the local models run (the embedding model and the contradiction
//! model): on the Metal GPU of an Apple Silicon Mac when one is usable, on the
//! CPU otherwise. Each model makes the pick on its own load.
//!
//! Two engines can run a model: candle, which is built in, and ONNX Runtime,
//! which comes with the optional GPU add-on for Windows. A load goes through
//! a list of candidates (`load_on_best`), and the first one that builds and
//! passes its warm-up wins. candle on the CPU is behind every list, so a
//! candidate that fails costs a reason in the report and never the model.
//!
//! On an Apple Silicon Mac the loader first tries Metal device 0, builds the
//! model there and runs one warm-up forward pass, reading the result back so
//! an error the GPU only reports at sync surfaces here. Any failure on that
//! path (no device, an unsupported op, a failed warm-up) falls back to the CPU
//! with one warn line, and the report says why. Only a failure on the CPU is
//! returned to the caller, so a GPU problem never triggers the corrupt-cache
//! self-heal. Without the add-on every other platform (Linux, Windows, Intel
//! Macs) runs on the CPU and reports plain `cpu`, because there was nothing
//! to fall back from.
//!
//! The pick also covers the time after the load. When an inference call on
//! the GPU fails or panics after a good load and warm-up, the model's
//! [`ModelSlot`] logs one warn line, reloads that model on the CPU once,
//! retries the failed call there and keeps the model on the CPU for the rest
//! of the process; the report then says `cpu (metal failed at runtime: ..)`.
//! Each model has its own slot, so the other model keeps its device. The
//! process remembers the failure by model name, so a later load of the same
//! model in this process (the contradiction model after its idle drop, the
//! embedding provider after a config change) never opens the GPU again. It
//! runs on the CPU and its report keeps the reason: on candle as above, or on
//! ONNX Runtime where that is a way to run it.
//!
//! `CRYSTALLINE_ACCELERATION=off` forces the CPU, and so does the setting
//! `embeddings.acceleration: off`, which is read at start.
//!
//! The report type is plain data and exists in every build, so status and
//! doctor can render it without the local model stack compiled in.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

/// The environment variable that forces the CPU when set to `off`: on an
/// Apple Silicon Mac, and on Windows x64 with the GPU add-on.
pub const ACCELERATION_ENV: &str = "CRYSTALLINE_ACCELERATION";

/// The setting that forces the CPU when it is `off`.
const ACCELERATION_SETTING: &str = "embeddings.acceleration";

/// Whether this build can run a local model on a GPU without an add-on: an
/// Apple Silicon Mac with the local model stack compiled in.
pub const ACCELERATION_BUILT_IN: bool = cfg!(all(
    feature = "local-embeddings",
    target_os = "macos",
    target_arch = "aarch64"
));

/// The kind of device a local model runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Cpu,
    Metal,
    /// A graphics card, through the GPU add-on.
    WebGpu,
}

impl DeviceKind {
    /// The short lowercase name status and doctor print.
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Cpu => "cpu",
            DeviceKind::Metal => "metal",
            DeviceKind::WebGpu => "webgpu",
        }
    }
}

/// What runs a local model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// Built in, and the last fallback for everybody.
    Candle,
    /// From the GPU add-on, on a graphics card or on the CPU.
    OnnxRuntime,
}

/// Who switched the GPU off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffBy {
    /// [`ACCELERATION_ENV`].
    Environment,
    /// The setting `embeddings.acceleration`.
    Setting,
}

/// What is known about a Windows Developer Mode that forbids the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeveloperModeWhy {
    On,
    /// It could not be read, which counts as on.
    Unknown,
}

/// Why a model runs on the CPU although a GPU was possible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuReason {
    /// Somebody switched the GPU off.
    Off(OffBy),
    /// The optional GPU add-on is not installed. That is the normal case, so
    /// the report prints no reason.
    NoAddon,
    /// This machine has no card that may run the model: why, one line. Normal
    /// on many machines, so it is no warning.
    NoCard(String),
    /// This process is not the daemon, and only that one uses the add-on.
    /// Normal for a command, so it is no warning.
    OnlyDaemon,
    /// Windows Developer Mode is on, and a card would end the process.
    DeveloperMode(DeveloperModeWhy),
    /// Nothing proved that the right card ran the model: the whole phrase,
    /// one line.
    NotProven(String),
    /// The process ended badly twice while a model was on the card.
    BadEnds,
    /// The GPU, or ONNX Runtime, was tried and refused: the reason, one line.
    Fallback(String),
    /// The add-on's library is usable and its graphics plug-in is not: the
    /// reason, one line.
    PlugIn(String),
    /// The model loaded on the GPU or in ONNX Runtime on the CPU, then an
    /// inference call failed there and the model moved to candle on the CPU,
    /// for the rest of the process or until its one new load: the whole
    /// phrase, one line (`metal failed at runtime: <error>`). A later load
    /// says what an earlier one failed with in the same way.
    Runtime(String),
}

/// The words that status, doctor and the log print. [`CpuReason::NoAddon`]
/// has none.
impl fmt::Display for CpuReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CpuReason::Off(OffBy::Environment) => write!(f, "off by {ACCELERATION_ENV}"),
            CpuReason::Off(OffBy::Setting) => write!(f, "off by {ACCELERATION_SETTING}"),
            CpuReason::NoAddon => Ok(()),
            CpuReason::NoCard(why) => write!(f, "no dedicated card: {why}"),
            CpuReason::OnlyDaemon => f.write_str("only the running Crystalline uses the add-on"),
            CpuReason::DeveloperMode(DeveloperModeWhy::On) => f.write_str(
                "Windows Developer Mode is on, the graphics card cannot be used with it",
            ),
            CpuReason::DeveloperMode(DeveloperModeWhy::Unknown) => {
                f.write_str("could not read whether Windows Developer Mode is on")
            }
            CpuReason::BadEnds => f.write_str(
                "Crystalline ended twice while it used the graphics card, \
                     to try again run crystalline gpu retry",
            ),
            CpuReason::Fallback(why) | CpuReason::PlugIn(why) => write!(f, "fallback: {why}"),
            CpuReason::NotProven(phrase) | CpuReason::Runtime(phrase) => f.write_str(phrase),
        }
    }
}

impl CpuReason {
    /// The reason for a line that needs no `fallback: ` before it.
    pub fn words(&self) -> String {
        match self {
            CpuReason::NoAddon => "the add-on is not installed".to_string(),
            CpuReason::Fallback(why) | CpuReason::PlugIn(why) => why.clone(),
            reason => reason.to_string(),
        }
    }

    /// Whether this keeps a model off the graphics card and leaves ONNX
    /// Runtime on the CPU usable, for a reason that is known before a load.
    pub fn closes_only_the_card(&self) -> bool {
        matches!(
            self,
            CpuReason::BadEnds
                | CpuReason::DeveloperMode(_)
                | CpuReason::NoCard(_)
                | CpuReason::PlugIn(_)
        )
    }

    /// What to do, or what follows, where [`words`](Self::words) do not say
    /// it already.
    pub fn advice(&self) -> Option<&'static str> {
        match self {
            CpuReason::DeveloperMode(DeveloperModeWhy::On) => Some(
                "turn Developer Mode off in Windows settings to use the graphics card; the \
                 models run on the CPU until then",
            ),
            CpuReason::DeveloperMode(DeveloperModeWhy::Unknown) => {
                Some("that counts as on, so the graphics card is not used")
            }
            _ => None,
        }
    }

    /// The words with the advice.
    pub fn explained(&self) -> String {
        let words = self.words();
        match self.advice() {
            Some(advice) => format!("{words}: {advice}"),
            None => words,
        }
    }
}

/// The device a loaded model runs on, what runs it there, and why it is the
/// CPU when a GPU was possible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceReport {
    pub kind: DeviceKind,
    /// The name of the graphics card, for [`DeviceKind::WebGpu`].
    pub card: Option<String>,
    pub engine: Engine,
    pub reason: Option<CpuReason>,
    /// A second reason: the graphics card and ONNX Runtime on the CPU can be
    /// out for one each, and somebody may have to act on both.
    pub also: Option<CpuReason>,
}

impl DeviceReport {
    /// candle on the CPU.
    pub fn cpu() -> DeviceReport {
        DeviceReport {
            kind: DeviceKind::Cpu,
            card: None,
            engine: Engine::Candle,
            reason: None,
            also: None,
        }
    }

    /// candle on the GPU of an Apple Silicon Mac.
    pub fn metal() -> DeviceReport {
        DeviceReport {
            kind: DeviceKind::Metal,
            ..DeviceReport::cpu()
        }
    }

    /// ONNX Runtime on the CPU.
    pub fn onnx_cpu() -> DeviceReport {
        DeviceReport {
            engine: Engine::OnnxRuntime,
            ..DeviceReport::cpu()
        }
    }

    /// ONNX Runtime on the graphics card of this name.
    pub fn webgpu(card: impl Into<String>) -> DeviceReport {
        DeviceReport {
            kind: DeviceKind::WebGpu,
            card: Some(card.into()),
            ..DeviceReport::onnx_cpu()
        }
    }

    /// Whether a report that was printed says ONNX Runtime on the CPU, for a
    /// reader of the daemon's status. A reason can begin with the same words.
    pub fn text_says_onnx_cpu(text: &str) -> bool {
        text.strip_prefix("cpu (onnx runtime")
            .is_some_and(|rest| rest.starts_with([')', ';']))
    }

    /// The fallback reason, when the GPU was tried and refused at load.
    pub fn fallback(&self) -> Option<&str> {
        match &self.reason {
            Some(CpuReason::Fallback(r) | CpuReason::PlugIn(r)) => Some(r),
            _ => None,
        }
    }

    /// Why the model left the GPU, or ONNX Runtime on the CPU, when it did.
    pub fn runtime_failure(&self) -> Option<&str> {
        match &self.reason {
            Some(CpuReason::Runtime(r)) => Some(r),
            _ => None,
        }
    }
}

impl fmt::Display for DeviceReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut notes: Vec<String> = self.card.iter().cloned().collect();
        // A card always runs ONNX Runtime, so only the CPU says it.
        if self.kind == DeviceKind::Cpu && self.engine == Engine::OnnxRuntime {
            notes.push("onnx runtime".to_string());
        }
        let reasons = self.reason.iter().chain(&self.also);
        notes.extend(
            reasons
                .filter(|reason| **reason != CpuReason::NoAddon)
                .map(ToString::to_string),
        );
        f.write_str(self.kind.as_str())?;
        if !notes.is_empty() {
            write!(f, " ({})", notes.join("; "))?;
        }
        Ok(())
    }
}

/// Whether a value of [`ACCELERATION_ENV`] forces the CPU: `off` in any case,
/// surrounding space ignored. Anything else, and no value, leaves the GPU on.
pub fn acceleration_off_value(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("off"))
}

/// Whether the setting `embeddings.acceleration` is `off` in this process.
static OFF_BY_SETTING: AtomicBool = AtomicBool::new(false);

/// Takes the setting `embeddings.acceleration` for this process. Whoever
/// reads the configuration calls it at its start, before the first model
/// load; a later change of the setting waits for the next start.
pub fn set_acceleration_setting(off: bool) {
    OFF_BY_SETTING.store(off, Ordering::Relaxed);
}

/// Who switched the GPU off in this process, when somebody did: the
/// environment first, then the setting.
pub fn acceleration_off() -> Option<OffBy> {
    off_by(
        acceleration_off_value(std::env::var(ACCELERATION_ENV).ok().as_deref()),
        OFF_BY_SETTING.load(Ordering::Relaxed),
    )
}

fn off_by(environment: bool, setting: bool) -> Option<OffBy> {
    if environment {
        Some(OffBy::Environment)
    } else {
        setting.then_some(OffBy::Setting)
    }
}

/// The device a model load in this process would try, without loading a
/// model: plain CPU where no GPU is built in, the override when it is set,
/// otherwise whether a Metal device opens. `None` on a build without the
/// local model stack, which runs no model at all. `doctor` prints this; it
/// cannot see a warm-up failure, which only a real load (and with it
/// `status`) reports.
pub fn probe() -> Option<DeviceReport> {
    #[cfg(feature = "local-embeddings")]
    {
        Some(loader::probe())
    }
    #[cfg(not(feature = "local-embeddings"))]
    {
        None
    }
}

#[cfg(feature = "local-embeddings")]
pub use slot::ModelSlot;

/// The name the embedding model loads and logs under, and the key its runtime
/// failure is remembered by.
#[cfg(feature = "local-embeddings")]
pub(crate) const EMBEDDING_MODEL: &str = "embedding model";

/// The name the contradiction model loads and logs under, and the key its
/// runtime failure is remembered by.
#[cfg(feature = "local-embeddings")]
pub(crate) const CONTRADICTION_MODEL: &str = "contradiction model";

#[cfg(all(feature = "local-embeddings", test))]
pub(crate) use loader::{Accelerator, load_with};
#[cfg(feature = "local-embeddings")]
pub(crate) use loader::{Candidate, candle_candidate, load_on_best};
/// For the models that the GPU add-on can run.
#[cfg(all(
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)
))]
pub(crate) use {
    loader::{one_line, panic_text},
    slot::{
        Return, failed_at_runtime, failed_on_onnx_cpu, remember_onnx_cpu_failure,
        remember_runtime_failure,
    },
};

#[cfg(feature = "local-embeddings")]
mod loader {
    use std::any::Any;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use candle_core::Device;

    use super::slot::failed_at_runtime;
    use super::{
        ACCELERATION_BUILT_IN, CpuReason, DeviceKind, DeviceReport, Engine, OffBy, acceleration_off,
    };
    use crate::error::{IndexError, Result};

    /// What the loader tries first.
    pub(crate) enum Accelerator {
        /// No GPU on this platform: plain CPU.
        None,
        /// A GPU is possible but switched off.
        Off(OffBy),
        /// A GPU could not be opened: CPU, with the reason.
        Unusable(String),
        /// This model already failed on the GPU at runtime in this process:
        /// CPU, with that reason, and the GPU is not opened.
        FailedAtRuntime(String),
        /// Try this device first.
        ///
        /// Only Apple Silicon builds construct it outside the tests; elsewhere
        /// it is matched but never built, so the lint is allowed there (not
        /// expected: the test build constructs it on every platform).
        #[cfg_attr(
            not(all(target_os = "macos", target_arch = "aarch64")),
            allow(dead_code)
        )]
        Device(Device, DeviceKind),
    }

    /// The accelerator for this process, given who switched it off.
    pub(super) fn accelerator(off: Option<OffBy>) -> Accelerator {
        if !ACCELERATION_BUILT_IN {
            return Accelerator::None;
        }
        if let Some(by) = off {
            return Accelerator::Off(by);
        }
        guarded_open(platform_accelerator)
    }

    /// Run `open` and turn a panic into [`Accelerator::Unusable`]: candle's
    /// Metal code unwraps in places, and a GPU problem must never take the
    /// process, or the caller's recovery, with it.
    pub(super) fn guarded_open(open: impl FnOnce() -> Accelerator) -> Accelerator {
        match catch_unwind(AssertUnwindSafe(open)) {
            Ok(accelerator) => accelerator,
            Err(payload) => Accelerator::Unusable(format!(
                "opening the Metal device panicked: {}",
                panic_text(payload.as_ref())
            )),
        }
    }

    /// The message of a caught panic, one line.
    pub(crate) fn panic_text(payload: &(dyn Any + Send)) -> String {
        let text = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "no message".to_string());
        one_line(&text)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn platform_accelerator() -> Accelerator {
        // candle 0.11 indexes the device list without a bounds check, so on a
        // Mac with no Metal device (a virtual machine without a GPU) opening
        // one panics instead of failing. Read the list first.
        if candle_metal_kernels::metal::Device::all().is_empty() {
            return Accelerator::Unusable("no Metal device on this machine".to_string());
        }
        match Device::new_metal(0) {
            Ok(device) => Accelerator::Device(device, DeviceKind::Metal),
            Err(e) => Accelerator::Unusable(format!(
                "no usable Metal device: {}",
                one_line(&e.to_string())
            )),
        }
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    fn platform_accelerator() -> Accelerator {
        Accelerator::None
    }

    /// [`super::probe`] for a build with the local model stack.
    pub(super) fn probe() -> DeviceReport {
        match accelerator(acceleration_off()).candidate() {
            None => DeviceReport::cpu(),
            Some(Ok((_, kind))) => DeviceReport {
                kind,
                ..DeviceReport::cpu()
            },
            Some(Err(reason)) => DeviceReport {
                reason: Some(reason),
                ..DeviceReport::cpu()
            },
        }
    }

    impl Accelerator {
        /// What candle can try before the CPU: a device, a reason why not, or
        /// nothing.
        fn candidate(self) -> Option<std::result::Result<(Device, DeviceKind), CpuReason>> {
            match self {
                Accelerator::None => None,
                Accelerator::Off(by) => Some(Err(CpuReason::Off(by))),
                Accelerator::Unusable(reason) => Some(Err(CpuReason::Fallback(reason))),
                Accelerator::FailedAtRuntime(reason) => Some(Err(CpuReason::Runtime(reason))),
                Accelerator::Device(device, kind) => Some(Ok((device, kind))),
            }
        }

        /// [`Accelerator::candidate`] for a model that `build` builds.
        fn with_candle<'a, T>(
            self,
            build: &'a impl Fn(&Device) -> Result<T>,
        ) -> Option<std::result::Result<Candidate<'a, T>, CpuReason>> {
            Some(self.candidate()?.map(|(device, kind)| Candidate {
                report: DeviceReport {
                    kind,
                    ..DeviceReport::cpu()
                },
                build: Box::new(move || build(&device)),
            }))
        }
    }

    /// One way to run a model, tried by [`load_on_best`].
    pub(crate) struct Candidate<'a, T> {
        /// What the model runs on when this candidate wins. The loader fills
        /// in the reason.
        pub report: DeviceReport,
        /// Builds the model there.
        pub build: Box<dyn FnOnce() -> Result<T> + 'a>,
    }

    /// Load a model with the first candidate that builds and passes `warm`,
    /// or with `last`, which is candle on the CPU and runs no warm-up.
    ///
    /// An `Err` in the list is a candidate that is out from the start, and
    /// why. Such a reason, and that of a candidate that fails or panics,
    /// travels on to the report of what wins on the CPU. The first one is
    /// kept, except that a normal state (no add-on, no dedicated card) makes
    /// room for a real problem. A build or a warm-up that knows its reason
    /// gives it as [`IndexError::Device`]; any other error is a fallback that
    /// names the candidate.
    ///
    /// When ONNX Runtime on the CPU is out for a problem of its own, its reason
    /// goes beside the kept one ([`DeviceReport::also`]).
    ///
    /// Each problem is one warn line: those of the report are in the line that
    /// says where the model runs, and every other one has a line of its own.
    /// When `last` fails there is no such line, only the error.
    ///
    /// Only a failure of `last` is returned as an error, so a caller's
    /// recovery (the corrupt-cache self-heal) never runs because of a GPU or
    /// the add-on. A model that already failed on a GPU at runtime in this
    /// process gets no candidate on a GPU again.
    pub(crate) fn load_on_best<T>(
        what: &str,
        candidates: Vec<std::result::Result<Candidate<'_, T>, CpuReason>>,
        last: impl Fn() -> Result<T>,
        warm: impl Fn(&T, &DeviceReport) -> Result<()>,
    ) -> Result<(T, DeviceReport)> {
        let mut kept = failed_at_runtime(what).map(CpuReason::Runtime);
        let gpu_given_up = kept.is_some();
        let mut also = None;
        for candidate in candidates {
            let is_onnx_cpu = candidate.as_ref().is_ok_and(|candidate| {
                candidate.report.kind == DeviceKind::Cpu
                    && candidate.report.engine == Engine::OnnxRuntime
            });
            let reason = match candidate {
                Err(reason) => reason,
                Ok(Candidate { report, .. }) if gpu_given_up && report.kind != DeviceKind::Cpu => {
                    continue;
                }
                Ok(Candidate { report, build }) => {
                    // A panic is caught here, so it falls back like an error
                    // instead of unwinding out of the caller's blocking task,
                    // where it would read as a corrupt cache and trigger the
                    // re-download. candle's GPU code unwraps in places.
                    let attempt = catch_unwind(AssertUnwindSafe(|| {
                        build().and_then(|model| warm(&model, &report).map(|()| model))
                    }));
                    match attempt {
                        Ok(Ok(model)) => return Ok((model, announced(what, report, kept, also))),
                        Ok(Err(IndexError::Device(reason))) => reason,
                        Ok(Err(e)) => CpuReason::Fallback(format!(
                            "{} failed: {}",
                            tried(&report),
                            one_line(&e.to_string())
                        )),
                        Err(payload) => CpuReason::Fallback(format!(
                            "{} panicked: {}",
                            tried(&report),
                            panic_text(payload.as_ref())
                        )),
                    }
                }
            };
            match &kept {
                Some(first) if is_onnx_cpu && !is_normal(first) && *first != reason => {
                    also = Some(reason);
                }
                _ => keep(what, &mut kept, reason),
            }
        }
        let model = last()?;
        Ok((model, announced(what, DeviceReport::cpu(), kept, also)))
    }

    /// What a failed candidate is called in the reason.
    pub(super) fn tried(report: &DeviceReport) -> &'static str {
        match (report.kind, report.engine) {
            (DeviceKind::Cpu, Engine::OnnxRuntime) => "onnx runtime",
            (kind, _) => kind.as_str(),
        }
    }

    /// Nothing went wrong and nobody chose it: the machine is just like that.
    pub(super) fn is_normal(reason: &CpuReason) -> bool {
        matches!(
            reason,
            CpuReason::NoAddon | CpuReason::NoCard(_) | CpuReason::OnlyDaemon
        )
    }

    /// Whether the log warns about it. A runtime failure was warned about
    /// when it happened.
    fn is_warning(reason: &CpuReason) -> bool {
        match reason {
            CpuReason::Fallback(_)
            | CpuReason::PlugIn(_)
            | CpuReason::DeveloperMode(_)
            | CpuReason::NotProven(_)
            | CpuReason::BadEnds => true,
            CpuReason::Off(_)
            | CpuReason::NoAddon
            | CpuReason::NoCard(_)
            | CpuReason::OnlyDaemon
            | CpuReason::Runtime(_) => false,
        }
    }

    /// Keeps the reason for the report, or logs it when there is one already
    /// that matters more.
    fn keep(what: &str, kept: &mut Option<CpuReason>, next: CpuReason) {
        match kept {
            // Two ways through the add-on stop at the same thing.
            Some(first) if *first == next => {}
            Some(first) if !is_normal(first) || is_normal(&next) => {
                if is_warning(&next) {
                    tracing::warn!("{what}: {next}");
                }
            }
            _ => *kept = Some(next),
        }
    }

    /// The report of what won, after the log line that names it.
    fn announced(
        what: &str,
        won: DeviceReport,
        kept: Option<CpuReason>,
        also: Option<CpuReason>,
    ) -> DeviceReport {
        if won.kind != DeviceKind::Cpu {
            // A GPU has no reason to be the CPU, so the log has to say it.
            for reason in kept.iter().chain(&also).filter(|r| is_warning(r)) {
                tracing::warn!("{what}: {reason}");
            }
            tracing::info!("{what}: running on {won}");
            return won;
        }
        let warning = kept.iter().chain(&also).any(is_warning);
        let report = DeviceReport {
            reason: kept,
            also,
            ..won
        };
        if warning {
            tracing::warn!("{what}: running on {report}");
        } else {
            tracing::info!("{what}: running on {report}");
        }
        report
    }

    /// The accelerator for this model, which is not opened again when the
    /// model already failed on it.
    fn accelerator_for(what: &str) -> Accelerator {
        match failed_at_runtime(what) {
            Some(reason) => Accelerator::FailedAtRuntime(reason),
            None => accelerator(acceleration_off()),
        }
    }

    /// What candle can try before the CPU, for a list of [`load_on_best`]
    /// that has other candidates too.
    pub(crate) fn candle_candidate<'a, T>(
        what: &str,
        build: &'a impl Fn(&Device) -> Result<T>,
    ) -> Option<std::result::Result<Candidate<'a, T>, CpuReason>> {
        accelerator_for(what).with_candle(build)
    }

    /// [`load_on_best`] for candle alone, with the accelerator handed in: the
    /// seam the fallback tests drive.
    #[cfg(test)]
    pub(crate) fn load_with<T>(
        what: &str,
        accelerator: Accelerator,
        build: impl Fn(&Device) -> Result<T>,
        warm: impl Fn(&T) -> Result<()>,
    ) -> Result<(T, DeviceReport)> {
        load_on_best(
            what,
            accelerator.with_candle(&build).into_iter().collect(),
            || build(&Device::Cpu),
            |model, _| warm(model),
        )
    }

    /// The first line of an error, so a report stays one line.
    pub(crate) fn one_line(text: &str) -> String {
        text.lines().next().unwrap_or("").trim().to_string()
    }
}

#[cfg(feature = "local-embeddings")]
mod slot {
    use std::collections::{BTreeMap, BTreeSet};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

    use super::loader::{is_normal, one_line, panic_text, tried};
    use super::{CpuReason, DeviceKind, DeviceReport, Engine};
    use crate::error::{IndexError, Result};

    /// Rebuilds a model on the CPU, with no warm-up and no self-heal.
    type Rebuild<T> = Box<dyn Fn() -> Result<T> + Send + Sync>;

    /// The models that gave up the GPU at runtime in this process, by name,
    /// with the reason. A slot writes here, and so does a load that a
    /// graphics card failed; the loader reads it, so a model loaded again
    /// later in the process stays on the CPU.
    static FAILED_AT_RUNTIME: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

    /// The reason `what` gave up the GPU at runtime in this process, if it did.
    pub(crate) fn failed_at_runtime(what: &str) -> Option<String> {
        FAILED_AT_RUNTIME
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(what)
            .cloned()
    }

    /// The models that gave up ONNX Runtime on the CPU in this process, at a
    /// load or later, with the reason. Apart from [`FAILED_AT_RUNTIME`]: this
    /// says nothing about a card.
    static FAILED_ON_ONNX_CPU: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

    /// The reason `what` gave up ONNX Runtime on the CPU, if it did.
    #[cfg_attr(
        not(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)),
        allow(dead_code)
    )]
    pub(crate) fn failed_on_onnx_cpu(what: &str) -> Option<String> {
        FAILED_ON_ONNX_CPU
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(what)
            .cloned()
    }

    /// Keeps `what` off ONNX Runtime on the CPU until the process ends.
    pub(crate) fn remember_onnx_cpu_failure(what: &str, reason: &str) {
        FAILED_ON_ONNX_CPU
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(what.to_string(), reason.to_string());
    }

    /// The models that got their one [`Return`] in this process, by name.
    static RETURNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

    /// One new load on the GPU for a model that lost it. It starts with a call, runs on a thread of its own, and no call
    /// waits for it: they run on the CPU until the new model is there. Once
    /// for each model in a process, whatever comes of it.
    pub(crate) struct Return<T> {
        /// Whether it may start now. Asked before a call, so it must not wait.
        pub(crate) may: Box<dyn Fn() -> bool + Send>,
        /// The load, or nothing when the model stays on the CPU.
        pub(crate) load: Box<dyn FnOnce() -> Option<(T, DeviceReport)> + Send>,
    }

    /// Keeps `what` off the GPU until the process ends, or until its
    /// [`Return`].
    pub(crate) fn remember_runtime_failure(what: &str, reason: &str) {
        FAILED_AT_RUNTIME
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(what.to_string(), reason.to_string());
    }

    fn forget_runtime_failure(what: &str) -> Option<String> {
        FAILED_AT_RUNTIME
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(what)
    }

    /// One loaded model and the device it runs on, moved to the CPU when the
    /// GPU fails after a good load. The CPU model it moves to is candle's.
    ///
    /// [`ModelSlot::run`] hands every inference call the current model. A call
    /// on the CPU runs as it is. A call on the GPU runs under `catch_unwind`;
    /// when it errors or panics, the slot logs one warn line, rebuilds the
    /// model on the CPU, swaps it in with a [`CpuReason::Runtime`] report and
    /// retries the call once there. The failure is remembered by `what`, so a
    /// later load of the same model in this process goes to the CPU without
    /// opening the GPU, and nothing calls the GPU for this model until the
    /// process restarts.
    ///
    /// With one exception: models on a graphics card share one device, so a
    /// driver that resets under one of them takes it from all. A slot with a
    /// way back (`returning`) loads its model on the GPU once
    /// more after that. The embedding model has one, because every search
    /// needs it, and the contradiction model stays on the CPU.
    ///
    /// Concurrency: the model sits behind an `Arc` that a call clones under a
    /// short read lock, so the slot holds no lock across inference (a caught
    /// panic never poisons one). A model can have a lock of its own: one that
    /// runs through ONNX Runtime holds its session for the whole run, so its
    /// calls run one after the other. The swap takes its own mutex and checks again
    /// under it, so requests that fail on the GPU at the same time cause one
    /// rebuild: the first does it, the others find the CPU model and retry on
    /// it. A request still running on the old GPU model finishes there or
    /// fails and retries on the CPU; the GPU model is dropped with its last
    /// request.
    ///
    /// When the CPU rebuild fails, the GPU model is still given up: the call
    /// returns a clear error, and the next call tries the rebuild again
    /// instead of the GPU.
    pub struct ModelSlot<T> {
        what: &'static str,
        place: Arc<Place<T>>,
        back: Mutex<Option<Return<T>>>,
        /// See [`ModelSlot::losing`].
        losing: Option<Box<dyn Fn() + Send + Sync>>,
        rebuild: Rebuild<T>,
        error: fn(String) -> IndexError,
        injected: AtomicUsize,
    }

    /// What a slot shares with the thread of its [`Return`].
    struct Place<T> {
        live: RwLock<Live<T>>,
        swap: Mutex<()>,
    }

    struct Live<T> {
        /// `None` once the GPU model was given up and the CPU rebuild failed.
        model: Option<Arc<T>>,
        report: DeviceReport,
        /// Counts the models that came with a [`Return`], so a late failure of
        /// an earlier one does not throw this one out.
        turn: u64,
    }

    /// Whether this is candle on the CPU, behind which there is nothing.
    fn is_last(report: &DeviceReport) -> bool {
        report.kind == DeviceKind::Cpu && report.engine == Engine::Candle
    }

    impl<T: Send + Sync + 'static> ModelSlot<T> {
        /// A slot for `model`, loaded on the device `report` names. `rebuild`
        /// builds the same model on the CPU; `error` labels the slot's own
        /// errors the way the model's other errors are labeled.
        pub fn new(
            what: &'static str,
            model: T,
            report: DeviceReport,
            error: fn(String) -> IndexError,
            rebuild: impl Fn() -> Result<T> + Send + Sync + 'static,
        ) -> ModelSlot<T> {
            ModelSlot {
                what,
                place: Arc::new(Place {
                    live: RwLock::new(Live {
                        model: Some(Arc::new(model)),
                        report,
                        turn: 0,
                    }),
                    swap: Mutex::new(()),
                }),
                back: Mutex::new(None),
                losing: None,
                rebuild: Box::new(rebuild),
                error,
                injected: AtomicUsize::new(0),
            }
        }

        /// The same slot with a call for the moment when a graphics card of
        /// the add-on is given up, before the model leaves it.
        #[cfg_attr(
            not(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)),
            allow(dead_code)
        )]
        pub(crate) fn losing(mut self, told: impl Fn() + Send + Sync + 'static) -> ModelSlot<T> {
            self.losing = Some(Box::new(told));
            self
        }

        /// The same slot with a way back to the GPU.
        #[cfg_attr(
            not(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)),
            allow(dead_code)
        )]
        pub(crate) fn returning(mut self, back: Return<T>) -> ModelSlot<T> {
            self.back = Mutex::new(Some(back));
            self
        }

        /// Starts the [`Return`] when there is one and it may.
        fn try_return(&self) {
            // Another call is at it.
            let Ok(mut back) = self.back.try_lock() else {
                return;
            };
            let Some(back) = back.take_if(|back| (back.may)()) else {
                return;
            };
            let what = self.what;
            let first = RETURNED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(what.to_string());
            if !first {
                return;
            }
            let place = self.place.clone();
            let load = move || {
                tracing::info!(
                    "{what}: trying the gpu once more, no model uses the lost device any more"
                );
                let earlier = forget_runtime_failure(what);
                let loaded = catch_unwind(AssertUnwindSafe(back.load)).unwrap_or(None);
                let Some((model, report)) = loaded else {
                    // The load may have kept a reason of its own.
                    if let Some(earlier) = earlier
                        && failed_at_runtime(what).is_none()
                    {
                        remember_runtime_failure(what, &earlier);
                    }
                    tracing::warn!("{what}: staying on the cpu for the rest of this process");
                    return;
                };
                let _swap = place.swap.lock().unwrap_or_else(|e| e.into_inner());
                tracing::info!("{what}: running on {report} again");
                let mut live = place.live.write().unwrap_or_else(|e| e.into_inner());
                *live = Live {
                    model: Some(Arc::new(model)),
                    report,
                    turn: live.turn + 1,
                };
            };
            let thread = std::thread::Builder::new().name("model-return".to_string());
            if let Err(error) = thread.spawn(load) {
                tracing::warn!("{what}: staying on the cpu, no thread for a new load: {error}");
            }
        }

        /// The device the model runs on now, with the reason when it is the
        /// CPU on a machine that has a GPU.
        pub fn report(&self) -> DeviceReport {
            self.read().report.clone()
        }

        /// Run one inference call on the current model, moving the model to
        /// candle on the CPU and retrying once there when the call fails on
        /// the GPU or in ONNX Runtime on the CPU. A
        /// call that fails so late that the model is back on the GPU is
        /// retried on that one.
        pub fn run<R>(&self, call: impl Fn(&T) -> Result<R>) -> Result<R> {
            loop {
                if let Some(done) = self.run_once(&call)? {
                    return Ok(done);
                }
            }
        }

        /// One try of [`run`](Self::run), or nothing when another model came
        /// to the GPU in that time, which happens once.
        fn run_once<R>(&self, call: &impl Fn(&T) -> Result<R>) -> Result<Option<R>> {
            let (model, report, given_up, turn) = {
                let live = self.read();
                let given_up = matches!(live.report.reason, Some(CpuReason::Runtime(_)));
                (live.model.clone(), live.report.clone(), given_up, live.turn)
            };
            if given_up {
                self.try_return();
            }
            let cause = match model {
                Some(model) if is_last(&report) => return call(&model).map(Some),
                Some(model) => {
                    let attempt = catch_unwind(AssertUnwindSafe(|| {
                        if self.take_injected() {
                            return Err((self.error)("injected runtime failure".to_string()));
                        }
                        call(&model)
                    }));
                    match attempt {
                        Ok(Ok(out)) => return Ok(Some(out)),
                        Ok(Err(e)) => Some(format!(
                            "{} failed at runtime: {}",
                            tried(&report),
                            one_line(&e.to_string())
                        )),
                        Err(payload) => Some(format!(
                            "{} panicked at runtime: {}",
                            tried(&report),
                            panic_text(payload.as_ref())
                        )),
                    }
                }
                None => None,
            };
            match self.move_to_cpu(turn, cause)? {
                Some(cpu) => call(&cpu).map(Some),
                None => Ok(None),
            }
        }

        /// Make the next `calls` inference calls on the GPU fail as if the GPU
        /// had, before they reach the model: the seam the runtime fallback is
        /// tested through on any machine. candle on the CPU ignores it.
        #[doc(hidden)]
        pub fn inject_runtime_failure(&self, calls: usize) {
            self.injected.store(calls, Ordering::SeqCst);
        }

        fn take_injected(&self) -> bool {
            self.injected
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
        }

        /// The CPU model, rebuilding it once when the slot still holds the GPU
        /// model (or none). `cause` is the failure that gave up the GPU; `None`
        /// when an earlier call already gave it up. `turn` is the model that
        /// the call ran on, and nothing comes back when the slot has another
        /// one on the GPU by now.
        fn move_to_cpu(&self, turn: u64, cause: Option<String>) -> Result<Option<Arc<T>>> {
            let _swap = self.place.swap.lock().unwrap_or_else(|e| e.into_inner());
            {
                let mut live = self.write();
                if is_last(&live.report)
                    && let Some(model) = &live.model
                {
                    return Ok(Some(model.clone()));
                }
                if !is_last(&live.report) && live.turn != turn {
                    return Ok(None);
                }
                if !is_last(&live.report) {
                    let reason = cause
                        .unwrap_or_else(|| format!("{} failed at runtime", tried(&live.report)));
                    if live.report.kind == DeviceKind::Cpu {
                        tracing::warn!("{}: {reason}; moving it to candle", self.what);
                        remember_onnx_cpu_failure(self.what, &reason);
                    } else {
                        tracing::warn!("{}: {reason}; moving it to the cpu", self.what);
                        remember_runtime_failure(self.what, &reason);
                    }
                    if live.report.kind == DeviceKind::WebGpu
                        && let Some(told) = &self.losing
                    {
                        told();
                    }
                    live.model = None;
                    live.report = DeviceReport {
                        reason: Some(CpuReason::Runtime(reason)),
                        // Why ONNX Runtime had it on the CPU and not on a card.
                        also: live.report.reason.take().filter(|r| !is_normal(r)),
                        ..DeviceReport::cpu()
                    };
                }
            }
            let built = match catch_unwind(AssertUnwindSafe(|| (self.rebuild)())) {
                Ok(built) => built,
                Err(payload) => Err((self.error)(format!(
                    "the cpu rebuild panicked: {}",
                    panic_text(payload.as_ref())
                ))),
            };
            match built {
                Ok(model) => {
                    let model = Arc::new(model);
                    self.write().model = Some(model.clone());
                    tracing::info!("{}: running on the cpu", self.what);
                    Ok(Some(model))
                }
                Err(e) => Err((self.error)(format!(
                    "the {} failed at runtime and could not be loaded on the cpu: {e}",
                    self.what
                ))),
            }
        }

        fn read(&self) -> RwLockReadGuard<'_, Live<T>> {
            self.place.live.read().unwrap_or_else(|e| e.into_inner())
        }

        fn write(&self) -> RwLockWriteGuard<'_, Live<T>> {
            self.place.live.write().unwrap_or_else(|e| e.into_inner())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every reason with the words it prints, and none for a missing add-on.
    fn reasons() -> Vec<(CpuReason, Option<&'static str>)> {
        vec![
            (CpuReason::NoAddon, None),
            (
                CpuReason::Off(OffBy::Environment),
                Some("off by CRYSTALLINE_ACCELERATION"),
            ),
            (
                CpuReason::Off(OffBy::Setting),
                Some("off by embeddings.acceleration"),
            ),
            (
                CpuReason::NoCard("Some GPU is integrated".to_string()),
                Some("no dedicated card: Some GPU is integrated"),
            ),
            (
                CpuReason::OnlyDaemon,
                Some("only the running Crystalline uses the add-on"),
            ),
            (
                CpuReason::DeveloperMode(DeveloperModeWhy::On),
                Some("Windows Developer Mode is on, the graphics card cannot be used with it"),
            ),
            (
                CpuReason::DeveloperMode(DeveloperModeWhy::Unknown),
                Some("could not read whether Windows Developer Mode is on"),
            ),
            (
                CpuReason::NotProven("could not confirm which graphics card ran: x".to_string()),
                Some("could not confirm which graphics card ran: x"),
            ),
            (
                CpuReason::BadEnds,
                Some(
                    "Crystalline ended twice while it used the graphics card, \
                     to try again run crystalline gpu retry",
                ),
            ),
            (
                CpuReason::Fallback("no usable Metal device: none found".to_string()),
                Some("fallback: no usable Metal device: none found"),
            ),
            (
                CpuReason::Runtime("metal failed at runtime: inference: lost".to_string()),
                Some("metal failed at runtime: inference: lost"),
            ),
            (
                CpuReason::Runtime("onnx runtime failed at runtime: lost".to_string()),
                Some("onnx runtime failed at runtime: lost"),
            ),
        ]
    }

    #[test]
    fn a_device_report_without_a_reason_names_the_device() {
        for (report, text) in [
            (DeviceReport::cpu(), "cpu"),
            (DeviceReport::metal(), "metal"),
            (DeviceReport::onnx_cpu(), "cpu (onnx runtime)"),
            (DeviceReport::webgpu("Some Card 5"), "webgpu (Some Card 5)"),
        ] {
            assert_eq!(report.to_string(), text);
        }
    }

    #[test]
    fn a_device_report_says_why_it_is_the_cpu_for_both_engines() {
        for (reason, words) in reasons() {
            let report = |engine| DeviceReport {
                engine,
                reason: Some(reason.clone()),
                ..DeviceReport::cpu()
            };
            let (candle, onnx) = match words {
                Some(words) => (
                    format!("cpu ({words})"),
                    format!("cpu (onnx runtime; {words})"),
                ),
                None => ("cpu".to_string(), "cpu (onnx runtime)".to_string()),
            };
            assert_eq!(report(Engine::Candle).to_string(), candle);
            assert_eq!(report(Engine::OnnxRuntime).to_string(), onnx);
            assert!(!DeviceReport::text_says_onnx_cpu(&candle));
            assert!(DeviceReport::text_says_onnx_cpu(&onnx));
        }
    }

    #[test]
    fn a_device_report_tells_a_load_failure_from_a_runtime_failure() {
        for (reason, _) in reasons() {
            let report = DeviceReport {
                reason: Some(reason.clone()),
                ..DeviceReport::cpu()
            };
            let (load, runtime) = match &reason {
                CpuReason::Fallback(why) => (Some(why.as_str()), None),
                CpuReason::Runtime(why) => (None, Some(why.as_str())),
                _ => (None, None),
            };
            assert_eq!(report.fallback(), load, "{report}");
            assert_eq!(report.runtime_failure(), runtime, "{report}");
        }
    }

    #[test]
    fn only_off_switches_the_gpu_off() {
        assert!(acceleration_off_value(Some("off")));
        assert!(acceleration_off_value(Some(" OFF ")));
        assert!(!acceleration_off_value(None));
        assert!(!acceleration_off_value(Some("")));
        assert!(!acceleration_off_value(Some("on")));
        assert!(!acceleration_off_value(Some("0")));
    }

    #[test]
    fn a_gpu_is_built_in_only_on_apple_silicon() {
        assert_eq!(
            ACCELERATION_BUILT_IN,
            cfg!(feature = "local-embeddings")
                && cfg!(target_os = "macos")
                && cfg!(target_arch = "aarch64")
        );
    }

    #[test]
    fn the_environment_wins_over_the_setting() {
        assert_eq!(off_by(false, false), None);
        assert_eq!(off_by(true, false), Some(OffBy::Environment));
        assert_eq!(off_by(false, true), Some(OffBy::Setting));
        assert_eq!(off_by(true, true), Some(OffBy::Environment));
    }

    #[test]
    fn the_setting_switches_acceleration_off() {
        // What the variable says in this run of the tests, when it says so.
        let env = acceleration_off_value(std::env::var(ACCELERATION_ENV).ok().as_deref());
        struct PutBack(bool);
        impl Drop for PutBack {
            fn drop(&mut self) {
                set_acceleration_setting(self.0);
            }
        }
        let _put_back = PutBack(OFF_BY_SETTING.load(Ordering::Relaxed));
        set_acceleration_setting(true);
        let on = acceleration_off();
        set_acceleration_setting(false);
        let off = acceleration_off();
        assert_eq!(on, off_by(env, true));
        assert_eq!(off, off_by(env, false));
    }

    #[cfg(feature = "local-embeddings")]
    mod fallback {
        use std::cell::RefCell;

        use candle_core::Device;

        use super::super::loader::{Accelerator, accelerator, guarded_open, load_with};
        use super::super::{ACCELERATION_BUILT_IN, CpuReason, DeviceKind, DeviceReport, OffBy};
        use crate::error::IndexError;

        /// The CPU stands in for the GPU: the seam only needs a device the
        /// closures are handed alongside the kind to report.
        fn fake_gpu() -> Accelerator {
            Accelerator::Device(Device::Cpu, DeviceKind::Metal)
        }

        #[test]
        fn a_working_gpu_is_used_and_reported() {
            let (model, report) = load_with("test", fake_gpu(), |_| Ok(7u8), |_| Ok(())).unwrap();
            assert_eq!(model, 7);
            assert_eq!(report, DeviceReport::metal());
        }

        #[test]
        fn a_failed_warm_up_falls_back_to_the_cpu_and_says_why() {
            let builds = RefCell::new(0);
            let (_, report) = load_with(
                "test",
                fake_gpu(),
                |_| {
                    *builds.borrow_mut() += 1;
                    Ok(*builds.borrow())
                },
                |n| {
                    if *n == 1 {
                        Err(IndexError::Embedding("no kernel for op xyz\ndetail".into()))
                    } else {
                        panic!("the CPU path runs no warm-up")
                    }
                },
            )
            .unwrap();
            assert_eq!(*builds.borrow(), 2, "built once on each device");
            assert_eq!(report.kind, DeviceKind::Cpu);
            let reason = report.fallback().unwrap();
            assert!(reason.starts_with("metal failed: "), "{reason}");
            assert!(reason.contains("no kernel for op xyz"), "{reason}");
            assert!(!reason.contains('\n'), "one line: {reason}");
        }

        #[test]
        fn a_failed_build_on_the_gpu_falls_back_to_the_cpu() {
            let calls = RefCell::new(0);
            let (_, report) = load_with(
                "test",
                fake_gpu(),
                |_| {
                    *calls.borrow_mut() += 1;
                    if *calls.borrow() == 1 {
                        Err(IndexError::Embedding("out of memory".into()))
                    } else {
                        Ok(())
                    }
                },
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(report.kind, DeviceKind::Cpu);
            assert!(report.fallback().unwrap().contains("out of memory"));
        }

        #[test]
        fn a_gpu_that_cannot_be_opened_falls_back_with_the_reason() {
            let (_, report) = load_with(
                "test",
                Accelerator::Unusable("no usable Metal device: none".to_string()),
                |_| Ok(()),
                |_| panic!("the CPU path runs no warm-up"),
            )
            .unwrap();
            assert_eq!(
                report.to_string(),
                "cpu (fallback: no usable Metal device: none)"
            );
        }

        #[test]
        fn the_env_override_runs_on_the_cpu_without_trying_the_gpu() {
            let (_, report) = load_with(
                "test",
                Accelerator::Off(OffBy::Environment),
                |_| Ok(()),
                |_| panic!("the CPU path runs no warm-up"),
            )
            .unwrap();
            assert_eq!(report.reason, Some(CpuReason::Off(OffBy::Environment)));
            // And the switch reaches the pick on a build that has a GPU; a
            // build without one reports plain CPU either way.
            let (off, none) = match accelerator(Some(OffBy::Setting)) {
                Accelerator::Off(_) => (true, false),
                Accelerator::None => (false, true),
                _ => panic!("off must never open a GPU"),
            };
            assert_eq!(off, ACCELERATION_BUILT_IN);
            assert_eq!(none, !ACCELERATION_BUILT_IN);
        }

        #[test]
        fn a_gpu_failure_never_reaches_the_caller_but_a_cpu_failure_does() {
            let calls = RefCell::new(0);
            let err = load_with(
                "test",
                fake_gpu(),
                |_| {
                    *calls.borrow_mut() += 1;
                    Err::<(), _>(IndexError::Embedding(format!(
                        "corrupt weights {}",
                        calls.borrow()
                    )))
                },
                |_| Ok(()),
            )
            .unwrap_err();
            assert_eq!(*calls.borrow(), 2);
            assert!(err.to_string().contains("corrupt weights 2"), "{err}");
        }

        #[test]
        fn a_panic_on_the_gpu_falls_back_to_the_cpu_and_says_why() {
            let builds = RefCell::new(0);
            let (model, report) = load_with(
                "test",
                fake_gpu(),
                |_| {
                    *builds.borrow_mut() += 1;
                    if *builds.borrow() == 1 {
                        panic!("called `Option::unwrap()` on a `None` value\nmore");
                    }
                    Ok(*builds.borrow())
                },
                |_| panic!("the CPU path runs no warm-up"),
            )
            .unwrap();
            assert_eq!(model, 2, "built again on the CPU");
            let reason = report.fallback().unwrap();
            assert!(reason.starts_with("metal panicked: "), "{reason}");
            assert!(reason.contains("unwrap()"), "{reason}");
            assert!(!reason.contains('\n'), "one line: {reason}");
        }

        #[test]
        fn a_panicking_warm_up_falls_back_to_the_cpu() {
            let builds = RefCell::new(0);
            let (_, report) = load_with(
                "test",
                fake_gpu(),
                |_| {
                    *builds.borrow_mut() += 1;
                    Ok(*builds.borrow())
                },
                |n| {
                    if *n == 1 {
                        panic!("{}", String::from("command buffer lost"));
                    }
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(report.kind, DeviceKind::Cpu);
            assert!(
                report.fallback().unwrap().contains("command buffer lost"),
                "{report}"
            );
        }

        #[test]
        fn a_panicking_device_open_is_an_unusable_gpu() {
            match guarded_open(|| panic!("index out of bounds: the len is 0")) {
                Accelerator::Unusable(reason) => {
                    assert!(
                        reason.starts_with("opening the Metal device panicked: "),
                        "{reason}"
                    );
                    assert!(reason.contains("the len is 0"), "{reason}");
                }
                _ => panic!("a panic must read as an unusable GPU"),
            }
            assert!(matches!(
                guarded_open(|| Accelerator::None),
                Accelerator::None
            ));
        }

        #[test]
        fn a_platform_without_a_gpu_reports_plain_cpu() {
            let (_, report) = load_with("test", Accelerator::None, |_| Ok(()), |_| Ok(())).unwrap();
            assert_eq!(report, DeviceReport::cpu());
        }

        /// Linux, Windows and Intel Macs never open a GPU, whatever the
        /// environment says.
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        #[test]
        fn a_non_apple_silicon_build_always_picks_the_cpu() {
            const { assert!(!ACCELERATION_BUILT_IN) };
            assert!(matches!(accelerator(None), Accelerator::None));
            assert!(matches!(
                accelerator(Some(OffBy::Setting)),
                Accelerator::None
            ));
        }
    }

    /// The list of candidates, with stand-ins for the card and for ONNX
    /// Runtime.
    #[cfg(feature = "local-embeddings")]
    mod candidates {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;

        use super::super::loader::{Candidate, load_on_best};
        use super::super::{
            CpuReason, DeveloperModeWhy, DeviceKind, DeviceReport, Engine, ModelSlot, OffBy,
        };
        use super::log_lines::logged;
        use crate::error::{IndexError, Result};

        type Listed<'a> = std::result::Result<Candidate<'a, &'static str>, CpuReason>;

        fn error<T>(text: &str) -> Result<T> {
            Err(IndexError::Embedding(text.to_string()))
        }

        fn card(build: impl FnOnce() -> Result<&'static str> + 'static) -> Listed<'static> {
            Ok(Candidate {
                report: DeviceReport::webgpu("Card"),
                build: Box::new(build),
            })
        }

        fn onnx_cpu(build: impl FnOnce() -> Result<&'static str> + 'static) -> Listed<'static> {
            Ok(Candidate {
                report: DeviceReport::onnx_cpu(),
                build: Box::new(build),
            })
        }

        fn no_card() -> CpuReason {
            CpuReason::NoCard("Some GPU is integrated".to_string())
        }

        /// Loads with a warm-up that always passes: the model that won, its
        /// report as text, and the log.
        fn load(candidates: Vec<Listed<'_>>) -> (&'static str, String, Vec<String>) {
            load_warmed(candidates, |_, _| Ok(()))
        }

        fn load_warmed(
            candidates: Vec<Listed<'_>>,
            warm: impl Fn(&&'static str, &DeviceReport) -> Result<()>,
        ) -> (&'static str, String, Vec<String>) {
            let mut won = None;
            let log = logged(|| {
                won = Some(load_on_best("a model", candidates, || Ok("candle"), warm).unwrap());
            });
            let (model, report) = won.unwrap();
            (model, report.to_string(), log)
        }

        #[test]
        fn without_a_candidate_or_an_add_on_candle_runs_as_before() {
            for candidates in [vec![], vec![Err(CpuReason::NoAddon)]] {
                assert_eq!(
                    load(candidates),
                    (
                        "candle",
                        "cpu".to_string(),
                        vec!["INFO a model: running on cpu".to_string()]
                    )
                );
            }
        }

        #[test]
        fn off_runs_on_candle_and_names_who_switched_it_off() {
            for (by, text) in [
                (OffBy::Environment, "cpu (off by CRYSTALLINE_ACCELERATION)"),
                (OffBy::Setting, "cpu (off by embeddings.acceleration)"),
            ] {
                let (model, report, log) = load(vec![Err(CpuReason::Off(by))]);
                assert_eq!((model, report.as_str()), ("candle", text));
                assert_eq!(log, [format!("INFO a model: running on {text}")]);
            }
        }

        #[test]
        fn the_first_candidate_that_works_wins_and_the_rest_is_not_built() {
            let (model, report, log) = load(vec![
                card(|| Ok("card")),
                onnx_cpu(|| panic!("the card already runs it")),
            ]);
            assert_eq!((model, report.as_str()), ("card", "webgpu (Card)"));
            assert_eq!(log, ["INFO a model: running on webgpu (Card)"]);
        }

        #[test]
        fn no_dedicated_card_is_told_without_a_warning() {
            let (model, report, log) = load(vec![Err(no_card()), onnx_cpu(|| Ok("onnx"))]);
            let text = "cpu (onnx runtime; no dedicated card: Some GPU is integrated)";
            assert_eq!((model, report.as_str()), ("onnx", text));
            assert_eq!(log, [format!("INFO a model: running on {text}")]);
        }

        #[test]
        fn a_reason_that_somebody_can_act_on_is_a_warning() {
            for reason in [
                CpuReason::DeveloperMode(DeveloperModeWhy::On),
                CpuReason::DeveloperMode(DeveloperModeWhy::Unknown),
                CpuReason::NotProven("not proven".to_string()),
                CpuReason::BadEnds,
            ] {
                let text = format!("cpu (onnx runtime; {reason})");
                let (model, report, log) = load(vec![Err(reason), onnx_cpu(|| Ok("onnx"))]);
                assert_eq!((model, &report), ("onnx", &text));
                assert_eq!(log, [format!("WARN a model: running on {text}")]);
            }
        }

        #[test]
        fn a_card_that_fails_to_build_leaves_its_reason_on_the_next_candidate() {
            let (model, report, log) = load(vec![
                card(|| error("no memory\nmore")),
                onnx_cpu(|| Ok("onnx")),
            ]);
            let text = "cpu (onnx runtime; fallback: webgpu failed: embedding error: no memory)";
            assert_eq!((model, report.as_str()), ("onnx", text));
            assert_eq!(log, [format!("WARN a model: running on {text}")]);
        }

        #[test]
        fn a_card_that_panics_leaves_its_reason_on_the_next_candidate() {
            let (model, report, _) = load(vec![
                card(|| panic!("device lost\nmore")),
                onnx_cpu(|| Ok("onnx")),
            ]);
            assert_eq!(model, "onnx");
            assert_eq!(
                report,
                "cpu (onnx runtime; fallback: webgpu panicked: device lost)"
            );
        }

        #[test]
        fn a_failed_warm_up_moves_on_with_its_text_and_sees_each_report() {
            let seen = RefCell::new(Vec::new());
            let (model, report, _) = load_warmed(
                vec![card(|| Ok("card")), onnx_cpu(|| Ok("onnx"))],
                |model, report| {
                    seen.borrow_mut().push(format!("{model} on {report}"));
                    match *model {
                        "card" => error("wrong numbers"),
                        _ => Ok(()),
                    }
                },
            );
            assert_eq!(model, "onnx");
            assert_eq!(
                report,
                "cpu (onnx runtime; fallback: webgpu failed: embedding error: wrong numbers)"
            );
            assert_eq!(
                seen.into_inner(),
                ["card on webgpu (Card)", "onnx on cpu (onnx runtime)"]
            );
        }

        #[test]
        fn a_warm_up_can_give_the_reason_itself() {
            let (model, report, _) = load_warmed(
                vec![card(|| Ok("card")), onnx_cpu(|| Ok("onnx"))],
                |model, _| match *model {
                    "card" => Err(IndexError::Device(CpuReason::NotProven(
                        "the model ran on another card".to_string(),
                    ))),
                    _ => Ok(()),
                },
            );
            assert_eq!(model, "onnx");
            assert_eq!(report, "cpu (onnx runtime; the model ran on another card)");
        }

        #[test]
        fn when_every_candidate_fails_candle_wins_with_both_reasons() {
            let (model, report, log) =
                load(vec![card(|| error("first")), onnx_cpu(|| error("second"))]);
            let text = "cpu (fallback: webgpu failed: embedding error: first; \
                        fallback: onnx runtime failed: embedding error: second)";
            assert_eq!((model, report.as_str()), ("candle", text));
            assert_eq!(log, [format!("WARN a model: running on {text}")]);
        }

        /// Both ways of the add-on are out, and candle's own GPU works.
        #[test]
        fn both_reasons_are_logged_before_a_working_gpu() {
            let metal = Ok(Candidate {
                report: DeviceReport::metal(),
                build: Box::new(|| Ok("metal")),
            });
            let (_, report, log) = load(vec![
                Err(CpuReason::BadEnds),
                onnx_cpu(|| error("broken")),
                metal,
            ]);
            assert_eq!(report, "metal");
            assert_eq!(
                log,
                [
                    format!("WARN a model: {}", CpuReason::BadEnds),
                    "WARN a model: fallback: onnx runtime failed: embedding error: broken".into(),
                    "INFO a model: running on metal".into(),
                ]
            );
        }

        #[test]
        fn onnx_runtime_that_fails_later_leaves_the_reason_of_the_card_beside_its_own() {
            for (card, says) in [
                (CpuReason::BadEnds, format!("; {}", CpuReason::BadEnds)),
                (no_card(), String::new()),
            ] {
                let report = DeviceReport {
                    reason: Some(card),
                    ..DeviceReport::onnx_cpu()
                };
                let slot = ModelSlot::new(
                    "onnx runtime that fails later",
                    "onnx",
                    report,
                    IndexError::Embedding,
                    || Ok("candle"),
                );
                slot.inject_runtime_failure(1);
                assert_eq!(slot.run(|model| Ok(*model)).unwrap(), "candle");
                let why = "onnx runtime failed at runtime: embedding error: \
                           injected runtime failure";
                assert_eq!(slot.report().to_string(), format!("cpu ({why}{says})"));
            }
        }

        #[test]
        fn a_failure_is_not_hidden_behind_a_normal_state() {
            for normal in [no_card(), CpuReason::NoAddon] {
                let (model, report, log) = load(vec![Err(normal), onnx_cpu(|| error("broken"))]);
                let text = "cpu (fallback: onnx runtime failed: embedding error: broken)";
                assert_eq!((model, report.as_str()), ("candle", text));
                assert_eq!(log, [format!("WARN a model: running on {text}")]);
            }
        }

        #[test]
        fn a_problem_before_a_working_gpu_is_still_logged() {
            let (_, report, log) = load(vec![
                Err(CpuReason::Fallback("the first way".to_string())),
                card(|| Ok("card")),
            ]);
            assert_eq!(report, "webgpu (Card)");
            assert_eq!(
                log,
                [
                    "WARN a model: fallback: the first way",
                    "INFO a model: running on webgpu (Card)"
                ]
            );
        }

        #[test]
        fn only_a_failure_of_candle_is_an_error() {
            let failed = load_on_best(
                "a model",
                vec![card(|| error("card")), onnx_cpu(|| error("onnx"))],
                || error("corrupt weights"),
                |_, _| Ok(()),
            );
            let why = failed.unwrap_err().to_string();
            assert_eq!(why, "embedding error: corrupt weights");
        }

        /// Two models at once would need twice the memory.
        #[test]
        fn a_failed_model_is_dropped_before_the_next_one_is_built() {
            struct Model(Rc<Cell<bool>>);
            impl Drop for Model {
                fn drop(&mut self) {
                    self.0.set(true);
                }
            }
            let dropped = Rc::new(Cell::new(false));
            let first = dropped.clone();
            let second = dropped.clone();
            let kept = Rc::new(Cell::new(false));
            let candidates = vec![
                Ok(Candidate {
                    report: DeviceReport::webgpu("Card"),
                    build: Box::new(move || Ok(Model(first))),
                }),
                Ok(Candidate {
                    report: DeviceReport::onnx_cpu(),
                    build: Box::new(move || {
                        assert!(second.get(), "the failed model is still there");
                        Ok(Model(kept))
                    }),
                }),
            ];
            let (_, report) = load_on_best(
                "a model",
                candidates,
                || error("candle is not needed"),
                |_, report| match report.kind {
                    DeviceKind::Cpu => Ok(()),
                    _ => error("wrong numbers"),
                },
            )
            .unwrap();
            assert_eq!(report.engine, Engine::OnnxRuntime);
        }

        /// The card and the CPU both need the library and the model's file.
        #[test]
        fn a_reason_that_stops_two_ways_is_one_line() {
            let why = || Err(CpuReason::Fallback("no file".to_string()));
            let log = logged(|| {
                let ways = vec![why(), why()];
                load_on_best("one reason", ways, || Ok("candle"), |_, _| Ok(())).unwrap();
            });
            let line = "WARN one reason: running on cpu (fallback: no file)";
            assert_eq!(log, [line]);
        }

        #[test]
        fn a_remembered_runtime_failure_outlasts_a_failing_onnx_runtime() {
            const WHAT: &str = "a card that failed before onnx runtime did";
            let slot = ModelSlot::new(
                WHAT,
                "card",
                DeviceReport::webgpu("Card"),
                IndexError::Embedding,
                || Ok("candle"),
            );
            slot.run(|model| match *model {
                "card" => error("device lost"),
                other => Ok(other),
            })
            .unwrap();

            let mut won = None;
            let log = logged(|| {
                let candidates = vec![onnx_cpu(|| error("broken"))];
                won = Some(load_on_best(WHAT, candidates, || Ok("candle"), |_, _| Ok(())).unwrap());
            });
            let (model, report) = won.unwrap();
            let why = "webgpu failed at runtime: embedding error: device lost";
            assert_eq!(model, "candle");
            let both =
                format!("cpu ({why}; fallback: onnx runtime failed: embedding error: broken)");
            assert_eq!(report.to_string(), both);
            assert_eq!(report.runtime_failure(), Some(why));
            assert_eq!(log, [format!("WARN {WHAT}: running on {both}")]);
        }

        /// The card fails after a good load: candle takes over at once, and a
        /// later load may use ONNX Runtime on the CPU but not the card.
        #[test]
        fn a_card_that_failed_at_runtime_is_not_tried_again() {
            const WHAT: &str = "a card that failed at runtime";
            let slot = ModelSlot::new(
                WHAT,
                "card",
                DeviceReport::webgpu("Card"),
                IndexError::Embedding,
                || Ok("candle"),
            );
            let used = slot.run(|model| match *model {
                "card" => error("device lost"),
                other => Ok(other),
            });
            assert_eq!(used.unwrap(), "candle");
            let why = "webgpu failed at runtime: embedding error: device lost";
            assert_eq!(slot.report().to_string(), format!("cpu ({why})"));

            let (model, report) = load_on_best(
                WHAT,
                vec![
                    card(|| panic!("the card is not opened again")),
                    onnx_cpu(|| Ok("onnx")),
                ],
                || Ok("candle"),
                |_, _| Ok(()),
            )
            .unwrap();
            assert_eq!(model, "onnx");
            assert_eq!(report.to_string(), format!("cpu (onnx runtime; {why})"));
        }

        /// The GPU model fails in the first call and in every call after its
        /// return.
        #[test]
        fn a_model_with_a_way_back_returns_once_and_no_call_waits_for_it() {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicBool, Ordering};

            use super::super::{Return, failed_at_runtime};

            const WHAT: &str = "a model with a way back";
            let may = Arc::new(AtomicBool::new(false));
            let (go, wait) = std::sync::mpsc::channel();
            let slot = |back| {
                ModelSlot::new(
                    WHAT,
                    "card",
                    DeviceReport::webgpu("Card"),
                    IndexError::Embedding,
                    || Ok("candle"),
                )
                .returning(back)
            };
            let first = slot(Return {
                may: Box::new({
                    let may = may.clone();
                    move || may.load(Ordering::SeqCst)
                }),
                load: Box::new(move || {
                    wait.recv().unwrap();
                    assert_eq!(failed_at_runtime(WHAT), None, "or the load skips the card");
                    Some(("card again", DeviceReport::webgpu("Card")))
                }),
            });
            let fails = |model: &&'static str| match *model {
                "card" => error("device lost"),
                other => Ok(other),
            };
            for allowed in [false, true, true] {
                may.store(allowed, Ordering::SeqCst);
                assert_eq!(first.run(fails).unwrap(), "candle");
                assert_eq!(first.report().kind, DeviceKind::Cpu);
            }
            go.send(()).unwrap();
            let started = std::time::Instant::now();
            while first.report() != DeviceReport::webgpu("Card") {
                assert!(started.elapsed().as_secs() < 30, "no return");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(first.run(fails).unwrap(), "card again");
            let never = |model: &&'static str| match *model {
                "candle" => Ok("candle"),
                _ => error("device lost"),
            };
            for _ in 0..3 {
                assert_eq!(first.run(never).unwrap(), "candle");
            }
            assert!(failed_at_runtime(WHAT).is_some());

            // Once in the process: the next slot of the model gets none.
            let (loads, loaded) = std::sync::mpsc::channel();
            let second = slot(Return {
                may: Box::new(|| true),
                load: Box::new(move || {
                    loads.send(()).unwrap();
                    None
                }),
            });
            for _ in 0..3 {
                assert_eq!(second.run(never).unwrap(), "candle");
            }
            // The load went away without a run.
            assert!(loaded.recv().is_err());
            assert!(failed_at_runtime(WHAT).is_some());
        }

        /// Two calls run on the lost model. The second one fails when the new
        /// one is already there.
        #[test]
        fn a_late_failure_of_the_lost_model_leaves_the_returned_one_alone() {
            use std::sync::atomic::{AtomicUsize, Ordering};
            use std::sync::{Arc, mpsc};

            use super::super::Return;

            let told = Arc::new(AtomicUsize::new(0));
            let count = told.clone();
            let slot = ModelSlot::new(
                "a model that fails late",
                "card",
                DeviceReport::webgpu("Card"),
                IndexError::Embedding,
                || Ok("candle"),
            )
            .returning(Return {
                may: Box::new(|| true),
                load: Box::new(|| Some(("card again", DeviceReport::webgpu("Card")))),
            })
            .losing(move || {
                count.fetch_add(1, Ordering::SeqCst);
            });
            let fails = |model: &&'static str| match *model {
                "card" => error("device lost"),
                other => Ok(other),
            };
            let (started, runs) = mpsc::channel();
            let (go, wait) = mpsc::channel::<()>();
            std::thread::scope(|scope| {
                let slot = &slot;
                let late = scope.spawn(move || {
                    slot.run(|model| {
                        if *model == "card" {
                            started.send(()).unwrap();
                            wait.recv().unwrap();
                        }
                        fails(model)
                    })
                });
                runs.recv().unwrap();
                assert_eq!(slot.run(fails).unwrap(), "candle");
                assert_eq!(slot.run(fails).unwrap(), "candle");
                let since = std::time::Instant::now();
                while slot.report() != DeviceReport::webgpu("Card") {
                    assert!(since.elapsed().as_secs() < 30, "no return");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                go.send(()).unwrap();
                assert_eq!(late.join().unwrap().unwrap(), "card again");
            });
            assert_eq!(slot.report(), DeviceReport::webgpu("Card"));
            assert_eq!(told.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn a_return_that_fails_leaves_the_model_on_the_cpu_with_its_reason() {
            use super::super::{Return, failed_at_runtime};

            const WHAT: &str = "a model whose way back fails";
            let (done, wait) = std::sync::mpsc::channel::<()>();
            let slot = ModelSlot::new(
                WHAT,
                "card",
                DeviceReport::webgpu("Card"),
                IndexError::Embedding,
                || Ok("candle"),
            )
            .returning(Return {
                may: Box::new(|| true),
                load: Box::new(move || {
                    let _done = done;
                    panic!("the driver")
                }),
            });
            let run = || {
                slot.run(|model| match *model {
                    "card" => error("device lost"),
                    other => Ok(other),
                })
            };
            assert_eq!(run().unwrap(), "candle");
            let before = (slot.report(), failed_at_runtime(WHAT));
            assert_eq!(run().unwrap(), "candle");
            // The load is over when its end of the channel is gone.
            assert!(wait.recv().is_err());
            let started = std::time::Instant::now();
            while failed_at_runtime(WHAT).is_none() {
                assert!(started.elapsed().as_secs() < 30, "the reason is lost");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!((slot.report(), failed_at_runtime(WHAT)), before);
        }
    }

    /// What a load writes to the log, word for word. People without the GPU
    /// add-on must see no difference when the loader learns something new.
    #[cfg(feature = "local-embeddings")]
    mod log_lines {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        use candle_core::Device;

        use super::super::DeviceKind;
        use super::super::OffBy;
        use super::super::loader::{Accelerator, load_with};
        use crate::error::IndexError;

        #[derive(Clone, Default)]
        struct Sink(Arc<Mutex<Vec<u8>>>);

        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        /// The lines `load` logs, as "LEVEL text".
        pub(super) fn logged(load: impl FnOnce()) -> Vec<String> {
            let sink = Sink::default();
            let writer = sink.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .without_time()
                .with_target(false)
                .with_writer(move || writer.clone())
                .finish();
            tracing::subscriber::with_default(subscriber, load);
            let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
            text.lines().map(|line| line.trim().to_string()).collect()
        }

        #[test]
        fn a_candle_load_logs_one_line_as_it_always_did() {
            let gpu = || Accelerator::Device(Device::Cpu, DeviceKind::Metal);
            // Each GPU attempt is the first build.
            let load = |accelerator, fails: &str| {
                let builds = std::cell::Cell::new(0);
                logged(|| {
                    load_with(
                        "a model",
                        accelerator,
                        |_| {
                            builds.set(builds.get() + 1);
                            match (builds.get(), fails) {
                                (1, "error") => Err(IndexError::Embedding("no memory\nx".into())),
                                (1, "panic") => panic!("lost\nx"),
                                _ => Ok(()),
                            }
                        },
                        |_| Ok(()),
                    )
                    .unwrap();
                })
            };
            for (accelerator, fails, line) in [
                (Accelerator::None, "", "INFO a model: running on cpu"),
                (
                    Accelerator::Off(OffBy::Environment),
                    "",
                    "INFO a model: running on cpu (off by CRYSTALLINE_ACCELERATION)",
                ),
                (
                    Accelerator::Unusable("no device".to_string()),
                    "",
                    "WARN a model: running on cpu (fallback: no device)",
                ),
                (
                    Accelerator::FailedAtRuntime("metal failed at runtime: x".to_string()),
                    "",
                    "INFO a model: running on cpu (metal failed at runtime: x)",
                ),
                (gpu(), "", "INFO a model: running on metal"),
                (
                    gpu(),
                    "error",
                    "WARN a model: running on cpu (fallback: metal failed: embedding error: no memory)",
                ),
                (
                    gpu(),
                    "panic",
                    "WARN a model: running on cpu (fallback: metal panicked: lost)",
                ),
            ] {
                assert_eq!(load(accelerator, fails), [line]);
            }
        }
    }

    /// The runtime fallback, with a stub model whose "GPU" instance fails on
    /// demand: no GPU needed, so it runs on Linux CI as well.
    #[cfg(feature = "local-embeddings")]
    mod runtime {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};

        use candle_core::Device;

        use super::super::loader::{Accelerator, load_with};
        use super::super::{CpuReason, DeviceKind, DeviceReport, ModelSlot};
        use crate::error::{IndexError, Result};

        /// What the stub's two instances count and how the GPU one fails.
        #[derive(Default)]
        struct Counts {
            gpu_calls: AtomicUsize,
            cpu_calls: AtomicUsize,
            rebuilds: AtomicUsize,
        }

        struct Stub {
            gpu: bool,
            counts: Arc<Counts>,
        }

        impl Stub {
            /// The doubled input, counted per device.
            fn double(&self, x: u32) -> u32 {
                let calls = if self.gpu {
                    &self.counts.gpu_calls
                } else {
                    &self.counts.cpu_calls
                };
                calls.fetch_add(1, Ordering::SeqCst);
                x * 2
            }
        }

        /// A slot holding the GPU instance, rebuilding a CPU one. Each test
        /// names its own model, because a runtime failure is remembered by
        /// name for the whole process.
        fn gpu_slot(what: &'static str, counts: &Arc<Counts>) -> ModelSlot<Stub> {
            let rebuild_counts = counts.clone();
            ModelSlot::new(
                what,
                Stub {
                    gpu: true,
                    counts: counts.clone(),
                },
                DeviceReport::metal(),
                IndexError::Embedding,
                move || {
                    rebuild_counts.rebuilds.fetch_add(1, Ordering::SeqCst);
                    Ok(Stub {
                        gpu: false,
                        counts: rebuild_counts.clone(),
                    })
                },
            )
        }

        /// Fails on the GPU instance with a two-line error, works on the CPU.
        fn gpu_breaks(stub: &Stub, x: u32) -> Result<u32> {
            let out = stub.double(x);
            if stub.gpu {
                Err(IndexError::Embedding(
                    "inference: command buffer error\ndetail".into(),
                ))
            } else {
                Ok(out)
            }
        }

        #[test]
        fn no_failure_means_no_change() {
            let counts = Arc::new(Counts::default());
            let slot = gpu_slot("no failure means no change", &counts);
            for x in 0..5 {
                assert_eq!(slot.run(|m| Ok(m.double(x))).unwrap(), x * 2);
            }
            assert_eq!(slot.report(), DeviceReport::metal());
            assert_eq!(counts.gpu_calls.load(Ordering::SeqCst), 5);
            assert_eq!(counts.rebuilds.load(Ordering::SeqCst), 0);
        }

        #[test]
        fn a_gpu_error_moves_the_model_to_the_cpu_and_retries_there() {
            let counts = Arc::new(Counts::default());
            let slot = gpu_slot(
                "a gpu error moves the model to the cpu and retries there",
                &counts,
            );
            assert_eq!(slot.run(|m| gpu_breaks(m, 21)).unwrap(), 42, "retried");
            let report = slot.report();
            assert_eq!(report.kind, DeviceKind::Cpu);
            let reason = report.runtime_failure().unwrap();
            assert_eq!(
                reason,
                "metal failed at runtime: embedding error: inference: command buffer error"
            );
            assert_eq!(
                report.to_string(),
                format!("cpu ({reason})"),
                "status shows the runtime reason"
            );
            assert_eq!(report.fallback(), None, "not a load-time fallback");

            // Nothing calls the GPU again.
            assert_eq!(slot.run(|m| gpu_breaks(m, 5)).unwrap(), 10);
            assert_eq!(counts.gpu_calls.load(Ordering::SeqCst), 1);
            assert_eq!(counts.cpu_calls.load(Ordering::SeqCst), 2);
            assert_eq!(counts.rebuilds.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn a_gpu_panic_moves_the_model_to_the_cpu() {
            let counts = Arc::new(Counts::default());
            let slot = gpu_slot("a gpu panic moves the model to the cpu", &counts);
            let out = slot
                .run(|m| {
                    if m.gpu {
                        panic!("called `Result::unwrap()` on an `Err` value\nmore");
                    }
                    Ok(m.double(4))
                })
                .unwrap();
            assert_eq!(out, 8);
            let reason = slot.report().runtime_failure().unwrap().to_string();
            assert!(
                reason.starts_with("metal panicked at runtime: "),
                "{reason}"
            );
            assert!(reason.contains("unwrap()"), "{reason}");
            assert!(!reason.contains('\n'), "one line: {reason}");
        }

        #[test]
        fn an_injected_failure_reaches_the_fallback_without_touching_the_model() {
            let counts = Arc::new(Counts::default());
            let slot = gpu_slot(
                "an injected failure reaches the fallback without touching the model",
                &counts,
            );
            slot.inject_runtime_failure(1);
            assert_eq!(slot.run(|m| Ok(m.double(3))).unwrap(), 6);
            assert_eq!(counts.gpu_calls.load(Ordering::SeqCst), 0);
            assert_eq!(counts.cpu_calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                slot.report().to_string(),
                "cpu (metal failed at runtime: embedding error: injected runtime failure)"
            );
        }

        #[test]
        fn a_model_on_the_cpu_returns_its_error_and_never_rebuilds() {
            let counts = Arc::new(Counts::default());
            let slot = ModelSlot::new(
                "cpu model",
                Stub {
                    gpu: false,
                    counts: counts.clone(),
                },
                DeviceReport::cpu(),
                IndexError::Embedding,
                || panic!("a CPU model is never rebuilt"),
            );
            slot.inject_runtime_failure(5);
            assert_eq!(
                slot.run(|m| Ok(m.double(1))).unwrap(),
                2,
                "injection ignored"
            );
            let err = slot
                .run(|_| Err::<u32, _>(IndexError::Embedding("tokenizing: bad".into())))
                .unwrap_err();
            assert!(err.to_string().contains("tokenizing: bad"), "{err}");
            assert_eq!(slot.report(), DeviceReport::cpu());
        }

        #[test]
        fn a_failed_cpu_rebuild_errors_clearly_and_the_gpu_stays_given_up() {
            let counts = Arc::new(Counts::default());
            let attempts = Arc::new(AtomicUsize::new(0));
            let (rebuild_counts, rebuild_attempts) = (counts.clone(), attempts.clone());
            let slot = ModelSlot::new(
                "failing rebuild model",
                Stub {
                    gpu: true,
                    counts: counts.clone(),
                },
                DeviceReport::metal(),
                IndexError::Embedding,
                move || {
                    if rebuild_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        Err(IndexError::Embedding("loading weights: gone".into()))
                    } else {
                        Ok(Stub {
                            gpu: false,
                            counts: rebuild_counts.clone(),
                        })
                    }
                },
            );
            let err = slot.run(|m| gpu_breaks(m, 1)).unwrap_err().to_string();
            assert!(err.contains("could not be loaded on the cpu"), "{err}");
            assert!(err.contains("loading weights: gone"), "{err}");
            assert_eq!(slot.report().kind, DeviceKind::Cpu);

            // The next call tries the rebuild again, never the GPU.
            assert_eq!(slot.run(|m| gpu_breaks(m, 2)).unwrap(), 4);
            assert_eq!(counts.gpu_calls.load(Ordering::SeqCst), 1);
            assert_eq!(attempts.load(Ordering::SeqCst), 2);
            assert!(matches!(slot.report().reason, Some(CpuReason::Runtime(_))));
        }

        /// Every request is in flight on the GPU when it fails: one rebuild,
        /// every request answered on the CPU, no hang.
        #[test]
        fn concurrent_failures_cause_exactly_one_rebuild() {
            const REQUESTS: usize = 8;
            let counts = Arc::new(Counts::default());
            let slot = Arc::new(gpu_slot(
                "concurrent failures cause exactly one rebuild",
                &counts,
            ));
            let barrier = Arc::new(Barrier::new(REQUESTS));
            let handles: Vec<_> = (0..REQUESTS as u32)
                .map(|x| {
                    let (slot, barrier) = (slot.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        slot.run(|m| {
                            if m.gpu {
                                // All requests hold the GPU model before any
                                // of them fails.
                                barrier.wait();
                            }
                            gpu_breaks(m, x)
                        })
                    })
                })
                .collect();
            let mut answers: Vec<u32> = handles
                .into_iter()
                .map(|h| h.join().unwrap().unwrap())
                .collect();
            answers.sort_unstable();
            let want: Vec<u32> = (0..REQUESTS as u32).map(|x| x * 2).collect();
            assert_eq!(answers, want);
            assert_eq!(counts.rebuilds.load(Ordering::SeqCst), 1, "one reload");
            assert_eq!(counts.gpu_calls.load(Ordering::SeqCst), REQUESTS);
            assert_eq!(counts.cpu_calls.load(Ordering::SeqCst), REQUESTS);
            assert_eq!(slot.report().kind, DeviceKind::Cpu);
        }

        /// A model dropped and loaded again later in the process (the
        /// contradiction model after its idle drop) stays on the CPU with the
        /// runtime reason; the GPU is never tried. Another model is not
        /// affected.
        #[test]
        fn a_reload_after_a_runtime_failure_stays_on_the_cpu() {
            const WHAT: &str = "reloaded model";
            let counts = Arc::new(Counts::default());
            let slot = gpu_slot(WHAT, &counts);
            slot.run(|m| gpu_breaks(m, 1)).unwrap();
            let failed = slot.report();
            drop(slot);

            let gpu = Accelerator::Device(Device::Cpu, DeviceKind::Metal);
            let (model, report) = load_with(
                WHAT,
                gpu,
                |device| {
                    assert!(matches!(device, Device::Cpu));
                    Ok(7u8)
                },
                |_| panic!("the GPU is never tried, so nothing is warmed up"),
            )
            .unwrap();
            assert_eq!(model, 7);
            assert_eq!(report, failed, "the same report after the reload");
            assert!(report.runtime_failure().is_some(), "{report}");

            let (_, other) = load_with(
                "another model",
                Accelerator::Device(Device::Cpu, DeviceKind::Metal),
                |_| Ok(()),
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(
                other,
                DeviceReport::metal(),
                "the other model keeps its device"
            );
        }
    }
}
