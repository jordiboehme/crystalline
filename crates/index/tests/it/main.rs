//! One test binary for index's integration suites.
//!
//! Each module below was a test binary of its own, unchanged, so a test is
//! named `<module>::<test>` and an edit to the index relinks one binary here
//! instead of eighteen. `embed_model` and `nli_model` keep their own
//! `#![cfg(feature = "local-embeddings")]`, which gates the module now.

mod automation;
mod connect_boundary;
mod contradictions;
mod covered;
mod db_metrics;
mod disclosures;
mod dismissal;
mod embed;
mod embed_model;
mod idle_sync;
mod lead_vectors;
mod nli_model;
#[cfg(all(
    windows,
    target_arch = "x86_64",
    feature = "testing",
    feature = "local-embeddings"
))]
mod onnx_card;
#[cfg(all(
    windows,
    target_arch = "x86_64",
    feature = "testing",
    feature = "local-embeddings"
))]
mod onnx_cpu;
mod onnx_guards;
#[cfg(all(
    windows,
    target_arch = "x86_64",
    feature = "testing",
    feature = "local-embeddings"
))]
mod onnx_models;
#[cfg(all(
    windows,
    target_arch = "x86_64",
    feature = "testing",
    feature = "local-embeddings"
))]
mod onnx_runner;
#[cfg(all(windows, target_arch = "x86_64", feature = "testing"))]
mod onnx_runtime;
#[cfg(all(
    windows,
    target_arch = "x86_64",
    feature = "testing",
    feature = "local-embeddings"
))]
mod onnx_telemetry;
mod perf;
mod perf_meta;
#[cfg(feature = "postgres")]
mod pg;
mod plans;
mod read_connections;
mod reconcile;
mod recovery;
mod reflection_search;
mod reindex;
mod relative_links;
mod reparse;
mod retired;
mod salience;
mod semantic_split;
mod store;
mod sync_phases;
mod sync_slabs;
mod sync_targeted;
#[cfg(feature = "postgres")]
mod text_search_pg;
mod transactions;
mod turso_only;
