//! Virtual-domain engine tests, run against both backends.
//!
//! Every body is a function of an `Arc<StoreLock<dyn Store>>`, so the same
//! assertions run against Turso (in-memory, always) and Postgres (a fresh
//! per-test schema when `CRYSTALLINE_TEST_POSTGRES_URL` is set, dropped
//! afterwards; skipped with a note otherwise). They exercise the virtual CRUD
//! path, the stale-edit CAS conflict, the full-reindex safety guard that
//! preserves virtual rows and the import/export round-trip, all through the
//! shared `Engine`.

use std::sync::Arc;

use crystalline_core::config::{DomainEntry, GlobalConfig};
#[cfg(feature = "postgres")]
use crystalline_index::ReadStore;
use crystalline_index::{Store, StoreLock, TursoStore};
use crystalline_service::Scope;
use crystalline_service::engine::{Engine, EngineError};
use crystalline_service::params::*;

/// Run a body against Turso (always) and Postgres (when configured), each with a
/// fresh, isolated store handed to the engine as a trait object.
macro_rules! both_backends {
    ($name:ident, $body:path) => {
        #[tokio::test]
        async fn $name() {
            {
                let store = TursoStore::open_in_memory().await.unwrap();
                let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
                $body(store).await;
            }
            #[cfg(feature = "postgres")]
            {
                if let Some(scratch) = crate::support::scratch_schema("ctv") {
                    let pg = crystalline_index::PostgresStore::open_in_schema(
                        scratch.url(),
                        scratch.name(),
                    )
                    .await
                    .expect("open the postgres test schema");
                    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(pg));
                    $body(store).await;
                }
            }
        }
    };
}

/// An engine over a config with a single virtual domain named `notes`.
fn virtual_engine(store: Arc<StoreLock<dyn Store>>) -> Engine {
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    Engine::new(store, cfg, None, None)
}

fn write_params(title: &str, content: &str) -> WriteParams {
    WriteParams {
        path: None,
        base64: None,
        domain: "notes".to_string(),
        title: title.to_string(),
        content: Some(content.to_string()),
        folder: None,
        engram_type: None,
        tags: Vec::new(),
        status: None,
        metadata: None,
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

// --- virtual CRUD ------------------------------------------------------------

async fn virtual_crud(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);

    // Write goes straight to the database; no filesystem is touched.
    let written = engine
        .write_engram(&write_params("First Note", "the body of the note"))
        .await
        .unwrap();
    assert_eq!(written["permalink"], "first-note");
    assert_eq!(written["action"], "created");

    // Read serves the full markdown from the database, with frontmatter parsed
    // and a checksum returned.
    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "first-note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let content = read["content"].as_str().unwrap();
    assert!(content.contains("the body of the note"));
    assert!(content.contains("title: First Note"), "frontmatter present");
    assert!(read["checksum"].as_str().is_some());

    // Edit rewrites the database row.
    engine
        .edit_engram(&EditParams {
            identifier: "first-note".to_string(),
            domain: "notes".to_string(),
            operation: "append".to_string(),
            content: Some("an appended line".to_string()),
            key: None,
            value: None,
            values: None,
            section: None,
            find_text: None,
            expected_replacements: None,
            include_subsections: false,
            expected_checksum: None,
            ack_scope: None,
            share_link: None,
            model: None,
        })
        .await
        .unwrap();
    let read2 = engine
        .read_engram(
            &ReadParams {
                identifier: "first-note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        read2["content"]
            .as_str()
            .unwrap()
            .contains("an appended line")
    );

    // Search finds it (text mode; no embeddings configured).
    let hits = engine
        .search_engrams(
            &SearchParams {
                query: Some("appended".to_string()),
                domains: vec!["notes".to_string()],
                ..SearchParams::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(hits["total"], 1);

    // Browse lists the virtual domain's engrams.
    let browsed = engine
        .browse_domain(
            &BrowseParams {
                domain: "notes".to_string(),
                path: None,
                depth: None,
                glob: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let engrams = browsed["engrams"].as_array().unwrap();
    assert_eq!(engrams.len(), 1);

    // Delete drops the row.
    engine
        .delete_engram(&DeleteParams {
            identifier: "first-note".to_string(),
            domain: "notes".to_string(),
            expected_checksum: None,
        })
        .await
        .unwrap();
    let gone = engine
        .read_engram(
            &ReadParams {
                identifier: "first-note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await;
    assert!(matches!(gone, Err(EngineError::NotFound(_))));
}
both_backends!(virtual_domain_crud_round_trips, virtual_crud);

// --- set_frontmatter on sources ----------------------------------------------

/// A virtual domain takes the sources list through the same writer as a
/// folder: the row is rewritten and the index finds the new location and
/// not the dropped one, on both backends.
async fn sources_list_edit(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    let mut write = write_params("Cited", "a cited note");
    write.metadata = Some(serde_json::json!({ "sources": [
        "notedown://jordi/n1/p0#b1",
        "notedown://jordi/n1/p0#b2",
    ] }));
    engine.write_engram(&write).await.unwrap();

    engine
        .edit_engram(&EditParams {
            identifier: "cited".to_string(),
            domain: "notes".to_string(),
            operation: "set_frontmatter".to_string(),
            key: Some("sources".to_string()),
            values: Some(vec![
                "notedown://jordi/n1/p0#b1".to_string(),
                "notedown://jordi/n1/p0#b3".to_string(),
            ]),
            ..EditParams::default()
        })
        .await
        .unwrap();

    let total = |anchor: &str| {
        let params = SearchParams {
            domains: vec!["notes".to_string()],
            metadata_filters: Some(serde_json::json!({ "sources": { "$contains": anchor } })),
            ..SearchParams::default()
        };
        let engine = &engine;
        async move {
            engine
                .search_engrams(&params, &Scope::Unrestricted)
                .await
                .unwrap()["total"]
                .clone()
        }
    };
    assert_eq!(
        total("notedown://jordi/n1/p0#b3").await,
        1,
        "the new anchor"
    );
    assert_eq!(
        total("notedown://jordi/n1/p0#b2").await,
        0,
        "the dropped anchor"
    );
    assert_eq!(
        total("notedown://jordi/n1/p0#b1").await,
        1,
        "the kept anchor"
    );
}
both_backends!(
    set_frontmatter_sources_in_a_virtual_domain,
    sources_list_edit
);

/// A set_frontmatter that leaves a virtual engram saying what it said writes
/// no row: the content and its checksum stay, generated block and all, and
/// the receipt says unchanged: true. A new order is a change and is written.
async fn unchanged_sources_edit(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    let mut write = write_params("Cited", "a cited note");
    write.tags = vec!["alpha".to_string()];
    write.metadata = Some(serde_json::json!({ "sources": [
        "notedown://jordi/n1/p0#b1",
        "notedown://jordi/n1/p0#b2",
    ] }));
    engine.write_engram(&write).await.unwrap();
    let read = || async {
        engine
            .read_engram(
                &ReadParams {
                    identifier: "cited".to_string(),
                    domain: Some("notes".to_string()),
                    share_link: None,
                    include_images: None,
                },
                &Scope::Unrestricted,
            )
            .await
            .unwrap()
    };
    let before = read().await;
    let edit = |key: &str, values: &[&str]| EditParams {
        identifier: "cited".to_string(),
        domain: "notes".to_string(),
        operation: "set_frontmatter".to_string(),
        key: Some(key.to_string()),
        values: Some(values.iter().map(|v| v.to_string()).collect()),
        expected_checksum: before["checksum"].as_str().map(str::to_string),
        ..EditParams::default()
    };
    for params in [
        edit(
            "sources",
            &["notedown://jordi/n1/p0#b1", " notedown://jordi/n1/p0#b2 "],
        ),
        edit("tags", &["Alpha", "alpha"]),
    ] {
        let receipt = engine.edit_engram(&params).await.unwrap();
        assert_eq!(receipt["unchanged"], serde_json::json!(true), "{receipt}");
        let after = read().await;
        assert_eq!(after["checksum"], before["checksum"]);
        assert_eq!(after["content"], before["content"]);
    }
    // A stale checksum is refused even when the edit would change nothing.
    let mut stale = edit(
        "sources",
        &["notedown://jordi/n1/p0#b1", "notedown://jordi/n1/p0#b2"],
    );
    stale.expected_checksum = Some("0".repeat(64));
    let err = engine.edit_engram(&stale).await.unwrap_err();
    assert!(err.to_string().contains("stale edit"), "{err}");
    assert_eq!(read().await["checksum"], before["checksum"]);
    let receipt = engine
        .edit_engram(&edit(
            "sources",
            &["notedown://jordi/n1/p0#b2", "notedown://jordi/n1/p0#b1"],
        ))
        .await
        .unwrap();
    assert!(receipt.get("unchanged").is_none(), "{receipt}");
    assert_ne!(read().await["checksum"], before["checksum"]);
}
both_backends!(
    an_unchanged_set_frontmatter_writes_no_virtual_row,
    unchanged_sources_edit
);

// --- stale-edit CAS conflict -------------------------------------------------

async fn stale_edit_conflict(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    engine
        .write_engram(&write_params("Note", "original body"))
        .await
        .unwrap();

    // Read to capture the checksum, then let another edit move the engram on.
    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let stale_checksum = read["checksum"].as_str().unwrap().to_string();

    engine
        .edit_engram(&EditParams {
            identifier: "note".to_string(),
            domain: "notes".to_string(),
            operation: "append".to_string(),
            content: Some("someone else's change".to_string()),
            key: None,
            value: None,
            values: None,
            section: None,
            find_text: None,
            expected_replacements: None,
            include_subsections: false,
            expected_checksum: None,
            ack_scope: None,
            share_link: None,
            model: None,
        })
        .await
        .unwrap();

    // Editing with the now-stale checksum is refused as a conflict.
    let conflict = engine
        .edit_engram(&EditParams {
            identifier: "note".to_string(),
            domain: "notes".to_string(),
            operation: "append".to_string(),
            content: Some("my stale change".to_string()),
            key: None,
            value: None,
            values: None,
            section: None,
            find_text: None,
            expected_replacements: None,
            include_subsections: false,
            expected_checksum: Some(stale_checksum),
            ack_scope: None,
            share_link: None,
            model: None,
        })
        .await;
    assert!(
        matches!(conflict, Err(EngineError::Conflict(_))),
        "a stale expected_checksum must conflict, got {conflict:?}"
    );

    // The stale change never landed.
    let read2 = engine
        .read_engram(
            &ReadParams {
                identifier: "note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let content = read2["content"].as_str().unwrap();
    assert!(content.contains("someone else's change"));
    assert!(!content.contains("my stale change"));

    // Re-reading and editing with the fresh checksum succeeds.
    let fresh = read2["checksum"].as_str().unwrap().to_string();
    engine
        .edit_engram(&EditParams {
            identifier: "note".to_string(),
            domain: "notes".to_string(),
            operation: "append".to_string(),
            content: Some("my retried change".to_string()),
            key: None,
            value: None,
            values: None,
            section: None,
            find_text: None,
            expected_replacements: None,
            include_subsections: false,
            expected_checksum: Some(fresh),
            ack_scope: None,
            share_link: None,
            model: None,
        })
        .await
        .unwrap();
}
both_backends!(stale_virtual_edit_conflicts, stale_edit_conflict);

// --- temporal enforcement on the virtual edit path ---------------------------

async fn virtual_edit_drop_is_cas_consistent(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    engine
        .write_engram(&write_params("Sentinel Note", "original body"))
        .await
        .unwrap();

    engine
        .edit_engram(&EditParams {
            identifier: "sentinel-note".to_string(),
            domain: "notes".to_string(),
            operation: "find_replace".to_string(),
            content: Some("status: stable\nvalid_to: 9999-12-30\n".to_string()),
            key: None,
            value: None,
            values: None,
            section: None,
            find_text: Some("status: stable\n".to_string()),
            expected_replacements: None,
            include_subsections: false,
            expected_checksum: None,
            ack_scope: None,
            share_link: None,
            model: None,
        })
        .await
        .unwrap();

    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "sentinel-note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let content = read["content"].as_str().unwrap();
    assert!(
        !content.contains("valid_to"),
        "the sentinel bound is dropped, not stored: {content}"
    );
    let checksum = read["checksum"].as_str().unwrap().to_string();

    // A second, checksum-guarded edit against the checksum just read must
    // succeed. If enforce_temporal ran after virtual_stamp/index_markdown
    // instead of before, the stored stamp would hash the pre-drop bytes while
    // the stored content column held the post-drop bytes, and this edit would
    // spuriously conflict.
    engine
        .edit_engram(&EditParams {
            identifier: "sentinel-note".to_string(),
            domain: "notes".to_string(),
            operation: "append".to_string(),
            content: Some("a follow-up line".to_string()),
            key: None,
            value: None,
            values: None,
            section: None,
            find_text: None,
            expected_replacements: None,
            include_subsections: false,
            expected_checksum: Some(checksum),
            ack_scope: None,
            share_link: None,
            model: None,
        })
        .await
        .unwrap();
}
both_backends!(
    virtual_edit_sentinel_drop_keeps_cas_consistent,
    virtual_edit_drop_is_cas_consistent
);

async fn virtual_edit_rejects_malformed_temporal_date(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    engine
        .write_engram(&write_params("Timestamp Note", "original body"))
        .await
        .unwrap();

    let before = engine
        .read_engram(
            &ReadParams {
                identifier: "timestamp-note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let before_content = before["content"].as_str().unwrap().to_string();
    let before_checksum = before["checksum"].as_str().unwrap().to_string();

    let err = engine
        .edit_engram(&EditParams {
            identifier: "timestamp-note".to_string(),
            domain: "notes".to_string(),
            operation: "find_replace".to_string(),
            content: Some("status: stable\nvalid_to: 2026-07-15T10:30:00Z\n".to_string()),
            key: None,
            value: None,
            values: None,
            section: None,
            find_text: Some("status: stable\n".to_string()),
            expected_replacements: None,
            include_subsections: false,
            expected_checksum: None,
            ack_scope: None,
            share_link: None,
            model: None,
        })
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("must be a plain ISO date (YYYY-MM-DD)"),
        "expected a day-granularity rejection, got {err}"
    );

    // The row is untouched by the rejected edit: a fresh read still returns
    // the pre-edit content and checksum, which still guards a normal edit.
    let after = engine
        .read_engram(
            &ReadParams {
                identifier: "timestamp-note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(after["content"].as_str().unwrap(), before_content);
    assert_eq!(after["checksum"].as_str().unwrap(), before_checksum);

    engine
        .edit_engram(&EditParams {
            identifier: "timestamp-note".to_string(),
            domain: "notes".to_string(),
            operation: "append".to_string(),
            content: Some("a normal follow-up".to_string()),
            key: None,
            value: None,
            values: None,
            section: None,
            find_text: None,
            expected_replacements: None,
            include_subsections: false,
            expected_checksum: Some(before_checksum),
            ack_scope: None,
            share_link: None,
            model: None,
        })
        .await
        .unwrap();
}
both_backends!(
    virtual_edit_rejects_a_malformed_temporal_date,
    virtual_edit_rejects_malformed_temporal_date
);

// --- full reindex preserves virtual data -------------------------------------

async fn full_reindex_preserves_virtual(store: Arc<StoreLock<dyn Store>>) {
    // A config with one file domain (real temp dir) and one virtual domain.
    let tmp = tempfile::tempdir().unwrap();
    let docs = tmp.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(
        docs.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: Docs\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Docs\n\n## Scope\n\n- docs\n\n## When to Use\n\n- routing\n",
    )
    .unwrap();
    std::fs::write(
        docs.join("page.md"),
        "---\ntype: engram\ntitle: Page\npermalink: page\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Page\n\nfile body\n",
    )
    .unwrap();

    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("docs".to_string(), DomainEntry::file(docs.clone()));
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    let engine =
        crate::support::as_this_machine(Engine::new(store.clone(), cfg, None, None), &store).await;

    // Index the file domain and capture a virtual engram.
    engine.sync(None).await.unwrap();
    engine
        .write_engram(&write_params("Kept Note", "virtual body that must survive"))
        .await
        .unwrap();

    // A full reindex clears and resyncs the file domain but must leave the
    // virtual rows intact.
    engine.reindex(true).await.unwrap();

    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "kept-note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .expect("virtual engram survives a full reindex");
    assert!(
        read["content"]
            .as_str()
            .unwrap()
            .contains("virtual body that must survive")
    );

    // The file domain is still indexed too.
    let page = engine
        .read_engram(
            &ReadParams {
                identifier: "page".to_string(),
                domain: Some("docs".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(page["content"].as_str().unwrap().contains("file body"));
}
both_backends!(
    full_reindex_keeps_virtual_rows,
    full_reindex_preserves_virtual
);

// --- import / export round-trip ----------------------------------------------

async fn import_export_round_trip(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);

    // A source tree of well-formed engram files, plus the domain's MANIFEST:
    // for a virtual domain the manifest is an ordinary row, and an export that
    // dropped it would hand back a folder that cannot be registered as the
    // same domain.
    let src = tempfile::tempdir().unwrap();
    let one = "---\ntype: engram\ntitle: One\npermalink: one\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# One\n\nbody one\n";
    let two = "---\ntype: engram\ntitle: Two\npermalink: two\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Two\n\nbody two\n";
    let manifest = "---\ntype: manifest\ntitle: notes\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# notes\n\n## Scope\n\n- Everything about notes\n\n## When to Use\n\n- Route here for notes questions\n";
    std::fs::write(src.path().join("one.md"), one).unwrap();
    std::fs::write(src.path().join("MANIFEST.md"), manifest).unwrap();
    std::fs::create_dir_all(src.path().join("sub")).unwrap();
    std::fs::write(src.path().join("sub/two.md"), two).unwrap();

    // Import loads them verbatim into the virtual domain.
    let report = engine
        .import_domain("notes", src.path(), false, false)
        .await
        .unwrap();
    assert_eq!(report["files_written"], 3);
    assert_eq!(report["collisions"].as_array().unwrap().len(), 0);

    // A re-import without overwrite is a no-op: all three collide.
    let again = engine
        .import_domain("notes", src.path(), false, false)
        .await
        .unwrap();
    assert_eq!(again["files_written"], 0);
    assert_eq!(again["collisions"].as_array().unwrap().len(), 3);

    // Export writes the files back to a folder, byte-identical to the source,
    // through the same read half the archive download uses.
    let dest = tempfile::tempdir().unwrap();
    let export = engine
        .export_domain("notes", dest.path(), true, false)
        .await
        .unwrap();
    assert_eq!(export["files_written"], 3);

    let exported_one = std::fs::read_to_string(dest.path().join("one.md")).unwrap();
    let exported_two = std::fs::read_to_string(dest.path().join("sub/two.md")).unwrap();
    let exported_manifest = std::fs::read_to_string(dest.path().join("MANIFEST.md")).unwrap();
    assert_eq!(exported_one, one, "export round-trips byte-identically");
    assert_eq!(
        exported_two, two,
        "nested export round-trips byte-identically"
    );
    assert_eq!(
        exported_manifest, manifest,
        "the MANIFEST is part of the export, not just the engrams"
    );
    // The report names every file it wrote, with the path the domain holds.
    let listed: Vec<&str> = export["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert!(listed.contains(&"MANIFEST.md"), "{listed:?}");
}
both_backends!(virtual_import_export_round_trips, import_export_round_trip);

// --- import refuses a file domain --------------------------------------------

async fn import_refuses_file_domain(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = GlobalConfig::default();
    cfg.domains.insert(
        "files".to_string(),
        DomainEntry::file(tmp.path().to_path_buf()),
    );
    let engine = Engine::new(store, cfg, None, None);

    let src = tempfile::tempdir().unwrap();
    let err = engine
        .import_domain("files", src.path(), false, false)
        .await;
    assert!(
        matches!(err, Err(EngineError::Invalid(_))),
        "domain import into a file domain is refused, got {err:?}"
    );
}
both_backends!(import_refuses_a_file_domain, import_refuses_file_domain);

// --- tag rename / merge ------------------------------------------------------

fn tagged(title: &str, content: &str, tags: Vec<&str>) -> WriteParams {
    WriteParams {
        path: None,
        base64: None,
        domain: "notes".to_string(),
        title: title.to_string(),
        content: Some(content.to_string()),
        folder: None,
        engram_type: None,
        tags: tags.into_iter().map(String::from).collect(),
        status: None,
        metadata: None,
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

async fn retag_renames_and_merges(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    // Alpha carries `topic` on its frontmatter and on an observation; Beta
    // carries a distinct `other`.
    engine
        .write_engram(&tagged(
            "Alpha",
            "Alpha body.\n\n- [decision] chose it #topic\n",
            vec!["topic"],
        ))
        .await
        .unwrap();
    engine
        .write_engram(&tagged("Beta", "Beta body.", vec!["other"]))
        .await
        .unwrap();

    // Dry run reports the one affected engram and writes nothing.
    let dry = engine
        .retag("topic", "subject", Some("notes"), false, true, false)
        .await
        .unwrap();
    assert_eq!(dry["rewritten"], 1);
    assert_eq!(dry["dry_run"], true);
    let pre = engine
        .read_engram(
            &ReadParams {
                identifier: "alpha".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        pre["content"].as_str().unwrap().contains("#topic"),
        "the dry run rewrote nothing"
    );

    // The real rename rewrites both the frontmatter tag and the hashtag.
    let done = engine
        .retag("topic", "subject", Some("notes"), false, false, false)
        .await
        .unwrap();
    assert_eq!(done["rewritten"], 1);
    let after = engine
        .read_engram(
            &ReadParams {
                identifier: "alpha".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let content = after["content"].as_str().unwrap();
    assert!(content.contains("- subject"), "frontmatter tag: {content}");
    assert!(
        content.contains("#subject"),
        "observation hashtag: {content}"
    );
    assert!(
        !content.contains("topic"),
        "no trace of the old tag: {content}"
    );

    // The vocabulary now reports `subject`, never `topic`.
    let vocab = engine
        .vocabulary(
            &VocabularyParams {
                domain: Some("notes".to_string()),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let names: Vec<&str> = vocab["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"subject") && !names.contains(&"topic"));

    // Renaming into an existing tag is a conflict pointing at merge.
    let conflict = engine
        .retag("other", "subject", Some("notes"), false, false, false)
        .await;
    assert!(matches!(conflict, Err(EngineError::Conflict(_))));

    // Merging into a missing tag is a not-found.
    let missing = engine
        .retag("other", "ghost", Some("notes"), true, false, false)
        .await;
    assert!(matches!(missing, Err(EngineError::NotFound(_))));

    // Merging into the existing tag folds `other` away.
    let merged = engine
        .retag("other", "subject", Some("notes"), true, false, false)
        .await
        .unwrap();
    assert_eq!(merged["rewritten"], 1);
}
both_backends!(
    retag_renames_and_merges_a_virtual_domain,
    retag_renames_and_merges
);

async fn retag_merges_separator_variant(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    // The canonical `multi-word` and its underscore variant `multi_word` both in
    // use - exactly the separator cluster the vocabulary flags for merging.
    engine
        .write_engram(&tagged("Hyphen", "Hyphen body.", vec!["multi-word"]))
        .await
        .unwrap();
    engine
        .write_engram(&tagged("Under", "Under body.", vec!["multi_word"]))
        .await
        .unwrap();

    // Merge the non-canonical `multi_word` into `multi-word`. Only the target is
    // validated as lowercase-with-hyphens; `old` may be any non-empty tag, so
    // the separator-variant merge the cluster detection recommends is reachable.
    let merged = engine
        .retag(
            "multi_word",
            "multi-word",
            Some("notes"),
            true,
            false,
            false,
        )
        .await
        .unwrap();
    assert_eq!(merged["rewritten"], 1);

    let after = engine
        .read_engram(
            &ReadParams {
                identifier: "under".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let content = after["content"].as_str().unwrap();
    assert!(
        content.contains("- multi-word"),
        "the underscore tag folded to the hyphen form: {content}"
    );
    assert!(
        !content.contains("multi_word"),
        "no trace of the underscore variant: {content}"
    );

    // The vocabulary now reports only the canonical `multi-word`.
    let vocab = engine
        .vocabulary(
            &VocabularyParams {
                domain: Some("notes".to_string()),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let names: Vec<&str> = vocab["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"multi-word") && !names.contains(&"multi_word"));
}
both_backends!(
    retag_merges_a_separator_variant,
    retag_merges_separator_variant
);

async fn merge_records_alias_in_virtual_manifest(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);

    // Scaffold the domain's MANIFEST so the merge has somewhere to record.
    engine
        .scaffold_virtual_manifest(
            "notes",
            "---\ntype: manifest\ntitle: Notes\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Notes\n\n## Scope\n\n- notes\n\n## When to Use\n\n- routing\n",
        )
        .await
        .unwrap();

    // Alpha carries the old spelling; Beta carries the canonical target, so the
    // merge has a landing tag.
    engine
        .write_engram(&tagged("Alpha", "Alpha body.", vec!["colour"]))
        .await
        .unwrap();
    engine
        .write_engram(&tagged("Beta", "Beta body.", vec!["color"]))
        .await
        .unwrap();

    // Merge the old spelling into the canonical one, recording the alias.
    let merged = engine
        .retag("colour", "color", Some("notes"), true, false, true)
        .await
        .unwrap();
    assert_eq!(merged["rewritten"], 1);
    let recorded: Vec<&str> = merged["alias_recorded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d.as_str().unwrap())
        .collect();
    assert_eq!(recorded, vec!["notes"], "the virtual domain is recorded");

    // The virtual MANIFEST now declares the alias, appended as plain content.
    let manifest = engine
        .read_engram(
            &ReadParams {
                identifier: "manifest".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        manifest["content"]
            .as_str()
            .unwrap()
            .contains("- colour -> color"),
        "the alias bullet is recorded in the virtual MANIFEST: {}",
        manifest["content"]
    );

    // A subsequent search by the old tag folds through the recorded alias and
    // finds the engrams now carrying the canonical tag.
    let hits = engine
        .search_engrams(
            &SearchParams {
                tags: vec!["colour".to_string()],
                domains: vec!["notes".to_string()],
                ..SearchParams::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        hits["total"], 2,
        "the old tag folds to the canonical class through the recorded alias"
    );
}
both_backends!(
    merge_records_alias_in_a_virtual_manifest,
    merge_records_alias_in_virtual_manifest
);

async fn merge_surfaces_conflict_in_virtual_manifest(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);

    // Scaffold a MANIFEST that already aliases `colour` to a DIFFERENT canonical.
    // First-wins parsing keeps that mapping, so recording `colour -> color` would
    // be inert: the merge must surface the conflict, never a false success.
    engine
        .scaffold_virtual_manifest(
            "notes",
            "---\ntype: manifest\ntitle: Notes\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Notes\n\n## Scope\n\n- notes\n\n## When to Use\n\n- routing\n\n## Tag Aliases\n\n- colour -> hue\n",
        )
        .await
        .unwrap();

    // Capture the MANIFEST engram content before the merge, to prove it is left
    // byte-identical (the conflict skips the write).
    let before = engine
        .read_engram(
            &ReadParams {
                identifier: "manifest".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let manifest_before = before["content"].as_str().unwrap().to_string();

    engine
        .write_engram(&tagged("Alpha", "Alpha body.", vec!["colour"]))
        .await
        .unwrap();
    engine
        .write_engram(&tagged("Beta", "Beta body.", vec!["color"]))
        .await
        .unwrap();

    let merged = engine
        .retag("colour", "color", Some("notes"), true, false, true)
        .await
        .unwrap();
    // The tag rewrite still proceeds permissively; only the recording is skipped.
    assert_eq!(merged["rewritten"], 1);
    let conflict: Vec<&str> = merged["alias_conflict"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d.as_str().unwrap())
        .collect();
    assert_eq!(
        conflict,
        vec!["notes"],
        "the conflicting domain is surfaced"
    );
    assert!(
        merged["alias_recorded"].as_array().unwrap().is_empty(),
        "a conflicting mapping is not recorded"
    );

    // The virtual MANIFEST engram is left untouched: nothing was appended.
    let after = engine
        .read_engram(
            &ReadParams {
                identifier: "manifest".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        after["content"].as_str().unwrap(),
        manifest_before,
        "a conflicting alias leaves the virtual MANIFEST untouched"
    );
}
both_backends!(
    merge_surfaces_conflict_in_a_virtual_manifest,
    merge_surfaces_conflict_in_virtual_manifest
);

async fn deleting_manifest_clears_alias_folding(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);

    // A MANIFEST that declares an alias, plus two engrams split across the old and
    // canonical spellings.
    engine
        .scaffold_virtual_manifest(
            "notes",
            "---\ntype: manifest\ntitle: Notes\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Notes\n\n## Scope\n\n- notes\n\n## When to Use\n\n- routing\n\n## Tag Aliases\n\n- colour -> color\n",
        )
        .await
        .unwrap();
    engine
        .write_engram(&tagged("Alpha", "Alpha body.", vec!["colour"]))
        .await
        .unwrap();
    engine
        .write_engram(&tagged("Beta", "Beta body.", vec!["color"]))
        .await
        .unwrap();

    // The declared alias folds: a search by the old tag finds both engrams.
    let folded = engine
        .search_engrams(
            &SearchParams {
                tags: vec!["colour".to_string()],
                domains: vec!["notes".to_string()],
                ..SearchParams::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        folded["total"], 2,
        "the declared alias folds before the delete"
    );

    // Delete the MANIFEST engram through the engine delete path.
    engine
        .delete_engram(&DeleteParams {
            identifier: "manifest".to_string(),
            domain: "notes".to_string(),
            expected_checksum: None,
        })
        .await
        .unwrap();

    // The derived alias rows are cleared, so folding stops: the old tag now finds
    // only its own engram.
    let unfolded = engine
        .search_engrams(
            &SearchParams {
                tags: vec!["colour".to_string()],
                domains: vec!["notes".to_string()],
                ..SearchParams::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        unfolded["total"], 1,
        "deleting the MANIFEST clears the alias, so folding stops"
    );
}
both_backends!(
    deleting_a_virtual_manifest_stops_alias_folding,
    deleting_manifest_clears_alias_folding
);

#[tokio::test]
async fn retag_refuses_on_a_read_only_instance() {
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = virtual_engine(store).with_read_only(true);
    let refused = engine
        .retag("foo", "bar", Some("notes"), false, true, false)
        .await;
    assert!(matches!(refused, Err(EngineError::ReadOnly)));
}

#[tokio::test]
async fn retag_rejects_a_non_canonical_name() {
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = virtual_engine(store);
    let bad = engine
        .retag("foo", "Bar_Baz", Some("notes"), false, true, false)
        .await;
    assert!(matches!(bad, Err(EngineError::Invalid(_))));
}

// --- manifest source ---------------------------------------------------------

/// `manifest_markdown` reads a virtual domain's MANIFEST out of the database,
/// the way a file domain's is read off disk. Three answers matter to the caller
/// serving it: the source once one exists, a `NotFound` while it does not, and
/// an `UnknownDomain` naming the registered set for a domain nobody added.
async fn virtual_manifest_markdown(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);

    let missing = engine.manifest_markdown("notes").await;
    assert!(
        matches!(missing, Err(EngineError::NotFound(_))),
        "a domain with no MANIFEST yet is a NotFound, got {missing:?}"
    );

    engine
        .scaffold_virtual_manifest(
            "notes",
            "---\ntype: manifest\ntitle: Notes\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Notes\n\n## Scope\n\n- notes\n\n## When to Use\n\n- Route here for notes\n",
        )
        .await
        .unwrap();

    let markdown = engine.manifest_markdown("notes").await.unwrap();
    assert!(
        markdown.starts_with("---\n"),
        "the frontmatter is part of the source: {markdown}"
    );
    assert!(markdown.contains("## When to Use"), "{markdown}");
    assert!(markdown.contains("- Route here for notes"), "{markdown}");

    let unknown = engine.manifest_markdown("ghost").await.unwrap_err();
    assert!(
        matches!(unknown, EngineError::UnknownDomain { .. }),
        "got {unknown:?}"
    );
    assert!(
        unknown.to_string().contains("notes"),
        "the valid set is named: {unknown}"
    );
}
both_backends!(
    virtual_manifest_markdown_reads_the_database,
    virtual_manifest_markdown
);

/// A virtual domain with no MANIFEST row reads as missing, and the first save
/// under the empty text's checksum creates the row, which then routes.
async fn virtual_manifest_create(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);

    let source = engine.manifest_source("notes").await.unwrap();
    assert!(source.missing);
    assert_eq!(source.markdown, "");

    let manifest = "---\ntype: manifest\ntitle: Notes\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Notes\n\n## Scope\n\n- notes\n\n## When to Use\n\n- Route here for created notes\n";
    let stale = engine
        .save_manifest("notes", manifest, "beef", &Scope::Unrestricted, false)
        .await;
    assert!(
        matches!(&stale, Err(EngineError::Conflict(m)) if m.starts_with("stale edit")),
        "{stale:?}"
    );

    let empty = crate::support::sha256_hex(b"");
    let mut rx = engine.changes().subscribe();
    engine
        .save_manifest("notes", manifest, &empty, &Scope::Unrestricted, false)
        .await
        .unwrap();
    // The create is announced as one, on both backends.
    let mut kinds = Vec::new();
    while let Ok(envelope) = rx.try_recv() {
        if let crystalline_service::changes::Change::Engram(change) = envelope.change {
            kinds.push((change.path, change.kind));
        }
    }
    assert_eq!(
        kinds,
        vec![(
            "MANIFEST.md".to_string(),
            crystalline_service::changes::ChangeKind::Added
        )]
    );
    let read = engine.manifest_markdown("notes").await.unwrap();
    assert_eq!(read, manifest);
    assert!(
        engine
            .routing_text()
            .contains("Route here for created notes"),
        "the created MANIFEST routes"
    );

    let again = engine
        .save_manifest("notes", manifest, &empty, &Scope::Unrestricted, false)
        .await;
    assert!(
        matches!(&again, Err(EngineError::Conflict(m)) if m.starts_with("stale edit")),
        "a second create is a stale edit: {again:?}"
    );
}
both_backends!(
    a_virtual_manifest_is_created_by_its_first_save,
    virtual_manifest_create
);

/// A virtual MANIFEST row at `MANIFEST.md` whose permalink is not `manifest`
/// is the domain's MANIFEST all the same: the read finds it by path, the way
/// the save compares against it, so the editor is handed its text and the
/// checksum a save then accepts. Before, the read answered missing with the
/// empty checksum while the save compared against the row, and every save
/// was a stale edit.
async fn virtual_manifest_under_another_permalink(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    let manifest = "---\ntype: manifest\ntitle: Notes\npermalink: routing\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Notes\n\n## Scope\n\n- notes\n\n## When to Use\n\n- Route here for notes\n";
    engine
        .scaffold_virtual_manifest("notes", manifest)
        .await
        .unwrap();

    let source = engine.manifest_source("notes").await.unwrap();
    assert!(!source.missing, "the row at MANIFEST.md is the MANIFEST");
    assert_eq!(source.markdown, manifest);

    let edited = manifest.replace("- Route here for notes", "- Route here for edited notes");
    engine
        .save_manifest(
            "notes",
            &edited,
            &sha_hex(&source.markdown),
            &Scope::Unrestricted,
            false,
        )
        .await
        .unwrap();
    assert_eq!(engine.manifest_markdown("notes").await.unwrap(), edited);
}
both_backends!(
    a_virtual_manifest_under_another_permalink_reads_and_saves,
    virtual_manifest_under_another_permalink
);

// --- path identifier ---------------------------------------------------------

async fn virtual_path_identifier(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    engine
        .write_engram(&WriteParams {
            folder: Some("guides".to_string()),
            ..write_params(
                "Agent Workflow Guide",
                "- [fact] stored in the database\n- [fact] no file on disk\n- [fact] path is a column",
            )
        })
        .await
        .unwrap();
    // The stored path column is `guides/agent-workflow-guide.md`. A path is no
    // identifier, on a domain without files as on one with them: the miss
    // names the permalink its slug is.
    let err = engine
        .read_engram(
            &ReadParams {
                identifier: "guides/agent-workflow-guide.md".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "no engram 'guides/agent-workflow-guide.md' in domain 'notes'. Did you mean `guides/agent-workflow-guide`?"
    );
}

both_backends!(
    a_virtual_engram_misses_by_its_stored_path_and_names_the_permalink,
    virtual_path_identifier
);

// --- overwrite in place (#112) ------------------------------------------------

async fn virtual_overwrite_in_place(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store.clone());
    let src = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(src.path().join("conventions")).unwrap();
    std::fs::write(
        src.path().join("conventions/Code Review Standards.md"),
        "---\ntype: engram\ntitle: Code Review Standards\npermalink: conventions/code-review-standards\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Code Review Standards\n\nThe old rule.\n",
    )
    .unwrap();
    engine
        .import_domain("notes", src.path(), false, false)
        .await
        .unwrap();

    let receipt = engine
        .write_engram(&WriteParams {
            folder: Some("conventions".to_string()),
            overwrite: true,
            ..write_params("Code Review Standards", "The new rule.")
        })
        .await
        .unwrap();
    assert_eq!(receipt["path"], "conventions/Code Review Standards.md");

    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "conventions/code-review-standards".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(read["path"], "conventions/Code Review Standards.md");
    assert!(read["content"].as_str().unwrap().contains("The new rule."));
    // No row stands at the slug path, asked of the store itself rather than
    // through the resolver, and the folder holds exactly one engram.
    let st = store.lock().await;
    let domain_id = st.domain_id("notes").await.unwrap().expect("registered");
    assert!(
        st.engram_content(domain_id, "conventions/code-review-standards.md")
            .await
            .unwrap()
            .is_none()
    );
    let rows = st
        .list_engrams("notes", Some("conventions"), None)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
}

both_backends!(
    a_virtual_overwrite_replaces_the_owning_row,
    virtual_overwrite_in_place
);

// --- an unguarded edit stays last-write-wins against a concurrent write ------

fn sha_hex(text: &str) -> String {
    use sha2::Digest;
    crystalline_index::hex_lower(&sha2::Sha256::digest(text.as_bytes()))
}

fn append(identifier: &str, line: &str, expected_checksum: Option<String>) -> EditParams {
    EditParams {
        identifier: identifier.to_string(),
        domain: "notes".to_string(),
        operation: "append".to_string(),
        content: Some(line.to_string()),
        expected_checksum,
        ..EditParams::default()
    }
}

/// The record another instance writes: the stored document with one more
/// line, under the stamp that describes it.
fn rewritten(path: &str, text: &str) -> crystalline_index::EngramRecord {
    let engram = crystalline_core::parse_engram(text).unwrap();
    let mut record = crystalline_index::EngramRecord::from_engram(
        &engram,
        path,
        crystalline_index::FileStamp {
            mtime: 1_700_000_000,
            size: text.len() as u64,
            sha256: sha_hex(text),
        },
    );
    record.content = text.to_string();
    record
}

/// Two instances on one Postgres schema. B holds an uncommitted write of a
/// virtual engram while A's engine edits the same engram:
///
/// - without an `expected_checksum`, A's edit waits for B, finds the text it
///   read gone, applies itself again to B's text and lands on top of it, so
///   both changes stand, as last-write-wins promises;
/// - with the checksum of the text A read, the same race is refused as the
///   stale edit it is, and B's text stays alone.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn an_unguarded_virtual_edit_lands_on_a_concurrent_write_on_postgres() {
    let Some(scratch) = crate::support::scratch_schema("ctv") else {
        return;
    };
    let a = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let b = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let engine = Arc::new(virtual_engine(Arc::new(StoreLock::new(a))));
    engine
        .write_engram(&write_params("Race", "The race body.\n\n- [fact] first"))
        .await
        .unwrap();
    let domain = b.domain_id("notes").await.unwrap().unwrap();
    let row = b.all_engram_contents(domain).await.unwrap().remove(0);

    // B's write, held open while A's unguarded edit runs.
    let from_b = format!("{}- [fact] from b\n", row.content);
    let b_tx = b.begin().await.unwrap();
    b.upsert_engram(domain, &rewritten(&row.path, &from_b))
        .await
        .unwrap();
    let edit = {
        let engine = Arc::clone(&engine);
        tokio::spawn(async move {
            engine
                .edit_engram(&append("race", "- [fact] from a", None))
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!edit.is_finished(), "A waits for B's row lock");
    b_tx.commit().await.unwrap();
    edit.await
        .unwrap()
        .expect("an unguarded edit is last-write-wins");
    let stored = b.engram_content(domain, &row.path).await.unwrap().unwrap();
    assert!(stored.contains("- [fact] from b"), "{stored}");
    assert!(stored.contains("- [fact] from a"), "{stored}");

    // The same race with a checksum: refused, and B's text is what stands.
    let read_sha = sha_hex(&stored);
    let from_b_again = format!("{stored}- [fact] from b again\n");
    let b_tx = b.begin().await.unwrap();
    b.upsert_engram(domain, &rewritten(&row.path, &from_b_again))
        .await
        .unwrap();
    let guarded = {
        let engine = Arc::clone(&engine);
        tokio::spawn(async move {
            engine
                .edit_engram(&append("race", "- [fact] guarded a", Some(read_sha)))
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    b_tx.commit().await.unwrap();
    let err = guarded
        .await
        .unwrap()
        .expect_err("a guarded edit refuses the race");
    assert!(matches!(err, EngineError::Conflict(_)), "{err}");
    let stored = b.engram_content(domain, &row.path).await.unwrap().unwrap();
    assert!(stored.contains("- [fact] from b again"), "{stored}");
    assert!(!stored.contains("guarded a"), "{stored}");
}

/// A write whose caller goes away while it is inside its transaction (a
/// client that times out or disconnects, so its handler future is dropped)
/// must not leave the store's transaction open: every later write would be
/// refused with "a transaction is already open" until a restart. B holds a
/// row lock so A's edit stops inside its transaction; the edit is cancelled
/// there, B lets go, and A's next write must succeed.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn a_write_cancelled_inside_its_transaction_leaves_the_store_writable_on_postgres() {
    let Some(scratch) = crate::support::scratch_schema("ctc") else {
        return;
    };
    let a = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let b = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let engine = Arc::new(virtual_engine(Arc::new(StoreLock::new(a))));
    engine
        .write_engram(&write_params("Held", "The held body.\n\n- [fact] first"))
        .await
        .unwrap();
    let domain = b.domain_id("notes").await.unwrap().unwrap();
    let row = b.all_engram_contents(domain).await.unwrap().remove(0);

    let b_tx = b.begin().await.unwrap();
    b.upsert_engram(
        domain,
        &rewritten(&row.path, &format!("{}- [fact] from b\n", row.content)),
    )
    .await
    .unwrap();
    let edit = {
        let engine = Arc::clone(&engine);
        tokio::spawn(async move {
            engine
                .edit_engram(&append("held", "- [fact] from a", None))
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !edit.is_finished(),
        "A waits for B's row lock inside its transaction"
    );
    edit.abort();
    let _ = edit.await;
    b_tx.commit().await.unwrap();

    engine
        .write_engram(&write_params("After", "The body after.\n\n- [fact] later"))
        .await
        .expect("a write after a cancelled one succeeds");
}

/// The source the split race tests move two bullets out of, with enough left
/// behind to pass the Q001 minimum.
#[cfg(feature = "postgres")]
const SPLIT_SOURCE: &str = "The split body.\n\n- [fact] keep one\n- [fact] keep two\n- [fact] keep three\n- [fact] move one\n- [fact] move two";

/// The one-based line of `needle` in `text`, which is how read_engram reports
/// an observation.
#[cfg(feature = "postgres")]
fn line_of(text: &str, needle: &str) -> usize {
    text.split('\n').position(|l| l == needle).unwrap() + 1
}

#[cfg(feature = "postgres")]
fn split_moving_two(stored: &str, expected_checksum: Option<String>) -> SplitParams {
    SplitParams {
        domain: "notes".to_string(),
        identifier: "source".to_string(),
        title: "Moved".to_string(),
        folder: None,
        observations: vec![
            line_of(stored, "- [fact] move one"),
            line_of(stored, "- [fact] move two"),
        ],
        sections: Vec::new(),
        expected_checksum,
    }
}

/// Two instances on one Postgres schema, an engine on A with the split source
/// written, and B's handle on the stored row.
#[cfg(feature = "postgres")]
async fn split_race_setup(
    url: &str,
    schema: &str,
) -> (
    Arc<Engine>,
    crystalline_index::PostgresStore,
    crystalline_index::DomainId,
    crystalline_index::StoredEngram,
) {
    let a = crystalline_index::PostgresStore::open_in_schema(url, schema)
        .await
        .unwrap();
    let b = crystalline_index::PostgresStore::open_in_schema(url, schema)
        .await
        .unwrap();
    let engine = Arc::new(virtual_engine(Arc::new(StoreLock::new(a))));
    engine
        .write_engram(&write_params("Source", SPLIT_SOURCE))
        .await
        .unwrap();
    let domain = b.domain_id("notes").await.unwrap().unwrap();
    let row = b.all_engram_contents(domain).await.unwrap().remove(0);
    (engine, b, domain, row)
}

/// B holds an uncommitted write that appends an unrelated line while A's
/// split runs without a checksum: the split re-plans against B's text, finds
/// the lines it moves unchanged and lands on top of it.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn an_unguarded_split_lands_on_a_concurrent_write_on_postgres() {
    let Some(scratch) = crate::support::scratch_schema("ctv") else {
        return;
    };
    let (engine, b, domain, row) = split_race_setup(scratch.url(), scratch.name()).await;

    let from_b = format!("{}- [fact] from b\n", row.content);
    let b_tx = b.begin().await.unwrap();
    b.upsert_engram(domain, &rewritten(&row.path, &from_b))
        .await
        .unwrap();
    let split = {
        let engine = Arc::clone(&engine);
        let p = split_moving_two(&row.content, None);
        tokio::spawn(async move { engine.split_engram(&p).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!split.is_finished(), "A waits for B's row lock");
    b_tx.commit().await.unwrap();
    let receipt = split
        .await
        .unwrap()
        .expect("an unguarded split is last-write-wins");
    let new_permalink = receipt["new"]["permalink"].as_str().unwrap().to_string();

    let stored = b.engram_content(domain, &row.path).await.unwrap().unwrap();
    assert!(stored.contains("- [fact] from b"), "{stored}");
    assert!(
        stored.contains(&format!("- split_into [[{new_permalink}]]")),
        "{stored}"
    );
    assert!(!stored.contains("move one"), "{stored}");
    let new_path = receipt["new"]["path"].as_str().unwrap();
    let new = b.engram_content(domain, new_path).await.unwrap().unwrap();
    assert!(
        new.contains("- [fact] move one") && new.contains("- [fact] move two"),
        "{new}"
    );
}

/// B edits one of the bullets A's unguarded split moves: the split's re-plan
/// sees the moved text changed, refuses, and takes its new engram back out.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn an_unguarded_split_whose_moved_lines_changed_is_refused_and_takes_its_engram_back() {
    let Some(scratch) = crate::support::scratch_schema("ctv") else {
        return;
    };
    let (engine, b, domain, row) = split_race_setup(scratch.url(), scratch.name()).await;

    let from_b = row
        .content
        .replace("- [fact] move one", "- [fact] move one, changed by b");
    let b_tx = b.begin().await.unwrap();
    b.upsert_engram(domain, &rewritten(&row.path, &from_b))
        .await
        .unwrap();
    let split = {
        let engine = Arc::clone(&engine);
        let p = split_moving_two(&row.content, None);
        tokio::spawn(async move { engine.split_engram(&p).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!split.is_finished(), "A waits for B's row lock");
    b_tx.commit().await.unwrap();
    let err = split
        .await
        .unwrap()
        .expect_err("the moved lines changed under the split");
    assert!(
        matches!(&err, EngineError::Conflict(m) if m.contains("the lines this split moves changed")),
        "{err}"
    );

    let rows = b.all_engram_contents(domain).await.unwrap();
    assert_eq!(rows.len(), 1, "the new engram is taken back out");
    let stored = b.engram_content(domain, &row.path).await.unwrap().unwrap();
    assert_eq!(stored, from_b);
}

/// With the checksum of the text A read, B's unrelated append refuses A's
/// split as a stale edit, as it always did.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn a_guarded_split_is_still_refused_on_any_change() {
    let Some(scratch) = crate::support::scratch_schema("ctv") else {
        return;
    };
    let (engine, b, domain, row) = split_race_setup(scratch.url(), scratch.name()).await;

    let from_b = format!("{}- [fact] from b\n", row.content);
    let b_tx = b.begin().await.unwrap();
    b.upsert_engram(domain, &rewritten(&row.path, &from_b))
        .await
        .unwrap();
    let split = {
        let engine = Arc::clone(&engine);
        let p = split_moving_two(&row.content, Some(sha_hex(&row.content)));
        tokio::spawn(async move { engine.split_engram(&p).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!split.is_finished(), "A waits for B's row lock");
    b_tx.commit().await.unwrap();
    let err = split
        .await
        .unwrap()
        .expect_err("a guarded split refuses the race");
    assert!(matches!(err, EngineError::Conflict(_)), "{err}");

    let rows = b.all_engram_contents(domain).await.unwrap();
    assert_eq!(rows.len(), 1, "the new engram is taken back out");
    let stored = b.engram_content(domain, &row.path).await.unwrap().unwrap();
    assert_eq!(stored, from_b);
}

/// A CRLF source whose split moves a section followed by a blank line, the
/// shape whose trailing blank line survives as a lone `\r` when the plan is
/// made on the raw bytes. Both an unguarded and a guarded split land.
async fn crlf_section_split(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(Arc::clone(&store));
    engine
        .write_engram(&write_params(
            "Crlf Source",
            "The crlf body.\n\n- [fact] keep one\n- [fact] keep two\n- [fact] keep three\n\n## Sec\n\n- [fact] sec one\n\n## Other\n\n- [fact] other one\n\n## Tail\n\n- [fact] tail one",
        ))
        .await
        .unwrap();
    let domain = store
        .lock()
        .await
        .domain_id("notes")
        .await
        .unwrap()
        .unwrap();
    // Stores the source again as CRLF bytes and hands back their checksum.
    let as_crlf = || async {
        let store = store.lock().await;
        let row = store
            .all_engram_contents(domain)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.path == "crlf-source.md")
            .unwrap();
        let crlf = row.content.replace("\r\n", "\n").replace('\n', "\r\n");
        store
            .upsert_engram(domain, &rewritten(&row.path, &crlf))
            .await
            .unwrap();
        sha_hex(&crlf)
    };
    let split = |section: &str, title: &str, expected_checksum: Option<String>| SplitParams {
        domain: "notes".to_string(),
        identifier: "crlf-source".to_string(),
        title: title.to_string(),
        folder: None,
        observations: Vec::new(),
        sections: vec![section.to_string()],
        expected_checksum,
    };

    as_crlf().await;
    engine
        .split_engram(&split("## Sec", "Sec Moved", None))
        .await
        .expect("an unguarded split of a CRLF section lands");
    let sum = as_crlf().await;
    engine
        .split_engram(&split("## Tail", "Tail Moved", Some(sum)))
        .await
        .expect("a guarded split of a CRLF section lands");

    let store = store.lock().await;
    let rows = store.all_engram_contents(domain).await.unwrap();
    let text = |path: &str| {
        rows.iter()
            .find(|r| r.path == path)
            .unwrap_or_else(|| panic!("no {path}"))
            .content
            .clone()
    };
    let source = text("crlf-source.md");
    assert!(
        !source.contains("sec one") && !source.contains("tail one"),
        "{source}"
    );
    assert!(source.contains("- [fact] other one"), "{source}");
    assert!(text("sec-moved.md").contains("- [fact] sec one"));
    assert!(text("tail-moved.md").contains("- [fact] tail one"));
}

both_backends!(
    a_crlf_section_split_lands_guarded_or_not,
    crlf_section_split
);

/// Turso has no second writer to race with, so what applies there is the
/// sequential half: an unguarded edit lands on whatever is stored, and a
/// guarded one against text that moved on is refused.
#[tokio::test]
async fn unguarded_and_guarded_virtual_edits_on_turso() {
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let engine = virtual_engine(Arc::clone(&store));
    engine
        .write_engram(&write_params("Race", "The race body.\n\n- [fact] first"))
        .await
        .unwrap();
    let (domain, row) = {
        let store = store.lock().await;
        let domain = store.domain_id("notes").await.unwrap().unwrap();
        (
            domain,
            store.all_engram_contents(domain).await.unwrap().remove(0),
        )
    };
    let read_sha = row.sha256.clone();
    {
        let store = store.lock().await;
        store
            .upsert_engram(
                domain,
                &rewritten(&row.path, &format!("{}- [fact] from b\n", row.content)),
            )
            .await
            .unwrap();
    }
    engine
        .edit_engram(&append("race", "- [fact] from a", None))
        .await
        .unwrap();
    let err = engine
        .edit_engram(&append("race", "- [fact] guarded a", Some(read_sha)))
        .await
        .expect_err("stale");
    assert!(matches!(err, EngineError::Conflict(_)), "{err}");
    let stored = {
        let store = store.lock().await;
        store
            .engram_content(domain, &row.path)
            .await
            .unwrap()
            .unwrap()
    };
    assert!(
        stored.contains("from b") && stored.contains("from a"),
        "{stored}"
    );
    assert!(!stored.contains("guarded a"), "{stored}");
}

/// Stage a virtual domain as an older parser left it: the wrapped bullet's
/// observation is a fragment without its tag, the stamp is generation 0 and
/// the stored document is untouched.
async fn stage_old_parse(store: &Arc<StoreLock<dyn Store>>) -> crystalline_index::DomainId {
    let store = store.lock().await;
    let domain = store.domain_id("notes").await.unwrap().unwrap();
    let rows = store.all_engram_contents(domain).await.unwrap();
    let row = rows.iter().find(|r| r.content.contains("#purge")).unwrap();
    let stamp = store.file_stamps(domain).await.unwrap()[&row.path].clone();
    let engram = crystalline_core::parse_engram(&row.content).unwrap();
    let mut record = crystalline_index::EngramRecord::from_engram(&engram, &row.path, stamp);
    record.content = row.content.clone();
    let obs = record
        .observations
        .iter_mut()
        .find(|o| o.tags.contains(&"purge".to_string()))
        .expect("the wrapped bullet carries #purge");
    obs.content = "the purge runs before every mix swap,".to_string();
    obs.tags.clear();
    store.upsert_engram(domain, &record).await.unwrap();
    store.set_parse_generation(domain, 0).await.unwrap();
    domain
}

async fn purge_count(store: &Arc<StoreLock<dyn Store>>) -> i64 {
    store
        .lock()
        .await
        .vocabulary(Some("notes"), None)
        .await
        .unwrap()
        .tags
        .iter()
        .find(|t| t.name == "purge")
        .map(|t| t.observations)
        .unwrap_or(0)
}

/// Write the wrapped bullet through a writable engine, stage it as an older
/// parser left it, then run the startup sync of a read-only engine over the
/// same store. Returns the stamp and the purge count after it.
async fn read_only_sync_over_old_parse(store: Arc<StoreLock<dyn Store>>) -> (u32, i64) {
    virtual_engine(store.clone())
        .write_engram(&write_params(
            "Purge",
            "The purge rules.\n\n- [fact] the purge runs before every mix swap,\n  which is why the swap waits for night #purge\n",
        ))
        .await
        .unwrap();
    assert_eq!(purge_count(&store).await, 1);
    let domain = stage_old_parse(&store).await;
    assert_eq!(purge_count(&store).await, 0);
    virtual_engine(store.clone())
        .with_read_only(true)
        .sync(None)
        .await
        .unwrap();
    let generation = store.lock().await.parse_generation(domain).await.unwrap();
    (generation, purge_count(&store).await)
}

/// Decision D3: a read-only instance on a shared database leaves the reparse
/// of a virtual domain to a writable instance, so the stamp and the rows stay.
#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_only_instance_on_a_shared_database_does_not_reparse_virtual_domains() {
    let Some(scratch) = crate::support::scratch_schema("ctv") else {
        return;
    };
    let pg = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(pg));
    let (generation, purge) = read_only_sync_over_old_parse(store.clone()).await;
    assert_eq!(generation, 0, "the generation stays where it was");
    assert_eq!(purge, 0, "the rows are unchanged");

    // A writable instance of the same database does the reparse.
    virtual_engine(store.clone()).sync(None).await.unwrap();
    assert_eq!(purge_count(&store).await, 1);

    drop(store);
}

/// The twin: a read-only instance on its own index reparses as before.
#[tokio::test]
async fn a_read_only_instance_on_its_own_index_still_reparses() {
    let store = TursoStore::open_in_memory().await.unwrap();
    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
    let (generation, purge) = read_only_sync_over_old_parse(store).await;
    assert_eq!(generation, crystalline_core::PARSE_GENERATION);
    assert_eq!(purge, 1);
}

// --- inbound references on delete ---------------------------------------------

/// An engine over two virtual domains, `notes` and `ops`, so a reference can
/// cross from one to the other.
fn two_virtual_domains(store: Arc<StoreLock<dyn Store>>) -> Engine {
    let mut cfg = GlobalConfig::default();
    for name in ["notes", "ops"] {
        cfg.domains
            .insert(name.to_string(), DomainEntry::virtual_domain());
    }
    Engine::new(store, cfg, None, None)
}

/// The targets of a domain's pending references, judged by the stored
/// `to_id` (`unresolved_refs` with no actor is the domain's own queue).
async fn pending_targets(store: &Arc<StoreLock<dyn Store>>, domain: &str) -> Vec<String> {
    let store = store.lock().await;
    let id = store
        .domain_id(domain)
        .await
        .unwrap()
        .expect("the domain has an index row");
    store
        .unresolved_refs(id, None)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.target)
        .collect()
}

/// One engram linked from its own domain and from another, by a prose link
/// and a relation. Deleting it leaves every one of those references pending,
/// in both domains; restoring it binds them all again, and so does a new
/// engram written at the same address after a second delete.
async fn delete_unbinds_inbound_references(store: Arc<StoreLock<dyn Store>>) {
    let engine = two_virtual_domains(store.clone());

    let target = engine
        .write_engram(&write_params(
            "Target Note",
            "the engram both domains point at",
        ))
        .await
        .unwrap();
    let path = target["path"].as_str().unwrap().to_string();
    engine
        .write_engram(&write_params(
            "Neighbour",
            "see [[Target Note]] for the details\n\n- relates_to [[Target Note]]",
        ))
        .await
        .unwrap();
    engine
        .write_engram(&WriteParams {
            domain: "ops".to_string(),
            ..write_params(
                "Runbook",
                "the steps follow [[notes:Target Note]]\n\n- relates_to [[notes:Target Note]]",
            )
        })
        .await
        .unwrap();
    assert!(
        pending_targets(&store, "notes").await.is_empty(),
        "bound before"
    );
    assert!(
        pending_targets(&store, "ops").await.is_empty(),
        "bound before"
    );

    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "target-note".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let content = read["content"].as_str().unwrap().to_string();
    let delete = DeleteParams {
        identifier: "target-note".to_string(),
        domain: "notes".to_string(),
        expected_checksum: None,
    };
    engine.delete_engram(&delete).await.unwrap();

    // Pending in both domains, never bound to an id nobody holds.
    for domain in ["notes", "ops"] {
        let pending = pending_targets(&store, domain).await;
        assert!(
            pending.len() >= 2,
            "the link and the relation in '{domain}' read as pending: {pending:?}"
        );
        assert!(
            pending.iter().all(|t| t.ends_with("Target Note")),
            "{domain}: {pending:?}"
        );
    }

    // A restore binds both domains again.
    engine
        .restore_engram("notes", &path, &content, &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(
        pending_targets(&store, "notes").await.is_empty(),
        "rebound in its own domain"
    );
    assert!(
        pending_targets(&store, "ops").await.is_empty(),
        "rebound across domains"
    );

    // So does a new engram at the same address after another delete.
    engine.delete_engram(&delete).await.unwrap();
    assert!(!pending_targets(&store, "ops").await.is_empty());
    engine
        .write_engram(&write_params("Target Note", "written again"))
        .await
        .unwrap();
    assert!(pending_targets(&store, "notes").await.is_empty());
    assert!(pending_targets(&store, "ops").await.is_empty());
}
both_backends!(
    deleting_an_engram_unbinds_the_links_to_it_in_every_domain,
    delete_unbinds_inbound_references
);

/// A link and a relation from `ops` into `notes`. Unregistering `notes` the
/// way `remove_domain` does leaves both of them pending in `ops`, never bound
/// to an engram id the cleared domain no longer holds.
async fn unregister_unbinds_inbound_references(store: Arc<StoreLock<dyn Store>>) {
    // A removal persists the config, so it gets a file of its own under a
    // temp folder rather than the machine's global one.
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = GlobalConfig::default();
    for name in ["notes", "ops"] {
        cfg.domains
            .insert(name.to_string(), DomainEntry::virtual_domain());
    }
    let config_path = tmp.path().join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let engine = Engine::new(store.clone(), cfg, None, Some(config_path))
        .with_state_dir(tmp.path().join("state"));
    engine
        .write_engram(&write_params("Target Note", "the engram ops points at"))
        .await
        .unwrap();
    engine
        .write_engram(&WriteParams {
            domain: "ops".to_string(),
            ..write_params(
                "Runbook",
                "the steps follow [[notes:Target Note]]\n\n- relates_to [[notes:Target Note]]",
            )
        })
        .await
        .unwrap();
    assert!(
        pending_targets(&store, "ops").await.is_empty(),
        "bound before"
    );

    engine
        .unregister_domain("notes", &Scope::Unrestricted, true, &[])
        .await
        .unwrap();

    let pending = pending_targets(&store, "ops").await;
    assert!(
        pending.len() >= 2,
        "the link and the relation in 'ops' read as pending: {pending:?}"
    );
    assert!(
        pending.iter().all(|t| t.ends_with("Target Note")),
        "ops: {pending:?}"
    );
}
both_backends!(
    unregistering_a_domain_unbinds_the_links_into_it,
    unregister_unbinds_inbound_references
);

// --- import into a read-only virtual domain -----------------------------------

/// `domain import` is a write like any other: a read-only virtual domain
/// refuses it, a dry run included. An import with `--overwrite` that replaces
/// the MANIFEST with `read_only: on` runs the switch-on check as the machine
/// owner, who passes, and the flag holds at once.
async fn import_meets_the_read_only_flag(store: Arc<StoreLock<dyn Store>>) {
    let engine = virtual_engine(store);
    let manifest = "---\ntype: manifest\ntitle: notes\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# notes\n\n## Scope\n\n- Everything about notes\n\n## When to Use\n\n- Route here for notes questions\n";
    let src = tempfile::tempdir().unwrap();
    std::fs::write(src.path().join("MANIFEST.md"), manifest).unwrap();
    engine
        .import_domain("notes", src.path(), false, false)
        .await
        .unwrap();
    assert!(!engine.domain_is_read_only("notes").await);

    let locked = manifest.replacen("\n---\n", "\nread_only: on\n---\n", 1);
    std::fs::write(src.path().join("MANIFEST.md"), &locked).unwrap();
    let report = engine
        .import_domain("notes", src.path(), true, false)
        .await
        .unwrap();
    assert_eq!(report["files_written"], 1, "{report}");
    assert!(
        engine.domain_is_read_only("notes").await,
        "the imported MANIFEST holds at once"
    );

    let more = tempfile::tempdir().unwrap();
    std::fs::write(
        more.path().join("one.md"),
        "---\ntype: engram\ntitle: One\npermalink: one\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# One\n\nbody one\n",
    )
    .unwrap();
    for dry_run in [true, false] {
        let err = engine
            .import_domain("notes", more.path(), false, dry_run)
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::DomainReadOnly(_)), "{err}");
    }
}
both_backends!(
    an_import_meets_the_read_only_flag,
    import_meets_the_read_only_flag
);
