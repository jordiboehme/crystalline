//! Shared-database collaboration tests: two instances over one database.
//!
//! Each body shares a single `Arc<StoreLock<dyn Store>>` between two engines with
//! distinct instance ids, which is exactly two workers against one shared
//! database: the host lock, the non-host refusal, the database-served read, the
//! virtual-domain cross-instance write and the stale-checksum conflict, and the
//! `--take-over` host migration. Runs against Turso (in-memory, always; the one
//! store is shared through the `Arc`) and Postgres (a fresh per-test schema, both
//! engines opening the same tables, when `CRYSTALLINE_TEST_POSTGRES_URL` is set;
//! skipped with a note otherwise).

use std::sync::Arc;

use crystalline_core::config::{DomainEntry, GlobalConfig};
use crystalline_index::{Store, StoreLock, TursoStore};
use crystalline_service::Scope;
use crystalline_service::engine::{Engine, EngineError};
use crystalline_service::params::*;

/// Run a body against Turso (always) and Postgres (when configured). The body is
/// handed one shared store; it clones the `Arc` for each of the two engines.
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
                if let Some(scratch) = crate::support::scratch_schema("ctc") {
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

fn manifest(title: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: {title}\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {title}\n\n## Scope\n\n- covers things\n\n## When to Use\n\n- when routing\n"
    )
}

fn engram(title: &str, permalink: &str, body: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {title}\n\n{body}\n"
    )
}

fn write_params(domain: &str, title: &str, content: &str) -> WriteParams {
    WriteParams {
        path: None,
        base64: None,
        domain: domain.to_string(),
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

fn edit_params(
    identifier: &str,
    domain: &str,
    content: &str,
    expected_checksum: Option<String>,
) -> EditParams {
    EditParams {
        identifier: identifier.to_string(),
        domain: domain.to_string(),
        operation: "append".to_string(),
        content: Some(content.to_string()),
        key: None,
        value: None,
        values: None,
        section: None,
        find_text: None,
        expected_replacements: None,
        include_subsections: false,
        expected_checksum,
        ack_scope: None,
        share_link: None,
        model: None,
    }
}

async fn collaboration_flow(store: Arc<StoreLock<dyn Store>>) {
    // One config both instances share: a file domain (real directory) and a
    // virtual domain. Two engines over the one store are two workers on one DB.
    let tmp = tempfile::tempdir().unwrap();
    let eng_dir = tmp.path().join("eng");
    std::fs::create_dir_all(&eng_dir).unwrap();
    std::fs::write(eng_dir.join("MANIFEST.md"), manifest("Eng")).unwrap();
    std::fs::write(
        eng_dir.join("alpha.md"),
        engram("Alpha", "alpha", "hosted file body about turbines"),
    )
    .unwrap();

    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("eng".to_string(), DomainEntry::file(eng_dir.clone()));
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());

    let engine_a =
        Engine::new(store.clone(), cfg.clone(), None, None).with_instance_id("inst-a".to_string());
    let engine_b =
        Engine::new(store.clone(), cfg.clone(), None, None).with_instance_id("inst-b".to_string());

    // A hosts and syncs the file domain: it claims the host lock and indexes it.
    engine_a.sync(None).await.unwrap();
    // domain_stats (through A) shows A hosts eng.
    let a_domains = engine_a
        .list_domains(&ListDomainsParams::default(), &Scope::Unrestricted)
        .await
        .unwrap();
    let eng_entry = a_domains["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "eng")
        .unwrap();
    assert_eq!(eng_entry["host"]["instance_id"], "inst-a");
    assert_eq!(
        eng_entry["host"]["label"], "inst-a",
        "no name given: the id"
    );
    assert_eq!(eng_entry["host"]["hosted_here"], true);

    // B is refused a named sync of the hosted file domain, error naming A.
    match engine_b.sync(Some("eng")).await {
        Err(EngineError::Conflict(msg)) => {
            assert!(msg.contains("inst-a"), "refusal names the host: {msg}");
            assert!(msg.contains("--take-over"), "refusal hints takeover: {msg}");
        }
        other => panic!("B's sync of a hosted domain must be refused, got {other:?}"),
    }

    // Remove the on-disk engram so B genuinely reads it from the shared database
    // (a non-host holds none of A's files); the row survives because A never
    // re-syncs in this test.
    std::fs::remove_file(eng_dir.join("alpha.md")).unwrap();

    // B searches A's hosted domain from the database.
    let hits = engine_b
        .search_engrams(
            &SearchParams {
                query: Some("turbines".to_string()),
                ..SearchParams::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(hits["total"], 1, "B searches A's hosted domain from the DB");

    // B reads A's engram, served from the database content column (file gone).
    let read = engine_b
        .read_engram(
            &ReadParams {
                identifier: "alpha".to_string(),
                domain: Some("eng".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        read["content"]
            .as_str()
            .unwrap()
            .contains("hosted file body about turbines"),
        "B reads A's engram from the database"
    );

    // B writes into the shared virtual domain (no host lock); A sees it.
    engine_b
        .write_engram(&write_params(
            "notes",
            "Shared Insight",
            "a virtual engram about photosynthesis",
        ))
        .await
        .unwrap();
    let a_hits = engine_a
        .search_engrams(
            &SearchParams {
                query: Some("photosynthesis".to_string()),
                ..SearchParams::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(a_hits["total"], 1, "A searches B's virtual engram");

    // A stale-checksum edit conflicts: B reads, A moves the engram on, B's edit
    // with the now-stale checksum is refused.
    let b_read = engine_b
        .read_engram(
            &ReadParams {
                identifier: "shared-insight".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let stale = b_read["checksum"].as_str().unwrap().to_string();
    engine_a
        .edit_engram(&edit_params(
            "shared-insight",
            "notes",
            "A's addition",
            None,
        ))
        .await
        .unwrap();
    let conflict = engine_b
        .edit_engram(&edit_params(
            "shared-insight",
            "notes",
            "B's stale change",
            Some(stale),
        ))
        .await;
    assert!(
        matches!(conflict, Err(EngineError::Conflict(_))),
        "a stale virtual edit across instances conflicts, got {conflict:?}"
    );

    // B migrates hosting with --take-over and acquires the file domain.
    let taken = engine_b.sync_take_over(Some("eng"), true).await.unwrap();
    // alpha.md is gone from the disk B walks. On a shared database B's disk
    // may simply lack what A wrote, so the row stays and is reported as only
    // on A until a person copies the folder over or accepts the disk (Task
    // 50); on Turso one instance owns the database and the walk deletes it.
    let report = &taken["reports"][0];
    let status = engine_b.status_report().await.unwrap();
    let eng_stats = status["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "eng")
        .unwrap();
    if engine_b.store().lock().await.shares_database() {
        assert_eq!(report["deleted"], 0, "{report}");
        let elsewhere = serde_json::json!({
            "previous_host": "inst-a",
            "engrams": 1,
            "attachments": 0,
            "pages": 0,
            "files": 0,
        });
        assert_eq!(report["only_elsewhere"], elsewhere, "{report}");
        assert_eq!(eng_stats["only_elsewhere"], elsewhere, "{status}");
    } else {
        assert_eq!(report["deleted"], 1, "{report}");
        assert!(report["only_elsewhere"].is_null(), "{report}");
        assert!(eng_stats["only_elsewhere"].is_null(), "{status}");
    }
    let b_domains = engine_b
        .list_domains(&ListDomainsParams::default(), &Scope::Unrestricted)
        .await
        .unwrap();
    let eng_after = b_domains["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "eng")
        .unwrap();
    assert_eq!(eng_after["host"]["instance_id"], "inst-b");
    assert_eq!(eng_after["host"]["hosted_here"], true);

    // With B now hosting, A's named sync is refused, naming B.
    match engine_a.sync(Some("eng")).await {
        Err(EngineError::Conflict(msg)) => {
            assert!(
                msg.contains("inst-b"),
                "after takeover the host is B: {msg}"
            );
        }
        other => panic!("after B takes over, A must be refused, got {other:?}"),
    }
}
both_backends!(
    two_instances_collaborate_over_one_database,
    collaboration_flow
);

/// A non-host never rebuilds the host's rows out from under it, and under a
/// forced reindex that now means something sharper than before: the skip has to
/// happen before the domain is stamped, or a domain nobody rebuilt would carry
/// a rebuild marker forever.
///
/// The claim moved into the shared driver's `before_domain` hook when the two
/// reindex loops were collapsed, so this pins the branch at its new home: B's
/// forced reindex of a domain A hosts writes no report for it, leaves its rows
/// alone and leaves it unmarked.
async fn a_forced_reindex_skips_a_domain_another_instance_hosts(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    let eng_dir = tmp.path().join("eng");
    std::fs::create_dir_all(&eng_dir).unwrap();
    std::fs::write(eng_dir.join("MANIFEST.md"), manifest("Eng")).unwrap();
    std::fs::write(
        eng_dir.join("alpha.md"),
        engram("Alpha", "alpha", "hosted file body about turbines"),
    )
    .unwrap();

    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("eng".to_string(), DomainEntry::file(eng_dir.clone()));

    let engine_a =
        Engine::new(store.clone(), cfg.clone(), None, None).with_instance_id("inst-a".to_string());
    let engine_b =
        Engine::new(store.clone(), cfg.clone(), None, None).with_instance_id("inst-b".to_string());

    // A hosts and indexes it.
    engine_a.sync(None).await.unwrap();

    let result = engine_b.reindex(true).await.unwrap();
    let reports = result["reports"].as_array().cloned().unwrap_or_default();
    assert!(
        reports.is_empty(),
        "B rebuilt nothing: the domain A hosts is not its to rebuild, got {result}"
    );

    let store = store.lock().await;
    let stats = store.domain_stats().await.unwrap();
    let eng = stats.iter().find(|d| d.name == "eng").expect("domain eng");
    assert_eq!(eng.engrams, 2, "A's rows are untouched");
    assert!(
        eng.rebuild_started.is_none(),
        "a domain that was skipped was never stamped as rebuilding"
    );
    assert_eq!(
        eng.host_instance_id.as_deref(),
        Some("inst-a"),
        "and the host lock still belongs to A"
    );
}
both_backends!(
    a_forced_reindex_leaves_a_domain_another_instance_hosts_alone,
    a_forced_reindex_skips_a_domain_another_instance_hosts
);
