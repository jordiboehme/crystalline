//! The ways of a model through the add-on, the same for every model: to the
//! graphics card, and to ONNX Runtime on the CPU.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use super::gpu::{AddOn, CardGate, Checked, Gate, TokenModel};
use crate::device::{
    Candidate, CpuReason, DeviceReport, OffBy, failed_at_runtime, failed_on_onnx_cpu, one_line,
    panic_text, remember_onnx_cpu_failure,
};
use crate::error::IndexError;

/// What a model asks for on its way to the card.
pub(crate) struct Wanted<'a, F> {
    /// The name it loads under.
    pub(crate) what: &'a str,
    /// The video memory the card must have, in megabytes.
    pub(crate) need_mb: u64,
    /// Finds its file and reads it to check it. Asked only when the gate is
    /// open.
    pub(crate) file: F,
}

/// The model on the graphics card, for the list of
/// [`load_on_best`](crate::device::load_on_best), or why there is no way to
/// it. Nothing for a model that gave up the card earlier in this process: the
/// loader would skip the card, so it does not even ask.
///
/// Loads the add-on, asks `gate`, reads the model's file, and passes the gate
/// for good, where it asks again for what can have changed. The file is
/// large, so it is read only when the gate is open, and with no hold on the
/// gate, so that another model can load in that time. Downloads nothing:
/// `crystalline gpu install` brings the file. `check` gets the session and
/// compares what it gives with the reference.
///
/// The candidate holds the open gate until its build ended, which includes
/// the check, or until it is dropped.
///
/// A panic is a reason too. Out of here it would read as a corrupt cache, and
/// the model would be deleted and downloaded again.
pub(crate) fn candidate<'a, T>(
    wanted: Wanted<'a, impl FnOnce() -> Result<PathBuf, CpuReason>>,
    addon: impl FnOnce() -> Result<&'a dyn AddOn, CpuReason>,
    gate: &'a Gate,
    check: impl FnOnce(Box<dyn TokenModel>) -> Result<Checked<T>, IndexError> + 'a,
) -> Option<Result<Candidate<'a, T>, CpuReason>> {
    if failed_at_runtime(wanted.what).is_some() {
        return None;
    }
    let find = AssertUnwindSafe(|| find(wanted, addon, gate, check));
    Some(catch_unwind(find).unwrap_or_else(|payload| {
        Err(CpuReason::Fallback(format!(
            "looking for the graphics card panicked: {}",
            panic_text(payload.as_ref())
        )))
    }))
}

/// The add-on from `load` in the daemon. Every other process gets the reason
/// why not, and `load` is not asked. `there` says whether this version's
/// add-on has a folder.
pub(crate) fn only_in_the_daemon<T>(
    is_the_daemon: bool,
    off: Option<OffBy>,
    there: impl FnOnce() -> bool,
    load: impl FnOnce() -> Result<T, CpuReason>,
) -> Result<T, CpuReason> {
    match off {
        _ if is_the_daemon => load(),
        Some(by) => Err(CpuReason::Off(by)),
        None if there() => Err(CpuReason::OnlyDaemon),
        None => Err(CpuReason::NoAddon),
    }
}

/// The add-on, asked once for every way of a model. A panic is a reason, as
/// in [`candidate`].
pub(crate) fn asked<'a>(
    addon: impl FnOnce() -> Result<&'a dyn AddOn, CpuReason>,
) -> Result<&'a dyn AddOn, CpuReason> {
    catch_unwind(AssertUnwindSafe(addon)).unwrap_or_else(|payload| {
        Err(CpuReason::Fallback(format!(
            "looking for the add-on panicked: {}",
            panic_text(payload.as_ref())
        )))
    })
}

/// The model through ONNX Runtime on the CPU, or why there is no way to it.
/// Nothing in a process that is not the daemon: most commands embed one short
/// text, and reading the add-on and the model's file to check them takes
/// longer than candle needs for all of it. `reindex --embed` and `sync --embed`
/// pay for that when no daemon runs: they embed a whole index with candle.
///
/// It needs no gate and no note, because it loads no graphics plug-in. `file`
/// is asked when the model is built, so not when the card works. A session
/// that fails, panics or gives wrong numbers keeps the model off this way
/// until the process ends. A missing file does not: that says nothing about
/// the way.
pub(crate) fn on_cpu<'a, T>(
    what: &'a str,
    addon: Result<&'a dyn AddOn, CpuReason>,
    file: impl FnOnce() -> Result<PathBuf, CpuReason> + 'a,
    check: impl FnOnce(Box<dyn TokenModel>) -> Result<Checked<T>, IndexError> + 'a,
) -> Option<Result<Candidate<'a, T>, CpuReason>> {
    let addon = match addon {
        Ok(addon) => addon,
        Err(reason) => return Some(Err(reason)),
    };
    if !addon.is_the_daemon() {
        return None;
    }
    let build = move || {
        if let Some(why) = failed_on_onnx_cpu(what) {
            return Err(IndexError::Device(CpuReason::Runtime(why)));
        }
        let file = file().map_err(IndexError::Device)?;
        let run = AssertUnwindSafe(|| {
            let failed = |why: &str| format!("onnx runtime failed: {}", one_line(why));
            let session = addon.on_cpu(&file).map_err(|why| failed(&why))?;
            let checked = check(session).map_err(|error| failed(&error.to_string()))?;
            tracing::info!(
                "{what}: onnx runtime passed the check on the cpu, largest difference {:.1e}",
                checked.difference
            );
            match checked.wrong {
                Some(wrong) => Err(wrong),
                None => Ok(checked.model),
            }
        });
        let loaded = catch_unwind(run).unwrap_or_else(|payload| {
            Err(format!(
                "onnx runtime panicked: {}",
                panic_text(payload.as_ref())
            ))
        });
        loaded.map_err(|why| {
            remember_onnx_cpu_failure(what, &why);
            IndexError::Device(CpuReason::Fallback(why))
        })
    };
    Some(Ok(Candidate {
        report: DeviceReport::onnx_cpu(),
        build: Box::new(build),
    }))
}

fn find<'a, T>(
    wanted: Wanted<'a, impl FnOnce() -> Result<PathBuf, CpuReason>>,
    addon: impl FnOnce() -> Result<&'a dyn AddOn, CpuReason>,
    gate: &'a Gate,
    check: impl FnOnce(Box<dyn TokenModel>) -> Result<Checked<T>, IndexError> + 'a,
) -> Result<Candidate<'a, T>, CpuReason> {
    let Wanted {
        what,
        need_mb,
        file,
    } = wanted;
    let addon = addon()?;
    let pass = || match gate.open(addon, need_mb) {
        CardGate::Open(open) => Ok(open),
        CardGate::Closed(reason) => Err(reason),
    };
    drop(pass()?);
    let file = file()?;
    let open = pass()?.ask_again(addon)?;
    Ok(Candidate {
        report: DeviceReport::webgpu(open.card.name.clone()),
        build: Box::new(move || {
            open.load(addon, what, &file, check)
                .map_err(IndexError::Device)
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_gets_its_reason_before_anything_looks_into_the_add_on() {
        let ask = |off, there: bool| {
            let load = || -> Result<(), CpuReason> { panic!("this is not the daemon") };
            only_in_the_daemon(false, off, || there, load)
        };
        assert_eq!(ask(None, true), Err(CpuReason::OnlyDaemon));
        assert_eq!(ask(None, false), Err(CpuReason::NoAddon));
        let off = OffBy::Setting;
        assert_eq!(ask(Some(off), true), Err(CpuReason::Off(off)));
        let daemon = only_in_the_daemon(true, None, || panic!("the load looks"), || Ok(7));
        assert_eq!(daemon, Ok(7));
    }
}
