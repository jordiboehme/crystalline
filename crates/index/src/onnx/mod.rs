//! ONNX Runtime from the optional GPU add-on for Windows x64.
//!
//! The add-on's DLLs are loaded into this process, and one of them can end
//! it. So everything that must hold before a DLL is loaded, and before a
//! card is used, is decided first, and every doubt means the CPU.
//!
//! [`guard`] and [`card`] hold the decisions as plain functions, which are
//! built and tested on every platform. `win` reads the facts, and `runtime`
//! is the one place that loads the DLLs. `gpu` is the one gate in front of a
//! graphics card, `candidate` holds the two ways of a model, through that gate
//! and to the CPU, and `session` is the one place that makes a session.
//! `turns` lets a search go before the contradiction check. ONNX Runtime keeps
//! a model only after `parity` found the right numbers, and a card only after
//! [`proof`] found the right one.
//!
//! The way to the CPU loads the library alone. What can end the process is
//! the graphics plug-in, so nothing that closes the gate closes this way.

use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)
))]
pub(crate) mod candidate;
pub mod card;
#[cfg(all(
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)
))]
pub(crate) mod gpu;
pub mod guard;
#[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
mod meta;
#[cfg(all(
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)
))]
pub(crate) mod parity;
pub mod proof;
#[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
pub mod runtime;
#[cfg(all(
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
))]
pub(crate) mod session;
#[cfg(all(
    feature = "testing",
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
))]
pub mod testing;
#[cfg(all(
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)
))]
pub(crate) mod turns;
#[cfg(windows)]
pub mod win;

/// What the last load of each model on the graphics card measured in this
/// process, also when the card was not kept.
#[cfg(all(
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
))]
pub fn card_checks() -> Vec<proof::CardCheck> {
    gpu::CARD_GATE.checks()
}

/// Whether [`allow_card`] was called.
static CARD_ALLOWED: AtomicBool = AtomicBool::new(false);

/// Lets this process use the graphics card. Only the daemon calls it, before
/// it loads a model, and it calls [`leave_card`] when it stops.
///
/// The card's driver can end the process, so a note on disk says that a model
/// is on the card, and one that is still open at the next start counts as a
/// bad end. That works for one process only, which must not be a command that
/// somebody stops with Ctrl-C.
pub fn allow_card() {
    CARD_ALLOWED.store(true, Ordering::Relaxed);
    // A test of a real daemon has no card. This opens the note as a model on
    // the card would. For tests only, so no document names it.
    #[cfg(all(
        debug_assertions,
        feature = "local-embeddings",
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
    ))]
    if std::env::var("CRYSTALLINE_TEST_GPU_NOTE").is_ok_and(|value| value == "1")
        && let Ok(folder) = crystalline_core::config::state_dir()
    {
        gpu::CARD_GATE.hold_for_a_test(&folder);
    }
}

/// Says that this process ends in good order, whatever is still on the card.
/// No model gets on the card after it. Does nothing in a process that has
/// none there.
pub fn leave_card() {
    #[cfg(all(
        feature = "local-embeddings",
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
    ))]
    gpu::CARD_GATE.leave();
}

/// The daemon calls this every few minutes. After a day on a proven card the
/// earlier bad ends are forgotten.
pub fn check_card_health() {
    #[cfg(all(
        feature = "local-embeddings",
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
    ))]
    gpu::CARD_GATE.healthy(std::time::Instant::now());
}

/// Removes the add-ons of other versions, once this one runs a model. Best effort: a folder that is in use stays for the next start.
#[cfg(all(
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
))]
pub(crate) fn remove_older_add_ons() {
    let left = crystalline_core::config::state_dir()
        .map_err(|e| e.to_string())
        .and_then(|dir| {
            crystalline_core::addon::remove_other_versions(&dir).map_err(|e| e.to_string())
        });
    match left {
        Ok(left) if left.is_empty() => {}
        Ok(left) => tracing::debug!("older GPU add-ons are still in use: {}", left.join(", ")),
        Err(e) => tracing::debug!("older GPU add-ons could not be removed: {e}"),
    }
}

/// Whether a `RUST_LOG` text asks for the log of ONNX Runtime by its name,
/// as in `ort=debug`. A general `debug` does not: the library then writes
/// many lines for each run of a model.
pub fn names_the_library_log(rust_log: &str) -> bool {
    rust_log
        .split(',')
        .any(|part| part.split('=').next().unwrap_or_default().trim() == "ort")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_librarys_own_name_asks_for_its_log() {
        for filter in ["ort=debug", "ort", "warn,ort=trace", "debug, ort=debug"] {
            assert!(names_the_library_log(filter), "{filter}");
        }
        for filter in [
            "",
            "debug",
            "trace",
            "support=debug",
            "orth=debug",
            "x[ort]=debug",
        ] {
            assert!(!names_the_library_log(filter), "{filter}");
        }
    }
}
