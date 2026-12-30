//! One test binary for the engine suites: writes, attachments, similar-engram
//! probes, the graph, index files, sync and watch, activity, the embedding
//! tick, orphaned rows, moves and the model upgrade.
//!
//! Each module below was a test binary of its own. The files are unchanged
//! apart from reaching the shared helpers as `crate::support`, so a test is
//! named `<module>::<test>` and an edit upstream relinks one binary here
//! instead of one per file.

#[path = "../support/mod.rs"]
mod support;

mod activity;
mod attachments;
mod change_bus;
mod config_look;
mod content_frontmatter;
mod contradiction_tick;
mod domain_names;
mod embed_pace;
mod embed_tick;
mod engine_writes;
mod file_stamps;
mod first_sync;
mod graph;
mod idle_sync;
mod index_files;
mod layout_guard;
mod line_endings;
mod model_upgrade;
mod move_permalink;
mod name_report;
mod orphaned_rows;
mod overwrite_in_place;
mod read_connections;
mod read_only_domains;
mod search_coverage;
mod similar;
mod skill_engrams;
mod skills_catalog;
mod state_folder;
#[cfg(unix)]
mod sync_denied;
mod sync_forward_refs;
mod watch_targeted;
