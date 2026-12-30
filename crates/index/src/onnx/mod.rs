//! ONNX Runtime from the optional GPU add-on for Windows x64.
//!
//! The add-on's DLLs are loaded into this process, and one of them can end
//! it. So everything that must hold before a DLL is loaded, and before a
//! card is used, is decided first, and every doubt means the CPU.
//!
//! [`guard`] and [`card`] hold the decisions as plain functions, which are
//! built and tested on every platform. `win` reads the facts, and `runtime`
//! is the one place that loads the DLLs.

pub mod card;
pub mod guard;
#[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
mod meta;
#[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
pub mod runtime;
#[cfg(windows)]
pub mod win;
