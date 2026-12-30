//! ONNX Runtime from the optional GPU add-on for Windows x64.
//!
//! The add-on's DLLs are loaded into this process, and one of them can end
//! it. So everything that must hold before a DLL is loaded, and before a
//! card is used, is decided first, and every doubt means the CPU.
//!
//! [`guard`] and [`card`] hold the decisions as plain functions, which are
//! built and tested on every platform.

pub mod card;
pub mod guard;
