//! One test binary for core's integration suites.
//!
//! Each module below was a test binary of its own. The files are unchanged
//! apart from reaching the shared helpers as `crate::common`, so a test is
//! named `<module>::<test>` and an edit to core relinks one binary here
//! instead of fifteen.

mod common;

mod addon;
mod addon_pins;
mod address;
mod asset_ref_corpus;
mod base_routes;
mod config;
mod conventional_corpus;
mod editing;
mod linked;
mod manifest;
mod names;
mod orchestrate;
mod provision;
mod reconcile;
mod reflection_asset_corpus;
mod roundtrip;
mod schema;
mod skill_golden;
mod structure;
mod test_folders;
mod time_boundary;
mod translate;
mod verify_smoke;
