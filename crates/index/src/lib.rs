//! `crystalline-index` is the derived, disposable index built from Engram files
//! on disk. It holds the backend-agnostic [`Store`] trait, the Turso-backed
//! implementation, the sync engine that keeps the index in step with the files,
//! the search planner and the embedding pipeline (chunking, the provider trait,
//! local candle and remote OpenAI-compatible providers, and semantic and hybrid
//! search).
//!
//! The local candle provider lives behind the `local-embeddings` feature (on by
//! default). A `--no-default-features` build drops candle entirely and keeps the
//! chunker, the remote provider and text search; asking for a local provider on
//! such a build is an [`IndexError::Unsupported`].
//!
//! Files are the source of truth and the index is fully rebuildable, so a
//! corrupt or stale index is never a data-loss risk: [`Store::wipe`] followed by
//! a resync (the `reindex --wipe` path) recreates it from disk, and the ordinary
//! `reindex --full` re-reads every file without destroying anything first.

// A failed print is a panic, and these crates run in the daemon: use
// `crystalline_core::say_err!` or a log line.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod addon_facts;
mod alias;
pub mod device;
pub mod embed;
mod error;
mod factory;
#[cfg(feature = "local-embeddings")]
mod heal;
mod hosting;
#[cfg(feature = "local-embeddings")]
mod hub;
pub mod nli;
pub mod onnx;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod rank;
pub mod reader;
pub mod reflection;
pub mod reparse;
mod snippet;
mod store;
mod store_lock;
pub mod sweep;
mod sync;
pub mod turso;
pub mod vocab;

pub use alias::AliasMap;
pub use device::{
    ACCELERATION_ENV, CpuReason, DeveloperModeWhy, DeviceKind, DeviceReport, Engine, OffBy,
};
pub use embed::{
    AddOnModel, Architecture, ChunkParams, EMBED_PAGE_SIZE, EmbedErrorKind, EmbedReport,
    EmbeddingProvider, LocalModel, ModelDownload, OnnxFile, OnnxFileCheck, OnnxFileState,
    OnnxFilesLock, SnapshotChoice, cached_model_dirs, check_onnx_file, choose_snapshot,
    chunk_engram, chunk_reflection, configured_model_id, download_local_model, download_onnx_file,
    hub_dir_name, local_model, lock_onnx_files, lookup_local_model, older_snapshot_warning,
    onnx_files_in_cache, order_jobs_for_batching, provider_from_config, prune_model_cache,
    remove_onnx_file, remove_stale_model_lock_dirs, replace_onnx_file, retire_older_snapshots,
    run_embedding_pass, run_embedding_pass_with_page, settle_new_files, stale_model_lock_dirs,
    update_local_model,
};
/// The size of the write pool, for the tests that fill it.
#[cfg(feature = "postgres")]
#[doc(hidden)]
pub use error::WRITE_POOL_SIZE;
pub use error::{IndexError, Result, SCHEMA_TOO_NEW_OPENING, is_schema_too_new_text};
#[cfg(feature = "postgres")]
pub use factory::open_store_with;
pub use factory::{open_store, store_key, store_location};
pub use hosting::{
    ACCEPT_DISK_NEEDS_DOMAIN, Claimed, HostLease, MAX_ENV_SECS, claim_host_marking_moves,
    claim_window, give_back, held_claim, instance_label, stale_secs,
};
pub use reparse::{Reparse, ReparseStore, Reparsed};
/// Reachable for the hot-statement registry, as the statement builders below are.
#[doc(hidden)]
pub use store::DOMAINS_WITH_MANIFEST_SQL;
pub use store::{
    AssetTable, AttachmentRow, AutomationLease, AutomationRun, BrowseLevel, ChunkJob,
    ChunkModelCount, ChunkTable, CitedEngram, ContentMention, ContradictionRow, CoverageGroup,
    DEFAULT_RETIRED_WEIGHT, DEFAULT_SALIENCE_WEIGHT, DerivedRow, DomainHost, DomainId, DomainKind,
    DomainLookup, DomainStats, DueKey, EdgeKind, EmbeddingCoverage, EmbeddingRow, EngramDescriptor,
    EngramId, EngramRecord, EngramSummary, FileStamp, FilterOp, FtsMode, GraphEdge, GraphNode,
    GraphSlice, HitKind, HostClaim, HostMove, InboundHit, InboundPage, InboundQuery, InboundRef,
    LEXICAL_CANDIDATE_CAP, LINKS_TO, LeadVector, LeaseClaim, LeaseHolder, MetadataFilter,
    NamedCount, NewChunk, NewReflectionChunk, OBSERVATION_VECTOR_CHUNK, ObservationVector,
    OnlyElsewhere, OutboundRef, Page, PathChecksum, RETIRED_STATUSES, ReadStore, RebuildKind,
    RecentFilter, ReflectionCovered, ReflectionDismissal, ReflectionReconcile, ReflectionRow,
    ReflectionStamp, ScoredPair, SearchHit, SearchMode, SearchOrder, SearchQuery, SectionVector,
    Store, StoreInfo, StoredEngram, TagAlias, TagCount, Tx, Vocabulary, WorkClaim, WrittenPath,
    is_current_status, is_retired_status, lookup_in_domain, merge_vocabularies,
    parse_metadata_filters, retired_factor, salience_prior,
};
/// The raw transaction verbs' key and the test escape hatch beside
/// [`Tx::leave_open`]; nothing outside this crate can make a key.
#[doc(hidden)]
pub use store::{TxKey, roll_back_left_open};
/// The shared statement builders, reachable from `tests/it/plans.rs` and from
/// nothing else.
///
/// `mod store` is private, and the hot-statement registry lives in an
/// integration test, which is a separate crate: without this block the registry
/// would have to hold a second copy of each statement, and a registry holding a
/// copy is a registry that can be right about SQL nobody runs. `#[doc(hidden)]`
/// rather than a `test-internals` feature, so the registry compiles against the
/// same crate the binary ships rather than against a variant of it.
///
/// `reference_match` is not here and needs nothing: it is reached through
/// `resolve_pending_sql`, which is the statement the registry names, and its
/// own argument type is crate-private.
#[doc(hidden)]
pub use store::{
    count_references_to_sql, link_frontier_sql, meta_value_match_sql, meta_value_union_sql,
    referencing_domains_sql, relation_frontier_sql, reset_spelled_references_sql,
    resolve_pending_probe_sql, resolve_pending_sql, resolve_references_to_sql,
    resolve_spelled_references_sql, spelled_references_sql, unbind_shadowed_by_title_sql,
};
pub use store_lock::{StoreGuard, StoreLock};
pub use sweep::{
    AckCounts, AckEntry, Class, EngramFacts, FactObservation, Family, Finding, MIN_CONTENT_LINES,
    RULES, RuleInfo, SHARE_STALE_DAYS, ShareFacts, SpelledRef, SweepInput, SweepOptions,
    SweepReport, UnresolvedRef, content_line_count, detect, in_own_folder, in_scoped_folder,
    is_pair_scoped, rank, rule_info,
};
pub use sync::{
    DomainScan, NoReindexHooks, PathChange, PathChangeKind, ReflectionPathChange,
    ReflectionPathKind, ReflectionWalk, ReindexHooks, SYNC_STAMP_REFRESH, SyncReport, apply_scan,
    apply_scan_with_slab, forget_unreadable, pending_engrams, reflection_effective,
    reflection_files_on_disk, reflection_mode, refresh_tag_aliases, reindex_domains,
    resolve_forward_refs, scan_domain, scan_paths, sync_domain, sync_domain_with,
};
pub use turso::TursoStore;
pub use vocab::{TagCluster, tag_clusters, tag_clusters_with_aliases};

#[cfg(feature = "postgres")]
pub use postgres::{PostgresStore, ScratchSchema};

/// The environment variable the Xet client (hf-xet, under hf-hub's model
/// download) reads to decide whether it reports transfer telemetry, and the
/// value that turns the reports off.
///
/// hf-xet 1.7.0 sends, by default, a summary of every upload and download to
/// the Xet storage server, with the access token. hf-hub builds its Xet session
/// from `XetConfig::new()`, which reads this variable each time a session is
/// built, and offers no way to hand it a configuration of its own, so the
/// environment is the only switch there is.
pub const XET_TELEMETRY_ENV: (&str, &str) = ("HF_XET_TELEMETRY_ENABLED", "false");

/// Turns the Xet client's download telemetry off for this process and every
/// process it starts, whatever the variable held before.
///
/// Set unconditionally: an explicit `HF_XET_TELEMETRY_ENABLED=true` in the
/// user's environment is overwritten, because Crystalline never sends these
/// reports. The binary calls it first thing in `main`.
///
/// # Safety
///
/// It writes the process environment, so no other thread may read or write the
/// environment at the same time: call it while the process is still
/// single-threaded, before any runtime or thread starts.
pub unsafe fn keep_xet_telemetry_off() {
    let (name, value) = XET_TELEMETRY_ENV;
    // SAFETY: the caller guarantees that no other thread touches the
    // environment while this runs (the contract above).
    unsafe { std::env::set_var(name, value) };
}

/// Encode bytes as lowercase hexadecimal into a pre-sized string. The shared
/// SHA-256 formatter for the whole crate: chunk fingerprints, file checksums and
/// the service crate's content hashing all route through it so the digest text is
/// identical everywhere.
pub fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod hex_tests {
    use super::hex_lower;

    #[test]
    fn hex_lower_encodes_empty_and_multibyte() {
        assert_eq!(hex_lower(&[]), "");
        // Boundary byte values and a two-nibble value keep the fixed width.
        assert_eq!(hex_lower(&[0x00, 0xff]), "00ff");
        assert_eq!(hex_lower(&[0x0a, 0xb3, 0x01]), "0ab301");
    }
}
