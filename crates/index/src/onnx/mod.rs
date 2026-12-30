//! ONNX Runtime from the optional GPU add-on for Windows x64.
//!
//! The add-on's DLLs are loaded into this process, and one of them can end
//! it. So everything that must hold before a DLL is loaded, and before a
//! card is used, is decided first, and every doubt means the CPU.
//!
//! [`guard`] and [`card`] hold the decisions as plain functions, which are
//! built and tested on every platform. `win` reads the facts, and `runtime`
//! is the one place that loads the DLLs. `gpu` is the one gate in front of a
//! graphics card, and `session` the one place that makes a session. A card
//! keeps a model only after `parity` found the right numbers and [`proof`]
//! the right card.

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
