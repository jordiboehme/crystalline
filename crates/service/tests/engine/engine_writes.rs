//! Engine-level tests for the Group A write verbs: full-document save, guided
//! retirement, checksum-guarded delete and manifest save. Endpoint behavior
//! (status codes, ETags) lives in rest_write_api.rs; this file pins the verbs.

use std::sync::Arc;

use crystalline_core::config::{DomainEntry, GlobalConfig, ResponseFormat, ServiceConfig};
use crystalline_index::TursoStore;
use crystalline_index::{SearchOrder, StoreLock};
use crystalline_service::DomainAccess;
use crystalline_service::Engine;
use crystalline_service::Scope;
use crystalline_service::engine::EngineError;
use crystalline_service::params::{
    DeleteParams, EditParams, ReadParams, RetireParams, SaveParams, SearchParams, SplitParams,
};
use crystalline_service::rest::{AuthStore, Role};

const ALPHA: &str = "---\ntype: engram\ntitle: Alpha\npermalink: alpha\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Alpha\n\nA rule about alpha.\n";

/// A file domain `eng` holding MANIFEST + alpha, synced into an in-memory
/// store: the same construction rest_api.rs uses, trimmed to what write tests
/// need.
async fn engine_fixture() -> (tempfile::TempDir, Arc<Engine>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig::default();
    let dir = root.join("eng");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n",
    )
    .unwrap();
    std::fs::write(dir.join("alpha.md"), ALPHA).unwrap();
    cfg.domains
        .insert("eng".to_string(), DomainEntry::file(dir));
    cfg.domains
        .insert("scratch".to_string(), DomainEntry::virtual_domain());
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        Some(config_path),
    ));
    engine.sync(None).await.unwrap();
    (tmp, engine)
}

/// The checksum a read reports, which is the save's CAS token.
async fn checksum_of(engine: &Engine, domain: &str, identifier: &str) -> (String, String) {
    let read = engine
        .read_engram(
            &ReadParams {
                identifier: identifier.to_string(),
                domain: Some(domain.to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    (
        read["checksum"].as_str().unwrap().to_string(),
        read["content"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn save_writes_the_exact_bytes_and_moves_the_checksum() {
    let (tmp, engine) = engine_fixture().await;
    let (checksum, content) = checksum_of(&engine, "eng", "alpha").await;

    let edited = content.replace("A rule about alpha.", "A sharper rule about alpha.");
    let saved = engine
        .save_engram(
            &SaveParams {
                domain: "eng".to_string(),
                identifier: "alpha".to_string(),
                content: edited.clone(),
                expected_checksum: checksum,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(saved["permalink"], "alpha");

    // Files are truth: the exact bytes landed, nothing was reserialized.
    let on_disk = std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap();
    assert_eq!(on_disk, edited);
    // And the read now reports the new checksum, which is the saved one.
    let (after, _) = checksum_of(&engine, "eng", "alpha").await;
    assert_eq!(saved["checksum"].as_str().unwrap(), after);
}

/// The fidelity property at the engine layer: saving what was read, unedited,
/// is byte-identical on disk.
#[tokio::test]
async fn a_zero_edit_save_is_byte_identical() {
    let (tmp, engine) = engine_fixture().await;
    let before = std::fs::read(tmp.path().join("eng/alpha.md")).unwrap();
    let (checksum, content) = checksum_of(&engine, "eng", "alpha").await;
    engine
        .save_engram(
            &SaveParams {
                domain: "eng".to_string(),
                identifier: "alpha".to_string(),
                content,
                expected_checksum: checksum,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(tmp.path().join("eng/alpha.md")).unwrap(),
        before
    );
}

/// **The permalink-collision message is an interface, not just prose.**
///
/// Every surface hands this error to the caller as it is, and an agent reads
/// the colliding permalink and the `overwrite` hint out of it to decide what
/// to do next, so its wording is pinned here, where a rewording breaks loudly
/// beside the sentence being reworded.
#[tokio::test]
async fn a_permalink_collision_names_the_permalink_and_the_overwrite_hint() {
    let (_tmp, engine) = engine_fixture().await;

    // `alpha.md` is in the fixture, so a second Alpha collides with it.
    let err = engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "eng".to_string(),
            title: "Alpha".to_string(),
            content: Some("A second rule about alpha.".to_string()),
            folder: None,
            engram_type: None,
            tags: vec![],
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap_err();

    let message = err.to_string();
    assert!(
        message.contains("already exists in domain"),
        "the collision is named as one: {message}"
    );
    assert!(
        message.contains("permalink 'alpha'"),
        "the permalink, quoted: {message}"
    );
    assert!(
        message.contains("pass overwrite=true to replace"),
        "and the hint every peer gets: {message}"
    );
}

/// A stale token is refused on a FILE domain too - this is what the spec's
/// "the engine's expected_checksum path enforces it" adds over slice 1, where
/// file-domain edits ignored the token. The wording is pinned because the REST
/// layer keys its 412 on it.
#[tokio::test]
async fn a_stale_save_is_a_conflict_on_file_and_virtual_domains() {
    let (_tmp, engine) = engine_fixture().await;
    let err = engine
        .save_engram(
            &SaveParams {
                domain: "eng".to_string(),
                identifier: "alpha".to_string(),
                content: ALPHA.replace("stable", "draft"),
                expected_checksum:
                    "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("stale edit"), "{err}");

    // Virtual: seed an engram, then save with a stale token.
    engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "scratch".to_string(),
            title: "Note".to_string(),
            content: Some("A note.".to_string()),
            folder: None,
            engram_type: None,
            tags: vec![],
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    let (_, content) = checksum_of(&engine, "scratch", "note").await;
    let err = engine
        .save_engram(
            &SaveParams {
                domain: "scratch".to_string(),
                identifier: "note".to_string(),
                content,
                expected_checksum: "not-the-checksum".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("stale edit"), "{err}");
}

/// The MCP promise made true on files: an edit that presents the checksum of
/// the version it read is refused once the content moved on, on BOTH storage
/// kinds. The file arm compares inside the same per-path lock the save takes,
/// and speaks through stale_edit_message so the REST layer's "stale edit"
/// seam holds. An edit with no checksum stays last-write-wins, unchanged.
#[tokio::test]
async fn a_stale_edit_is_a_conflict_on_file_and_virtual_domains() {
    let (_tmp, engine) = engine_fixture().await;

    // File domain: a stale token refuses, the honest token lands.
    let stale: crystalline_service::params::EditParams =
        serde_json::from_value(serde_json::json!({
            "identifier": "alpha",
            "domain": "eng",
            "operation": "append",
            "content": "A late thought.",
            "expected_checksum": "0000000000000000000000000000000000000000000000000000000000000000",
        }))
        .unwrap();
    let err = engine.edit_engram(&stale).await.unwrap_err();
    assert!(err.to_string().contains("stale edit"), "{err}");

    let (checksum, _) = checksum_of(&engine, "eng", "alpha").await;
    let fresh: crystalline_service::params::EditParams =
        serde_json::from_value(serde_json::json!({
            "identifier": "alpha",
            "domain": "eng",
            "operation": "append",
            "content": "A timely thought.",
            "expected_checksum": checksum,
        }))
        .unwrap();
    engine.edit_engram(&fresh).await.unwrap();

    // And with no token at all: last-write-wins, exactly as before.
    let unguarded: crystalline_service::params::EditParams =
        serde_json::from_value(serde_json::json!({
            "identifier": "alpha",
            "domain": "eng",
            "operation": "append",
            "content": "An unguarded thought.",
        }))
        .unwrap();
    engine.edit_engram(&unguarded).await.unwrap();

    // Virtual domain: the seam already held; pin it beside the file case.
    engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "scratch".to_string(),
            title: "Note".to_string(),
            content: Some("A note.".to_string()),
            folder: None,
            engram_type: None,
            tags: vec![],
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    let stale_virtual: crystalline_service::params::EditParams =
        serde_json::from_value(serde_json::json!({
            "identifier": "note",
            "domain": "scratch",
            "operation": "append",
            "content": "A late thought.",
            "expected_checksum": "not-the-checksum",
        }))
        .unwrap();
    let err = engine.edit_engram(&stale_virtual).await.unwrap_err();
    assert!(err.to_string().contains("stale edit"), "{err}");
}

/// The other half of the hard gate: frontmatter that is present but is not
/// parseable YAML. The engine refuses it for the same reason - the reindex
/// that follows the write would have to swallow the same failure - while a
/// document that merely violates a verify rule (a missing tag, an inverted
/// validity window) is left to the validation endpoint to report.
#[tokio::test]
async fn a_save_with_unparseable_frontmatter_is_refused_without_writing() {
    let (tmp, engine) = engine_fixture().await;
    let before = std::fs::read(tmp.path().join("eng/alpha.md")).unwrap();
    let (checksum, _) = checksum_of(&engine, "eng", "alpha").await;
    let err = engine
        .save_engram(
            &SaveParams {
                domain: "eng".to_string(),
                identifier: "alpha".to_string(),
                content: "---\ntitle: [unclosed\n---\n\n# Alpha\n".to_string(),
                expected_checksum: checksum,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, crystalline_service::EngineError::Invalid(_)),
        "{err}"
    );
    assert_eq!(
        std::fs::read(tmp.path().join("eng/alpha.md")).unwrap(),
        before
    );
}

/// An empty frontmatter block is the same identity strip as a missing one,
/// wearing delimiters: `type`, `title`, `permalink`, `tags` and `status` are
/// all gone and the index falls back to the path slug. The gate refuses it for
/// the same reason it refuses a document with no block at all.
#[tokio::test]
async fn a_save_with_an_empty_frontmatter_block_is_refused_without_writing() {
    let (tmp, engine) = engine_fixture().await;
    let before = std::fs::read(tmp.path().join("eng/alpha.md")).unwrap();
    let (checksum, _) = checksum_of(&engine, "eng", "alpha").await;
    let err = engine
        .save_engram(
            &SaveParams {
                domain: "eng".to_string(),
                identifier: "alpha".to_string(),
                content: "---\n---\n\n# Alpha\n\nA rule about alpha.\n".to_string(),
                expected_checksum: checksum,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, crystalline_service::EngineError::Invalid(_)),
        "{err}"
    );
    assert_eq!(
        std::fs::read(tmp.path().join("eng/alpha.md")).unwrap(),
        before
    );
}

/// A document missing a tag is an E-family verify finding, not an unsavable
/// document: refusing it would make an engram that already carries the flaw
/// uneditable through the very editor meant to fix it.
#[tokio::test]
async fn a_save_that_only_violates_a_verify_rule_still_lands() {
    let (tmp, engine) = engine_fixture().await;
    let (checksum, content) = checksum_of(&engine, "eng", "alpha").await;
    let untagged = content.replace("tags:\n  - eng\n", "");
    engine
        .save_engram(
            &SaveParams {
                domain: "eng".to_string(),
                identifier: "alpha".to_string(),
                content: untagged.clone(),
                expected_checksum: checksum,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap(),
        untagged
    );
}

#[tokio::test]
async fn a_save_that_does_not_parse_is_refused_without_writing() {
    let (tmp, engine) = engine_fixture().await;
    let before = std::fs::read(tmp.path().join("eng/alpha.md")).unwrap();
    let (checksum, _) = checksum_of(&engine, "eng", "alpha").await;
    let err = engine
        .save_engram(
            &SaveParams {
                domain: "eng".to_string(),
                identifier: "alpha".to_string(),
                content: "not an engram at all".to_string(),
                expected_checksum: checksum,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, crystalline_service::EngineError::Invalid(_)),
        "{err}"
    );
    assert_eq!(
        std::fs::read(tmp.path().join("eng/alpha.md")).unwrap(),
        before
    );
}

#[tokio::test]
async fn retirement_sets_status_and_wires_the_supersede_pair() {
    let (tmp, engine) = engine_fixture().await;
    // A successor beside alpha.
    std::fs::write(
        tmp.path().join("eng/beta.md"),
        "---\ntype: engram\ntitle: Beta\npermalink: beta\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-02-01\n---\n\n# Beta\n\nThe sharper rule.\n",
    )
    .unwrap();
    engine.sync(None).await.unwrap();

    let out = engine
        .retire_engram(&RetireParams {
            domain: "eng".to_string(),
            identifier: "alpha".to_string(),
            status: "superseded".to_string(),
            successor: Some("beta".to_string()),
            valid_to: Some("2026-08-01".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(out["status"], "superseded");
    assert_eq!(out["successor"], "beta");

    let alpha = std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap();
    assert!(alpha.contains("status: superseded"), "{alpha}");
    assert!(alpha.contains("valid_to: 2026-08-01"), "{alpha}");
    assert!(alpha.contains("- superseded_by [[beta]]"), "{alpha}");
    let beta = std::fs::read_to_string(tmp.path().join("eng/beta.md")).unwrap();
    assert!(beta.contains("- supersedes [[alpha]]"), "{beta}");
}

/// The order the listing route names reaches the store: three dates and an
/// undated engram come back newest first, oldest first, and by name, with
/// the undated one last in both recorded directions.
#[tokio::test]
async fn a_listing_order_reaches_the_store() {
    let (tmp, engine) = engine_fixture().await;
    std::fs::write(
        tmp.path().join("eng/beta.md"),
        "---\ntype: engram\ntitle: Beta\npermalink: beta\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-02-01\n---\n\n# Beta\n\nLater.\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("eng/undated.md"),
        "---\ntype: engram\ntitle: Undated\npermalink: undated\ntags:\n  - eng\nstatus: stable\n---\n\n# Undated\n\nNo date.\n",
    )
    .unwrap();
    engine.sync(None).await.unwrap();

    async fn listed(engine: &Engine, order: SearchOrder) -> Vec<String> {
        let page = engine
            .search_engrams_under(
                &SearchParams {
                    domains: vec!["eng".to_string()],
                    limit: Some(10),
                    ..SearchParams::default()
                },
                None,
                order,
                &Scope::Unrestricted,
            )
            .await
            .unwrap();
        page["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["permalink"].as_str().unwrap().to_string())
            .collect()
    }

    // MANIFEST.md and alpha.md share 2026-01-01 and tie on the path, where
    // the capital sorts first.
    assert_eq!(
        listed(&engine, SearchOrder::RecordedDesc).await,
        ["beta", "manifest", "alpha", "undated"]
    );
    assert_eq!(
        listed(&engine, SearchOrder::RecordedAsc).await,
        ["manifest", "alpha", "beta", "undated"]
    );
    assert_eq!(
        listed(&engine, SearchOrder::PathAsc).await,
        ["manifest", "alpha", "beta", "undated"]
    );
    assert_eq!(
        listed(&engine, SearchOrder::PathDesc).await,
        ["undated", "beta", "alpha", "manifest"]
    );
}

/// Issue #65: an engram whose title's own first word ends in a colon.
///
/// `[[Log: Weekly Garden Notes]]` splits like `[[domain:Target]]` - the parser
/// is domain-agnostic and cannot tell the two apart - so a relation written by
/// title pointed at a domain called `Log` that nobody has, and the pair the
/// verb exists to wire came out broken. Every relation the engine writes for
/// itself names the permalink instead: it is the stable identity, and it never
/// carries a colon.
#[tokio::test]
async fn the_supersede_pair_links_by_permalink_so_a_colon_in_a_title_cannot_break_it() {
    let (tmp, engine) = engine_fixture().await;
    std::fs::write(
        tmp.path().join("eng/log-weekly.md"),
        "---\ntype: engram\ntitle: 'Log: Weekly Garden Notes'\npermalink: log-weekly\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-02-01\n---\n\n# Log: Weekly Garden Notes\n\nWhat the garden did this week.\n",
    )
    .unwrap();
    engine.sync(None).await.unwrap();

    engine
        .retire_engram(&RetireParams {
            domain: "eng".to_string(),
            identifier: "alpha".to_string(),
            status: "superseded".to_string(),
            successor: Some("log-weekly".to_string()),
            valid_to: None,
        })
        .await
        .unwrap();

    let alpha = std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap();
    assert!(alpha.contains("- superseded_by [[log-weekly]]"), "{alpha}");
    let successor = std::fs::read_to_string(tmp.path().join("eng/log-weekly.md")).unwrap();
    assert!(successor.contains("- supersedes [[alpha]]"), "{successor}");

    // Both halves resolve, which is the whole point: the title form did not.
    for (identifier, rel_type) in [("alpha", "superseded_by"), ("log-weekly", "supersedes")] {
        let read = engine
            .read_engram(
                &ReadParams {
                    identifier: identifier.to_string(),
                    domain: Some("eng".to_string()),
                    share_link: None,
                    include_images: None,
                },
                &Scope::Unrestricted,
            )
            .await
            .unwrap();
        let relation = read["relations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["rel_type"] == rel_type)
            .unwrap_or_else(|| panic!("{identifier} declares {rel_type}"));
        assert_eq!(relation["resolved"], true, "{identifier} {rel_type}");
    }
}

/// Issue #65, the half a person writes by hand: `[[Log: Weekly Garden Notes]]`
/// typed into an engram's prose and into a relation bullet.
///
/// The two tests around this one pin the pair the ENGINE writes, which names
/// permalinks and never carries a colon; this one pins the shape the fix
/// actually exists for. A prefix naming no registered domain means the whole
/// bracket text is a title at home, and a live instance resolves references in
/// SQL rather than in core, so nothing but a read on a synced engine says
/// whether the rule reached the running server.
#[tokio::test]
async fn a_hand_written_colon_title_resolves_through_read_engram() {
    let (tmp, engine) = engine_fixture().await;
    std::fs::write(
        tmp.path().join("eng/log-weekly.md"),
        "---\ntype: engram\ntitle: 'Log: Weekly Garden Notes'\npermalink: log-weekly\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-02-01\n---\n\n# Log: Weekly Garden Notes\n\nWhat the garden did this week.\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("eng/reader.md"),
        "---\ntype: engram\ntitle: Reader\npermalink: reader\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-02-02\n---\n\n# Reader\n\n- relates_to [[Log: Weekly Garden Notes]]\n\nAnd in prose, [[Log: Weekly Garden Notes]] again.\n",
    )
    .unwrap();
    engine.sync(None).await.unwrap();

    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "reader".to_string(),
                domain: Some("eng".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let relation = read["relations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["rel_type"] == "relates_to")
        .expect("reader declares relates_to");
    assert_eq!(
        relation["resolved"], true,
        "the hand-written relation resolves: {read}"
    );
    let link = read["links"]
        .as_array()
        .unwrap()
        .first()
        .expect("reader carries a prose link");
    assert_eq!(
        link["resolved"], true,
        "and so does the prose wikilink: {read}"
    );

    // From the other end: the engram with the colon title is told who points at
    // it, which is the same rows read from the other side.
    let target = engine
        .read_engram(
            &ReadParams {
                identifier: "log-weekly".to_string(),
                domain: Some("eng".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        target["inbound"]["count"].as_u64().unwrap_or(0) >= 2,
        "both references are counted inbound: {target}"
    );
}

/// A minimal create: everything but the title left at the default a caller who
/// names only a title and a body would get.
fn write_params(
    domain: &str,
    title: &str,
    content: &str,
) -> crystalline_service::params::WriteParams {
    crystalline_service::params::WriteParams {
        path: None,
        base64: None,
        domain: domain.to_string(),
        title: title.to_string(),
        content: Some(content.to_string()),
        folder: None,
        engram_type: None,
        tags: vec![],
        status: None,
        metadata: None,
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

/// A title holding a slash produces a nested permalink nobody asked for, and a
/// title holding a colon produces a link that reads as a cross-domain one. The
/// write still lands - both are legal titles - and the receipt says what
/// happened and what to write instead, because the alternative is an agent
/// discovering it weeks later through a link that will not resolve.
#[tokio::test]
async fn a_title_holding_a_slash_or_a_colon_is_named_in_the_receipt() {
    let (_tmp, engine) = engine_fixture().await;

    let slashed = engine
        .write_engram(&write_params("eng", "Q3/Q4 planning", "body"))
        .await
        .unwrap();
    assert_eq!(slashed["permalink"], "q3/q4-planning");
    let notices = slashed["notices"].as_array().expect("a notice rode along");
    let text = notices[0].as_str().unwrap();
    assert!(
        text.contains("q3/q4-planning"),
        "it names the permalink it produced: {text}"
    );
    assert!(
        text.contains("`folder: \"q3\"`") && text.contains("--folder q3"),
        "and a spelling a person can paste, on both surfaces they write from: {text}"
    );
    assert!(
        text.contains("the title `Q4 planning`"),
        "and the title back in the author's own words, not the slug it would \
         become: {text}"
    );

    let coloned = engine
        .write_engram(&write_params(
            "eng",
            "Murmur: the dispatch pipeline",
            "body",
        ))
        .await
        .unwrap();
    let text = coloned["notices"][0].as_str().unwrap();
    assert!(
        text.contains("Murmur"),
        "it names the prefix a link would read: {text}"
    );
    assert!(
        text.contains("`[[murmur-the-dispatch-pipeline]]`"),
        "and the bare permalink, which resolves at home whatever is registered: {text}"
    );
    assert!(
        text.contains("`[[eng:murmur-the-dispatch-pipeline]]`"),
        "and its cross-domain twin: {text}"
    );
    assert!(
        !text.contains("crystalline://"),
        "and never the scheme, which a wikilink splits at its own first colon: {text}"
    );

    // A trailing slash is not a nesting: `slugify` drops the empty segment, so
    // `TODO/` lands at `todo` and there is nothing to report.
    let trailing = engine
        .write_engram(&write_params("eng", "TODO/", "body"))
        .await
        .unwrap();
    assert_eq!(trailing["permalink"], "todo");
    assert!(trailing.get("notices").is_none(), "{trailing}");

    // Nor is a folder the caller asked for: the permalink is nested because
    // they said so, and a notice there would be noise on every deliberate
    // write.
    let mut foldered = write_params("eng", "Deliberate", "body");
    foldered.folder = Some("notes/deep".to_string());
    let foldered = engine.write_engram(&foldered).await.unwrap();
    assert_eq!(foldered["permalink"], "notes/deep/deliberate");
    assert!(foldered.get("notices").is_none(), "{foldered}");

    // A title whose colon is followed by nothing, and one whose prefix holds a
    // space, are not what a link reads as a domain prefix, so neither earns the
    // colon notice - the same three conditions `LinkTarget::parse` applies.
    let bare = engine
        .write_engram(&write_params("eng", "Deadline:", "body"))
        .await
        .unwrap();
    assert!(bare.get("notices").is_none(), "{bare}");
    let spaced = engine
        .write_engram(&write_params("eng", "Log entry: Monday", "body"))
        .await
        .unwrap();
    assert!(spaced.get("notices").is_none(), "{spaced}");

    // A plain title carries no notice at all: the key is absent rather than an
    // empty array, so nothing pays for a field it never uses.
    let plain = engine
        .write_engram(&write_params("eng", "Plain title", "body"))
        .await
        .unwrap();
    assert!(plain.get("notices").is_none(), "{plain}");
}

/// The folder and the title a slash notice tells the author to write instead,
/// lifted out of the sentence rather than retyped, so a test that follows the
/// remedy follows the notice and not a copy of it.
fn remedy_of(notice: &str) -> (String, String) {
    let folder = notice
        .split_once("folder: \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(folder, _)| folder.to_string())
        .unwrap_or_else(|| panic!("the notice names a folder to pass: {notice}"));
    let title = notice
        .split_once("with the title `")
        .and_then(|(_, rest)| rest.split_once('`'))
        .map(|(title, _)| title.to_string())
        .unwrap_or_else(|| panic!("the notice names a title to keep: {notice}"));
    (folder, title)
}

/// The slash remedy has to land where the write just said it landed, for every
/// title the notice fires on rather than only the tidy one.
///
/// `slugify` drops a segment that contributes nothing - empty, whitespace,
/// punctuation - while splitting the title does not, so the title's last
/// segment is not always the one that produced the permalink's last segment. A
/// remedy built from the wrong segment is either an empty pair of backticks
/// where the author's words belong, or a title that looks pasteable and
/// re-slugifies to a different engram. Both send a reader somewhere other than
/// the address the same sentence just quoted.
#[tokio::test]
async fn the_slash_remedy_lands_at_the_address_the_write_landed_at() {
    let (_tmp, engine) = engine_fixture().await;

    // The tidy case, a trailing slash, a punctuation-only last segment and a
    // whitespace-only one. Every one of them nests, so every one earns a
    // notice that has to be followable.
    for title in ["Q3/Q4 planning", "notes/2026/", "a/b/!!!", "a/b/ "] {
        // Overwriting throughout: two of these titles slugify to the same
        // address, which is the point of the case rather than an accident, and
        // a collision would end the loop before the notice was read.
        let mut probe = write_params("eng", title, "body");
        probe.overwrite = true;
        let written = engine.write_engram(&probe).await.unwrap();
        let permalink = written["permalink"].as_str().unwrap().to_string();
        let notice = written["notices"][0]
            .as_str()
            .unwrap_or_else(|| panic!("`{title}` landed nested, so it earns a notice: {written}"));
        let (folder, leaf) = remedy_of(notice);
        assert!(
            !leaf.is_empty(),
            "`{title}`: the remedy names the author's words, not an empty pair of \
             backticks: {notice}"
        );

        // Follow it: the folder as its own argument, the title the notice
        // handed back, and the same address it said the write landed at.
        let mut followed = write_params("eng", &leaf, "body");
        followed.folder = Some(folder.clone());
        followed.overwrite = true;
        let followed = engine.write_engram(&followed).await.unwrap();
        assert_eq!(
            followed["permalink"], permalink,
            "`{title}`: the remedy (folder `{folder}`, title `{leaf}`) has to land where the \
             write landed, or the notice sends its reader to a different engram"
        );
        assert!(
            followed.get("notices").is_none(),
            "`{title}`: and following it ends the notice rather than repeating it: {followed}"
        );
    }
}

/// The colon notice's own remedy, followed to the letter and then swept.
///
/// A notice that names a spelling which does not resolve manufactures exactly
/// the dangling reference it exists to prevent, and it would do it on an
/// agent's first obedient try. So every bracket form the sentence offers - each
/// one lifted out of the text rather than retyped here, so the test follows the
/// notice and not a copy of it - is written into a second engram, the domain is
/// synced, and V102 must find nothing.
#[tokio::test]
async fn the_colon_notices_remedy_is_a_link_that_resolves() {
    let (tmp, engine) = engine_fixture().await;

    let receipt = engine
        .write_engram(&write_params(
            "eng",
            "Murmur: the dispatch pipeline",
            "How dispatch works.",
        ))
        .await
        .unwrap();
    let notice = receipt["notices"][0]
        .as_str()
        .unwrap_or_else(|| panic!("the colon notice: {receipt}"));

    // Every `[[...]]` the sentence spells except the first, which is the shape
    // it is warning about. What is left is what it recommends.
    let offered: Vec<String> = notice
        .match_indices("[[")
        .filter_map(|(i, _)| {
            let rest = &notice[i + 2..];
            rest.find("]]").map(|end| rest[..end].to_string())
        })
        .skip(1)
        .collect();
    assert!(
        !offered.is_empty(),
        "the notice offers a spelling to write instead: {notice}"
    );

    let body: String = offered
        .iter()
        .map(|form| format!("A reader follows [[{form}]] here.\n\n"))
        .collect();
    std::fs::write(
        tmp.path().join("eng/reader.md"),
        format!(
            "---\ntype: engram\ntitle: Reader\npermalink: reader\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-02-02\n---\n\n# Reader\n\n{body}"
        ),
    )
    .unwrap();
    engine.sync(None).await.unwrap();

    let report = engine
        .evolve_detect(
            &crystalline_service::params::EvolveParams {
                domains: vec!["eng".to_string()],
                rules: vec!["V102".to_string()],
                ..Default::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        report["queue"].as_array().map(Vec::len),
        Some(0),
        "every spelling the notice offers resolves; it offered {offered:?}: {report}"
    );
}

/// The same rule on the other pair-writing verb, and the sharper case: the
/// engram carrying the colon is the SOURCE, so both bullets are affected.
#[tokio::test]
async fn split_links_by_permalink_so_a_colon_in_a_title_cannot_break_the_pair() {
    let (tmp, engine) = engine_fixture().await;
    std::fs::write(
        tmp.path().join("eng/log-weekly.md"),
        "---\ntype: engram\ntitle: 'Log: Weekly Garden Notes'\npermalink: log-weekly\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-02-01\n---\n\n# Log: Weekly Garden Notes\n\nWhat the garden did this week.\n\n- [fact] The beans went in on Tuesday\n- [fact] The compost bin was turned\n- [decision] The tomatoes stay under glass\n",
    )
    .unwrap();
    engine.sync(None).await.unwrap();
    let (checksum, _) = checksum_of(&engine, "eng", "log-weekly").await;
    let lines = observation_lines(&engine, "log-weekly", &["beans went in"]).await;

    engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "log-weekly".to_string(),
            title: "Sowing: What Went In".to_string(),
            folder: None,
            observations: lines,
            sections: Vec::new(),
            expected_checksum: Some(checksum),
        })
        .await
        .unwrap();

    let new = std::fs::read_to_string(tmp.path().join("eng/sowing-what-went-in.md")).unwrap();
    assert!(new.contains("- derived_from [[log-weekly]]"), "{new}");
    let source = std::fs::read_to_string(tmp.path().join("eng/log-weekly.md")).unwrap();
    assert!(
        source.contains("- split_into [[sowing-what-went-in]]"),
        "{source}"
    );

    for (identifier, rel_type) in [
        ("log-weekly", "split_into"),
        ("sowing-what-went-in", "derived_from"),
    ] {
        let read = engine
            .read_engram(
                &ReadParams {
                    identifier: identifier.to_string(),
                    domain: Some("eng".to_string()),
                    share_link: None,
                    include_images: None,
                },
                &Scope::Unrestricted,
            )
            .await
            .unwrap();
        let relation = read["relations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["rel_type"] == rel_type)
            .unwrap_or_else(|| panic!("{identifier} declares {rel_type}"));
        assert_eq!(relation["resolved"], true, "{identifier} {rel_type}");
    }
}

/// A re-retirement recognizes the bullet the older engine wrote.
///
/// The pair used to be wired by title and is wired by permalink now, so an
/// archive holds both spellings. Recognizing only the new one would append a
/// second bullet saying exactly what the first already says, every time
/// somebody re-ran a retirement.
#[tokio::test]
async fn a_re_retirement_recognizes_a_supersede_bullet_written_by_title() {
    let (tmp, engine) = engine_fixture().await;
    std::fs::write(
        tmp.path().join("eng/beta.md"),
        "---\ntype: engram\ntitle: Beta\npermalink: beta\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-02-01\n---\n\n# Beta\n\nThe sharper rule.\n\n- supersedes [[Alpha]]\n",
    )
    .unwrap();
    // Alpha as an older retirement left it: already retired, already declaring
    // its successor, in the title spelling.
    let alpha_path = tmp.path().join("eng/alpha.md");
    let alpha_before = std::fs::read_to_string(&alpha_path)
        .unwrap()
        .replace("status: stable", "status: superseded")
        + "\n- superseded_by [[Beta]]\n";
    std::fs::write(&alpha_path, &alpha_before).unwrap();
    engine.sync(None).await.unwrap();

    engine
        .retire_engram(&RetireParams {
            domain: "eng".to_string(),
            identifier: "alpha".to_string(),
            status: "superseded".to_string(),
            successor: Some("beta".to_string()),
            valid_to: None,
        })
        .await
        .unwrap();

    let alpha = std::fs::read_to_string(&alpha_path).unwrap();
    assert_eq!(alpha.matches("- superseded_by [[").count(), 1, "{alpha}");
    assert!(alpha.contains("- superseded_by [[Beta]]"), "{alpha}");
    let beta = std::fs::read_to_string(tmp.path().join("eng/beta.md")).unwrap();
    assert_eq!(beta.matches("- supersedes [[").count(), 1, "{beta}");
    assert!(beta.contains("- supersedes [[Alpha]]"), "{beta}");
}

#[tokio::test]
async fn retirement_validates_status_successor_and_date() {
    let (_tmp, engine) = engine_fixture().await;
    let retire = |status: &str, successor: Option<&str>, valid_to: Option<&str>| RetireParams {
        domain: "eng".to_string(),
        identifier: "alpha".to_string(),
        status: status.to_string(),
        successor: successor.map(str::to_string),
        valid_to: valid_to.map(str::to_string),
    };

    // Not a retirement status.
    assert!(
        engine
            .retire_engram(&retire("stable", None, None))
            .await
            .is_err()
    );
    // Superseded needs its successor; the others refuse one.
    assert!(
        engine
            .retire_engram(&retire("superseded", None, None))
            .await
            .is_err()
    );
    assert!(
        engine
            .retire_engram(&retire("deprecated", Some("beta"), None))
            .await
            .is_err()
    );
    // A bad date never lands, and neither does a missing successor.
    assert!(
        engine
            .retire_engram(&retire("archived", None, Some("soon")))
            .await
            .is_err()
    );
    assert!(
        engine
            .retire_engram(&retire("superseded", Some("ghost"), None))
            .await
            .is_err()
    );

    // Nothing was written by any refusal.
    let alpha = std::fs::read_to_string(_tmp.path().join("eng/alpha.md")).unwrap();
    assert!(alpha.contains("status: stable"), "{alpha}");
}

/// A successor that resolves to the target itself is refused rather than
/// appended as a supersedes-self relation: no deadlock (the target's lock is
/// released before a successor's would be taken), just a nonsense pair
/// nothing should ever produce.
#[tokio::test]
async fn a_self_referential_retirement_is_refused() {
    let (tmp, engine) = engine_fixture().await;
    let err = engine
        .retire_engram(&RetireParams {
            domain: "eng".to_string(),
            identifier: "alpha".to_string(),
            status: "superseded".to_string(),
            successor: Some("alpha".to_string()),
            valid_to: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err, crystalline_service::EngineError::Invalid(_)),
        "{err}"
    );
    let alpha = std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap();
    assert!(
        alpha.contains("status: stable"),
        "the refusal must not have written anything: {alpha}"
    );
}

#[tokio::test]
async fn plain_deprecation_needs_no_successor() {
    let (tmp, engine) = engine_fixture().await;
    engine
        .retire_engram(&RetireParams {
            domain: "eng".to_string(),
            identifier: "alpha".to_string(),
            status: "deprecated".to_string(),
            successor: None,
            valid_to: None,
        })
        .await
        .unwrap();
    let alpha = std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap();
    assert!(alpha.contains("status: deprecated"), "{alpha}");
    assert!(
        !alpha.contains("valid_to"),
        "no sentinel dates, ever: {alpha}"
    );
}

#[tokio::test]
async fn retirement_strips_a_sentinel_valid_to_instead_of_writing_it() {
    let (tmp, engine) = engine_fixture().await;
    engine
        .retire_engram(&RetireParams {
            domain: "eng".to_string(),
            identifier: "alpha".to_string(),
            status: "archived".to_string(),
            successor: None,
            valid_to: Some("9999-12-31".to_string()),
        })
        .await
        .unwrap();
    let alpha = std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap();
    assert!(alpha.contains("status: archived"), "{alpha}");
    assert!(
        !alpha.contains("valid_to"),
        "a sentinel valid_to must be stripped, exactly as edit_engram's set_frontmatter \
         strips it, never written verbatim: {alpha}"
    );
}

#[tokio::test]
async fn retiring_the_same_engram_twice_is_idempotent() {
    let (tmp, engine) = engine_fixture().await;
    std::fs::write(
        tmp.path().join("eng/beta.md"),
        "---\ntype: engram\ntitle: Beta\npermalink: beta\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-02-01\n---\n\n# Beta\n\nThe sharper rule.\n",
    )
    .unwrap();
    engine.sync(None).await.unwrap();

    let params = RetireParams {
        domain: "eng".to_string(),
        identifier: "alpha".to_string(),
        status: "superseded".to_string(),
        successor: Some("beta".to_string()),
        valid_to: None,
    };
    engine.retire_engram(&params).await.unwrap();
    // A retry (after a timeout, say) must not duplicate the relation on
    // either side, and must still succeed rather than error.
    engine.retire_engram(&params).await.unwrap();

    let alpha = std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap();
    assert_eq!(
        alpha.matches("- superseded_by [[beta]]").count(),
        1,
        "{alpha}"
    );
    let beta = std::fs::read_to_string(tmp.path().join("eng/beta.md")).unwrap();
    assert_eq!(beta.matches("- supersedes [[alpha]]").count(), 1, "{beta}");
}

#[tokio::test]
async fn a_guarded_delete_refuses_when_the_engram_moved_on() {
    let (tmp, engine) = engine_fixture().await;
    let err = engine
        .delete_engram(&DeleteParams {
            identifier: "alpha".to_string(),
            domain: "eng".to_string(),
            expected_checksum: Some("0".repeat(64)),
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("stale edit"), "{err}");
    assert!(
        tmp.path().join("eng/alpha.md").exists(),
        "nothing was deleted"
    );

    let (checksum, _) = checksum_of(&engine, "eng", "alpha").await;
    engine
        .delete_engram(&DeleteParams {
            identifier: "alpha".to_string(),
            domain: "eng".to_string(),
            expected_checksum: Some(checksum),
        })
        .await
        .unwrap();
    assert!(!tmp.path().join("eng/alpha.md").exists());
}

#[tokio::test]
async fn manifest_save_is_guarded_verbatim_and_refreshes_routing() {
    let (tmp, engine) = engine_fixture().await;
    let current = engine.manifest_markdown("eng").await.unwrap();
    let checksum = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(current.as_bytes());
        h.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };

    // Stale token: refused, file untouched.
    let err = engine
        .save_manifest(
            "eng",
            &current.replace("eng questions", "nothing"),
            "beef",
            &Scope::Unrestricted,
            false,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("stale edit"), "{err}");

    // Fresh token: the exact bytes land.
    let edited = current.replace(
        "Route here for eng questions",
        "Route here for everything eng",
    );
    engine
        .save_manifest("eng", &edited, &checksum, &Scope::Unrestricted, false)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("eng/MANIFEST.md")).unwrap(),
        edited
    );

    // Unparseable markdown never lands.
    let (_, checksum2) = {
        let now = engine.manifest_markdown("eng").await.unwrap();
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(now.as_bytes());
        (
            now,
            h.finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        )
    };
    assert!(
        engine
            .save_manifest(
                "eng",
                "no frontmatter",
                &checksum2,
                &Scope::Unrestricted,
                false
            )
            .await
            .is_err()
    );

    // The routing refresh the name promises: `save_manifest` calls
    // `refresh_routing_cache` unconditionally, but on a file domain like
    // `eng`, `routing_text` reads `MANIFEST.md` straight off disk regardless
    // of that cache (see `save_manifest`'s own doc comment on why), so
    // nothing above actually exercises the refresh. `scratch` is virtual: its
    // bullets come only from the `routing_virtual` cache, so a save's effect
    // on `routing_text` is observable only if the cache genuinely refreshed.
    engine
        .scaffold_virtual_manifest(
            "scratch",
            "---\ntype: manifest\ntitle: scratch\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# scratch\n\n## Scope\n\n- Everything about scratch\n\n## When to Use\n\n- Route here for scratch questions\n",
        )
        .await
        .unwrap();
    let before_routing = engine.routing_text();
    assert!(
        before_routing.contains("Route here for scratch questions"),
        "{before_routing}"
    );

    let scratch_manifest = engine.manifest_markdown("scratch").await.unwrap();
    let scratch_checksum = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(scratch_manifest.as_bytes());
        h.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let edited_scratch = scratch_manifest.replace(
        "Route here for scratch questions",
        "Route here for updated scratch topics",
    );
    engine
        .save_manifest(
            "scratch",
            &edited_scratch,
            &scratch_checksum,
            &Scope::Unrestricted,
            false,
        )
        .await
        .unwrap();

    let after_routing = engine.routing_text();
    assert!(
        after_routing.contains("Route here for updated scratch topics"),
        "the routing cache reflects the save:\n{after_routing}"
    );
    assert!(
        !after_routing.contains("Route here for scratch questions"),
        "the stale bullet is gone:\n{after_routing}"
    );
}

/// A file domain whose MANIFEST.md is gone reads as missing, not as an
/// error: empty markdown, `missing: true`, and the empty text's checksum as
/// the token. A save carrying that token creates the file; any other token
/// is a stale edit, and a second create with the same token is one too.
#[tokio::test]
async fn a_missing_file_manifest_reads_as_missing_and_its_first_save_creates_it() {
    let (tmp, engine) = engine_fixture().await;
    let path = tmp.path().join("eng/MANIFEST.md");
    let original = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(&path).unwrap();

    let source = engine.manifest_source("eng").await.unwrap();
    assert!(source.missing, "a gone MANIFEST is missing");
    assert_eq!(source.markdown, "");
    // The old read still answers NotFound for the callers that rely on it.
    assert!(matches!(
        engine.manifest_markdown("eng").await,
        Err(crystalline_service::EngineError::NotFound(_))
    ));

    let empty = crate::support::sha256_hex(b"");
    let stale = engine
        .save_manifest("eng", &original, "beef", &Scope::Unrestricted, false)
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("stale edit"), "{stale}");
    assert!(!path.exists(), "a refused save writes nothing");

    engine
        .save_manifest("eng", &original, &empty, &Scope::Unrestricted, false)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let after = engine.manifest_source("eng").await.unwrap();
    assert!(!after.missing);
    assert_eq!(after.markdown, original);

    let again = engine
        .save_manifest("eng", &original, &empty, &Scope::Unrestricted, false)
        .await
        .unwrap_err();
    assert!(again.to_string().contains("stale edit"), "{again}");
}

/// The collab layer's thin read: exact bytes, identity, checksum - no
/// reference resolution. The checksum is the same CAS token a save takes.
#[tokio::test]
async fn engram_text_reports_exact_bytes_and_the_save_token() {
    let (_tmp, engine) = engine_fixture().await;
    let text = engine.engram_text("eng", "alpha").await.unwrap();
    assert_eq!(text.domain, "eng");
    assert_eq!(text.permalink, "alpha");
    assert_eq!(text.path, "alpha.md");
    assert_eq!(text.content, ALPHA);
    let (checksum, _) = checksum_of(&engine, "eng", "alpha").await;
    assert_eq!(text.checksum, checksum);

    let missing = engine.engram_text("eng", "ghost").await.unwrap_err();
    assert!(missing.to_string().contains("ghost"), "{missing}");
}

/// The collab external-delete resolution: put the exact bytes back and
/// reindex, no CAS. The same parse gate as save: a restore that would strip
/// frontmatter is refused.
#[tokio::test]
async fn restore_puts_the_exact_bytes_back_and_reindexes() {
    let (tmp, engine) = engine_fixture().await;
    std::fs::remove_file(tmp.path().join("eng/alpha.md")).unwrap();
    engine.sync(None).await.unwrap();

    let receipt = engine
        .restore_engram("eng", "alpha.md", ALPHA, &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(receipt["permalink"], "alpha");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap(),
        ALPHA
    );
    // Indexed again: the read path resolves it.
    let (_, content) = checksum_of(&engine, "eng", "alpha").await;
    assert_eq!(content, ALPHA);

    let refused = engine
        .restore_engram("eng", "alpha.md", "no frontmatter", &Scope::Unrestricted)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("frontmatter"), "{refused}");
}

/// The path-addressed read a collab room needs before it restores: it has no
/// identifier left to resolve, and it must never write over bytes that came
/// back at that path under another name.
#[tokio::test]
async fn text_at_path_reports_what_is_there_and_nothing_when_it_is_gone() {
    let (tmp, engine) = engine_fixture().await;
    let found = engine
        .engram_text_at_path("eng", "alpha.md")
        .await
        .unwrap()
        .expect("alpha.md is on disk");
    assert_eq!(found.content, ALPHA);
    assert_eq!(found.permalink, "alpha");
    let (checksum, _) = checksum_of(&engine, "eng", "alpha").await;
    assert_eq!(found.checksum, checksum);

    // Renamed in its frontmatter by somebody else: the path still answers,
    // with the permalink the index holds for it now.
    let renamed = ALPHA
        .replace("permalink: alpha", "permalink: beta")
        .replace("title: Alpha", "title: Beta");
    std::fs::write(tmp.path().join("eng/alpha.md"), &renamed).unwrap();
    engine.sync(None).await.unwrap();
    let moved = engine
        .engram_text_at_path("eng", "alpha.md")
        .await
        .unwrap()
        .expect("the file is still there");
    assert_eq!(moved.content, renamed);
    assert_eq!(moved.permalink, "beta");

    std::fs::remove_file(tmp.path().join("eng/alpha.md")).unwrap();
    assert!(
        engine
            .engram_text_at_path("eng", "alpha.md")
            .await
            .unwrap()
            .is_none(),
        "nothing is there any more"
    );
    // A virtual domain answers from the store the same way.
    assert!(
        engine
            .engram_text_at_path("scratch", "ghost.md")
            .await
            .unwrap()
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// split_engram
// ---------------------------------------------------------------------------

/// A five-observation bundle that mixes lifecycles: two facts about the purge
/// outlive the mix decision they were written beside. The shape `split_engram`
/// exists for.
const BUNDLE: &str = "---\ntype: decision\ntitle: Coolant Bundle\npermalink: coolant-bundle\ntags:\n  - coolant\n  - cooling\nstatus: stable\nrecorded_at: 2026-01-01\nvalid_to: 2026-08-01\n---\n\n# Coolant Bundle\n\n## Observations\n\n- [decision] Run the coolant loop on glycol mix B\n- [fact] The loop needs a 40 minute purge before a mix swap\n- [fact] The purge pump is rated for 12 bar\n- [gotcha] Mix B runs hot above 80 percent load\n- [convention] Log every mix swap in the ship register\n\n## Notes\n\nMix B was chosen when the fleet still ran the old pumps.\n";

/// The bundle on disk in `eng`, synced, with the checksum of what was written.
async fn bundle_fixture() -> (tempfile::TempDir, Arc<Engine>, String) {
    let (tmp, engine) = engine_fixture().await;
    std::fs::write(tmp.path().join("eng/coolant-bundle.md"), BUNDLE).unwrap();
    engine.sync(None).await.unwrap();
    let (checksum, _) = checksum_of(&engine, "eng", "coolant-bundle").await;
    (tmp, engine, checksum)
}

/// The one-based lines of the observations whose text contains `needle`, read
/// back exactly the way `read_engram` reports them to a caller.
async fn observation_lines(engine: &Engine, identifier: &str, needles: &[&str]) -> Vec<usize> {
    let read = engine
        .read_engram(
            &ReadParams {
                identifier: identifier.to_string(),
                domain: Some("eng".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let observations = read["observations"].as_array().unwrap().clone();
    needles
        .iter()
        .map(|needle| {
            observations
                .iter()
                .find(|o| o["content"].as_str().unwrap_or_default().contains(needle))
                .unwrap_or_else(|| panic!("no observation mentions {needle}"))["line"]
                .as_u64()
                .unwrap() as usize
        })
        .collect()
}

#[tokio::test]
async fn split_moves_the_selected_observations_and_wires_the_pair_both_ways() {
    let (tmp, engine, checksum) = bundle_fixture().await;
    let lines = observation_lines(&engine, "coolant-bundle", &["40 minute purge", "12 bar"]).await;

    let receipt = engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Purge Procedure".to_string(),
            folder: None,
            observations: lines.clone(),
            sections: Vec::new(),
            expected_checksum: Some(checksum),
        })
        .await
        .unwrap();
    assert_eq!(receipt["source"]["permalink"], "coolant-bundle");
    assert_eq!(receipt["new"]["permalink"], "purge-procedure");
    assert_eq!(receipt["new"]["title"], "Purge Procedure");
    assert_eq!(receipt["moved_observations"], 2);
    assert_eq!(receipt["moved_sections"], 0);

    // The new engram, re-read from disk: the moved bullets verbatim, the
    // source's tags, a stable status, no window it inherited from the bundle.
    let new = std::fs::read_to_string(tmp.path().join("eng/purge-procedure.md")).unwrap();
    assert!(new.contains("- [fact] The loop needs a 40 minute purge before a mix swap"));
    assert!(new.contains("- [fact] The purge pump is rated for 12 bar"));
    assert!(new.contains("- derived_from [[coolant-bundle]]"));
    assert!(new.contains("status: stable"), "{new}");
    assert!(
        new.contains("- coolant") && new.contains("- cooling"),
        "{new}"
    );
    assert!(
        !new.contains("valid_to"),
        "the moved facts carry no window: {new}"
    );
    assert!(
        !new.contains("glycol mix B"),
        "only the selection moved: {new}"
    );

    // The source keeps what was not selected and gains the back-link.
    let source = std::fs::read_to_string(tmp.path().join("eng/coolant-bundle.md")).unwrap();
    assert!(!source.contains("40 minute purge"), "{source}");
    assert!(!source.contains("12 bar"), "{source}");
    assert!(source.contains("- [decision] Run the coolant loop on glycol mix B"));
    assert!(source.contains("- [convention] Log every mix swap in the ship register"));
    assert!(
        source.contains("- split_into [[purge-procedure]]"),
        "{source}"
    );

    // Both halves resolve: each engram's relation points at an engram that is
    // really there, which is what keeps V103 quiet about the pair.
    for (identifier, rel_type) in [
        ("coolant-bundle", "split_into"),
        ("purge-procedure", "derived_from"),
    ] {
        let read = engine
            .read_engram(
                &ReadParams {
                    identifier: identifier.to_string(),
                    domain: Some("eng".to_string()),
                    share_link: None,
                    include_images: None,
                },
                &Scope::Unrestricted,
            )
            .await
            .unwrap();
        let relation = read["relations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["rel_type"] == rel_type)
            .unwrap_or_else(|| panic!("{identifier} declares {rel_type}"));
        assert_eq!(relation["resolved"], true, "{identifier} {rel_type}");
    }
}

#[tokio::test]
async fn split_refuses_a_stale_checksum_and_writes_nothing() {
    let (tmp, engine, _) = bundle_fixture().await;
    let lines = observation_lines(&engine, "coolant-bundle", &["12 bar"]).await;

    let err = engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Purge Procedure".to_string(),
            folder: None,
            observations: lines,
            sections: Vec::new(),
            expected_checksum: Some("deadbeef".to_string()),
        })
        .await
        .expect_err("a stale checksum is refused");
    assert!(format!("{err}").contains("stale"), "{err}");

    assert_eq!(
        std::fs::read_to_string(tmp.path().join("eng/coolant-bundle.md")).unwrap(),
        BUNDLE,
        "the source is byte-identical"
    );
    assert!(
        !tmp.path().join("eng/purge-procedure.md").exists(),
        "nothing was created"
    );
}

/// A bullet that wraps onto further lines is one observation: read_engram
/// reports it once, at its first line and with the joined text, and a split
/// by that line moves every line of it, never leaving a continuation behind.
#[tokio::test]
async fn split_moves_every_line_of_a_wrapped_bullet() {
    let (tmp, engine) = engine_fixture().await;
    let wrapped = BUNDLE.replace(
        "- [fact] The loop needs a 40 minute purge before a mix swap\n",
        "- [fact] The loop needs a 40 minute purge before a mix swap,\n  which is why the swap runs in the night shift\nand never during a docking #purge\n",
    );
    std::fs::write(tmp.path().join("eng/coolant-bundle.md"), &wrapped).unwrap();
    engine.sync(None).await.unwrap();

    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "coolant-bundle".to_string(),
                domain: Some("eng".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let purge: Vec<&serde_json::Value> = read["observations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| {
            o["content"]
                .as_str()
                .unwrap_or_default()
                .contains("40 minute")
        })
        .collect();
    assert_eq!(purge.len(), 1, "one observation: {purge:?}");
    assert_eq!(
        purge[0]["content"],
        "The loop needs a 40 minute purge before a mix swap, which is why the swap runs in \
         the night shift and never during a docking"
    );
    assert_eq!(purge[0]["tags"], serde_json::json!(["purge"]));
    let first = wrapped
        .lines()
        .position(|l| l.contains("40 minute purge"))
        .unwrap()
        + 1;
    assert_eq!(purge[0]["line"], first, "the bullet's own line");

    engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Purge Procedure".to_string(),
            folder: None,
            observations: vec![first],
            sections: Vec::new(),
            expected_checksum: None,
        })
        .await
        .unwrap();

    let new = std::fs::read_to_string(tmp.path().join("eng/purge-procedure.md")).unwrap();
    assert!(
        new.contains(
            "- [fact] The loop needs a 40 minute purge before a mix swap,\n  which is why the swap \
             runs in the night shift\nand never during a docking #purge\n"
        ),
        "{new}"
    );
    let source = std::fs::read_to_string(tmp.path().join("eng/coolant-bundle.md")).unwrap();
    assert!(!source.contains("night shift"), "{source}");
    assert!(!source.contains("docking"), "{source}");
    assert!(source.contains("- [fact] The purge pump is rated for 12 bar"));
}

#[tokio::test]
async fn split_moves_a_section_by_heading_path() {
    let (tmp, engine, _) = bundle_fixture().await;
    let receipt = engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Mix B Background".to_string(),
            folder: Some("history".to_string()),
            observations: Vec::new(),
            sections: vec!["## Notes".to_string()],
            expected_checksum: None,
        })
        .await
        .unwrap();
    assert_eq!(receipt["moved_sections"], 1);
    assert_eq!(receipt["new"]["path"], "history/mix-b-background.md");

    let new = std::fs::read_to_string(tmp.path().join("eng/history/mix-b-background.md")).unwrap();
    assert!(new.contains("## Notes"), "{new}");
    assert!(new.contains("Mix B was chosen when the fleet still ran the old pumps."));
    let source = std::fs::read_to_string(tmp.path().join("eng/coolant-bundle.md")).unwrap();
    assert!(!source.contains("## Notes"), "{source}");
    assert!(source.contains("- [decision] Run the coolant loop on glycol mix B"));
}

#[tokio::test]
async fn split_refuses_a_selection_that_would_leave_the_source_a_stub() {
    let (tmp, engine, _) = bundle_fixture().await;
    let lines = observation_lines(
        &engine,
        "coolant-bundle",
        &[
            "glycol mix B",
            "40 minute purge",
            "12 bar",
            "80 percent load",
            "ship register",
        ],
    )
    .await;

    let err = engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Everything".to_string(),
            folder: None,
            observations: lines,
            sections: vec!["## Notes".to_string()],
            expected_checksum: None,
        })
        .await
        .expect_err("a split that empties the source is refused");
    let message = format!("{err}");
    assert!(message.contains("retire"), "the fix is named: {message}");
    assert!(
        !tmp.path().join("eng/everything.md").exists(),
        "nothing was created"
    );
}

#[tokio::test]
async fn split_refuses_an_empty_selection() {
    let (_tmp, engine, _) = bundle_fixture().await;
    let err = engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Nothing".to_string(),
            folder: None,
            observations: Vec::new(),
            sections: Vec::new(),
            expected_checksum: None,
        })
        .await
        .expect_err("a split with nothing selected is refused");
    assert!(format!("{err}").contains("observations"), "{err}");
}

#[tokio::test]
async fn split_works_on_a_virtual_domain_too() {
    let (_tmp, engine, _) = bundle_fixture().await;
    engine
        .write_engram(&crystalline_service::params::WriteParams { path: None, base64: None,
            domain: "scratch".to_string(),
            title: "Scratch Bundle".to_string(),
            content: Some("# Scratch Bundle\n\n- [fact] The gate closes at 22:00\n- [fact] The night crew logs the closing\n- [fact] The register lives in the wardroom\n".to_string()),
            folder: None,
            engram_type: None,
            tags: vec!["ops".to_string()],
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "scratch-bundle".to_string(),
                domain: Some("scratch".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let line = read["observations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["content"].as_str().unwrap().contains("wardroom"))
        .unwrap()["line"]
        .as_u64()
        .unwrap() as usize;

    let receipt = engine
        .split_engram(&SplitParams {
            domain: "scratch".to_string(),
            identifier: "scratch-bundle".to_string(),
            title: "Register Location".to_string(),
            folder: None,
            observations: vec![line],
            sections: Vec::new(),
            expected_checksum: Some(read["checksum"].as_str().unwrap().to_string()),
        })
        .await
        .unwrap();
    assert_eq!(receipt["moved_observations"], 1);

    let new = engine
        .engram_text("scratch", "register-location")
        .await
        .unwrap();
    assert!(new.content.contains("The register lives in the wardroom"));
    assert!(new.content.contains("- derived_from [[scratch-bundle]]"));
    let source = engine
        .engram_text("scratch", "scratch-bundle")
        .await
        .unwrap();
    assert!(!source.content.contains("wardroom"), "{}", source.content);
    assert!(
        source
            .content
            .contains("- split_into [[register-location]]")
    );
}

/// The rollback: the new engram lands, the source edit fails, and the new
/// engram is taken back out so the archive is exactly as it was.
///
/// The failure is made deterministic without a race: every engram write goes to
/// a sibling temp file and is renamed into place, so taking write permission
/// off the domain's root directory - while leaving the `history/` subfolder the
/// new engram is filed in writable - lets the whole plan, the new engram and
/// its reindex through and stops exactly one thing, the write back to the
/// source. Unix only, since that is where a directory mode refuses a write to
/// the user who owns it.
#[cfg(unix)]
#[tokio::test]
async fn split_takes_the_new_engram_back_out_when_the_source_edit_fails() {
    use std::os::unix::fs::PermissionsExt;

    let (tmp, engine, _) = bundle_fixture().await;
    let lines = observation_lines(&engine, "coolant-bundle", &["12 bar"]).await;
    let root = tmp.path().join("eng");
    std::fs::create_dir_all(root.join("history")).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();

    let err = engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Purge Procedure".to_string(),
            folder: Some("history".to_string()),
            observations: lines,
            sections: Vec::new(),
            expected_checksum: None,
        })
        .await
        .expect_err("the source cannot be written");

    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("coolant-bundle.md")).unwrap(),
        BUNDLE,
        "the source never changed: {err}"
    );
    assert!(
        !root.join("history/purge-procedure.md").exists(),
        "the new engram was taken back out"
    );
    assert!(
        engine.engram_text("eng", "purge-procedure").await.is_err(),
        "and its index rows went with it"
    );
}

#[tokio::test]
async fn split_counts_a_line_named_twice_once() {
    let (_tmp, engine, _) = bundle_fixture().await;
    let lines = observation_lines(&engine, "coolant-bundle", &["12 bar"]).await;
    let receipt = engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Purge Pump Rating".to_string(),
            folder: None,
            observations: vec![lines[0], lines[0]],
            sections: Vec::new(),
            expected_checksum: None,
        })
        .await
        .unwrap();
    assert_eq!(
        receipt["moved_observations"], 1,
        "the receipt counts what moved"
    );
}

/// The invariant the rollback must not break: once the source's bytes have been
/// replaced, the new engram stays, whatever fails next.
///
/// The source no longer holds the moved bullets at that point, so deleting the
/// engram that does hold them is the one outcome the verb must never produce.
/// The failure is armed through `Engine::fail_next_source_edit`, the engine's
/// one test seam, because the window it stands in for - a store or IO fault
/// after an atomic rename - is not reachable from a test any other way.
#[tokio::test]
async fn split_keeps_both_files_when_the_reindex_fails_after_the_source_was_written() {
    let (tmp, engine, _) = bundle_fixture().await;
    let lines = observation_lines(&engine, "coolant-bundle", &["40 minute purge", "12 bar"]).await;
    engine.fail_next_source_edit();

    let err = engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Purge Procedure".to_string(),
            folder: None,
            observations: lines,
            sections: Vec::new(),
            expected_checksum: None,
        })
        .await
        .expect_err("the reindex failed after the write");

    // The error names both files and says what is stale.
    let message = format!("{err}");
    assert!(message.contains("coolant-bundle.md"), "{message}");
    assert!(message.contains("purge-procedure.md"), "{message}");
    assert!(message.contains("sync"), "{message}");

    // Both files are on disk, and between them they hold every bullet: the
    // moved ones in the new engram, the rest in the source.
    let new = std::fs::read_to_string(tmp.path().join("eng/purge-procedure.md"))
        .expect("the new engram was NOT taken back out");
    assert!(new.contains("- [fact] The loop needs a 40 minute purge before a mix swap"));
    assert!(new.contains("- [fact] The purge pump is rated for 12 bar"));
    let source = std::fs::read_to_string(tmp.path().join("eng/coolant-bundle.md")).unwrap();
    assert!(source.contains("- [decision] Run the coolant loop on glycol mix B"));
    assert!(
        source.contains("- split_into [[purge-procedure]]"),
        "{source}"
    );
    assert!(!source.contains("40 minute purge"), "{source}");

    // And the index catches up on the next sync, with nothing lost.
    engine.sync(None).await.unwrap();
    let reread = engine.engram_text("eng", "coolant-bundle").await.unwrap();
    assert_eq!(reread.content, source);
    assert!(
        engine.engram_text("eng", "purge-procedure").await.is_ok(),
        "the new engram is indexed too"
    );
}

/// The seam is one-shot, so an ordinary split right after an armed one behaves
/// exactly as it always does. Without this the seam could latch and silently
/// change every later write in a process.
#[tokio::test]
async fn the_reindex_seam_fires_once() {
    let (_tmp, engine, _) = bundle_fixture().await;
    let lines = observation_lines(&engine, "coolant-bundle", &["12 bar"]).await;
    engine.fail_next_source_edit();
    engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Purge Pump Rating".to_string(),
            folder: None,
            observations: lines,
            sections: Vec::new(),
            expected_checksum: None,
        })
        .await
        .expect_err("armed");
    engine.sync(None).await.unwrap();

    let lines = observation_lines(&engine, "coolant-bundle", &["80 percent load"]).await;
    engine
        .split_engram(&SplitParams {
            domain: "eng".to_string(),
            identifier: "coolant-bundle".to_string(),
            title: "Mix B Heat Margin".to_string(),
            folder: None,
            observations: lines,
            sections: Vec::new(),
            expected_checksum: None,
        })
        .await
        .expect("the seam is spent");
}

/// The other half of the same invariant, on the other storage kind: a virtual
/// source's edit is one store transaction, so a compare-and-swap conflict
/// leaves the stored bytes exactly as they were and the new engram must be
/// taken back out again.
///
/// The seam arms a token nothing can match, so the conflict is the store's own
/// rather than a fabricated error: `upsert_engram_checked` refuses, the
/// transaction rolls back, and what the caller sees is the `Conflict` a
/// concurrent edit really produces.
#[tokio::test]
async fn a_virtual_split_that_loses_the_compare_and_swap_is_a_conflict_with_no_orphan() {
    let (_tmp, engine) = engine_fixture().await;
    engine
        .write_engram(&crystalline_service::params::WriteParams { path: None, base64: None,
            domain: "scratch".to_string(),
            title: "Scratch Bundle".to_string(),
            content: Some("# Scratch Bundle\n\n- [fact] The gate closes at 22:00\n- [fact] The night crew logs the closing\n- [fact] The register lives in the wardroom\n".to_string()),
            folder: None,
            engram_type: None,
            tags: vec!["ops".to_string()],
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    let before = engine
        .engram_text("scratch", "scratch-bundle")
        .await
        .unwrap();
    let line = engine
        .read_engram(
            &ReadParams {
                identifier: "scratch-bundle".to_string(),
                domain: Some("scratch".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap()["observations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["content"].as_str().unwrap().contains("wardroom"))
        .unwrap()["line"]
        .as_u64()
        .unwrap() as usize;

    engine.fail_next_source_edit();
    let err = engine
        .split_engram(&SplitParams {
            domain: "scratch".to_string(),
            identifier: "scratch-bundle".to_string(),
            title: "Register Location".to_string(),
            folder: None,
            observations: vec![line],
            sections: Vec::new(),
            expected_checksum: None,
        })
        .await
        .expect_err("the compare and swap refused");

    // The conflict the store raised, not an internal fault, so the caller knows
    // to re-read and retry rather than to call somebody.
    let message = format!("{err}");
    assert!(message.contains("stale edit"), "{message}");
    assert!(!message.contains("neither was undone"), "{message}");

    // The source is byte-identical and the new engram is gone: the rollback
    // still fires on this side of the write.
    let after = engine
        .engram_text("scratch", "scratch-bundle")
        .await
        .unwrap();
    assert_eq!(after.content, before.content);
    assert!(
        engine
            .engram_text("scratch", "register-location")
            .await
            .is_err(),
        "the new engram was taken back out"
    );
}

/// Every write verb takes the acting scope, and taking it changes nothing.
///
/// The scope is threaded so a later change has one place to route a write to
/// an actor's draft overlay from; no verb consults it yet, and this is what
/// pins that. The equality is not vacuous: every write receipt is a pure
/// function of what the caller passed in - domain, permalink, path, title,
/// type, status, action, operation, the moved counts - and the two checksums
/// hash the caller's own document rather than anything the engine stamps. So
/// two identical archives driven through the same sequence of verbs, one as
/// the machine owner and one as a signed-in account, owe the same receipts
/// word for word.
#[tokio::test]
async fn write_verbs_accept_a_scope_and_behave_as_before() {
    let owner = every_write_verb(&Scope::Unrestricted).await;
    let user = every_write_verb(&Scope::User {
        account: "mira".to_string(),
        admin: false,
    })
    .await;
    assert_eq!(
        owner, user,
        "a signed-in account's writes answer what the machine owner's answer"
    );
}

/// One fresh archive driven through every write verb under `scope`, answering
/// the receipts in the order they were earned.
async fn every_write_verb(scope: &Scope) -> Vec<(&'static str, serde_json::Value)> {
    const ACTOR: &str = "tester/1.0";
    let (_tmp, engine) = engine_fixture().await;
    let mut receipts: Vec<(&'static str, serde_json::Value)> = Vec::new();

    receipts.push((
        "write",
        engine
            .write_engram_as(
                &crystalline_service::params::WriteParams { path: None, base64: None,
                    domain: "eng".to_string(),
                    title: "Gamma".to_string(),
                    content: Some("# Gamma\n\nWhat the garden did this week.\n\n- [fact] The beans went in on Tuesday\n- [fact] The compost bin was turned\n- [decision] The tomatoes stay under glass\n".to_string()),
                    folder: None,
                    engram_type: None,
                    tags: vec!["eng".to_string()],
                    status: None,
                    metadata: None,
                    overwrite: false,
                    share_link: None,
                    model: None,
                    expected_checksum: None,
                },
                Some(ACTOR),
                scope,
            )
            .await
            .unwrap(),
    ));

    let (checksum, content) = checksum_of(&engine, "eng", "alpha").await;
    receipts.push((
        "save",
        engine
            .save_engram(
                &SaveParams {
                    domain: "eng".to_string(),
                    identifier: "alpha".to_string(),
                    content: content.replace("A rule about alpha.", "A sharper rule."),
                    expected_checksum: checksum,
                },
                scope,
            )
            .await
            .unwrap(),
    ));

    let append: crystalline_service::params::EditParams =
        serde_json::from_value(serde_json::json!({
            "identifier": "alpha",
            "domain": "eng",
            "operation": "append",
            "content": "A later thought.",
        }))
        .unwrap();
    receipts.push((
        "edit",
        engine
            .edit_engram_as(&append, Some(ACTOR), scope)
            .await
            .unwrap(),
    ));

    let lines = observation_lines(&engine, "gamma", &["beans went in"]).await;
    let (gamma, _) = checksum_of(&engine, "eng", "gamma").await;
    receipts.push((
        "split",
        engine
            .split_engram_as(
                &SplitParams {
                    domain: "eng".to_string(),
                    identifier: "gamma".to_string(),
                    title: "Sowing".to_string(),
                    folder: None,
                    observations: lines,
                    sections: Vec::new(),
                    expected_checksum: Some(gamma),
                },
                Some(ACTOR),
                scope,
            )
            .await
            .unwrap(),
    ));

    receipts.push((
        "retire",
        engine
            .retire_engram_as(
                &RetireParams {
                    domain: "eng".to_string(),
                    identifier: "alpha".to_string(),
                    status: "deprecated".to_string(),
                    successor: None,
                    valid_to: Some("2026-01-31".to_string()),
                },
                Some(ACTOR),
                scope,
            )
            .await
            .unwrap(),
    ));

    receipts.push((
        "delete",
        engine
            .delete_engram_as(
                &DeleteParams {
                    identifier: "alpha".to_string(),
                    domain: "eng".to_string(),
                    expected_checksum: None,
                },
                Some(ACTOR),
                scope,
            )
            .await
            .unwrap(),
    ));

    receipts.push((
        "restore",
        engine
            .restore_engram("eng", "alpha.md", ALPHA, scope)
            .await
            .unwrap(),
    ));

    receipts
}

// ---------------------------------------------------------------------------
// section edits: a repeated heading, and what an edit does to a MANIFEST
// ---------------------------------------------------------------------------

/// A section edit of `identifier` in `domain`.
fn section_edit(
    domain: &str,
    identifier: &str,
    operation: &str,
    section: &str,
    content: &str,
) -> crystalline_service::params::EditParams {
    crystalline_service::params::EditParams {
        identifier: identifier.to_string(),
        domain: domain.to_string(),
        operation: operation.to_string(),
        section: Some(section.to_string()),
        content: Some(content.to_string()),
        ..Default::default()
    }
}

/// The codes a receipt's `manifest_findings` lists, in order.
fn finding_codes(receipt: &serde_json::Value) -> Vec<String> {
    receipt["manifest_findings"]
        .as_array()
        .map(|findings| {
            findings
                .iter()
                .map(|f| f["code"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Issue 91 as it happened: the content of a section rewrite opened with the
/// section's own heading. The heading is kept once, the body lands under it,
/// and the receipt names the heading it dropped and says why - which is also
/// what makes the MANIFEST still route, so there is nothing for the rules to
/// find.
#[tokio::test]
async fn a_repeated_heading_is_dropped_and_the_receipt_says_so() {
    let (tmp, engine) = engine_fixture().await;
    let receipt = engine
        .edit_engram(&section_edit(
            "eng",
            "manifest",
            "replace_section",
            "## When to Use",
            "## When to Use\n\n- Route here for eng runbooks",
        ))
        .await
        .unwrap();
    assert_eq!(receipt["heading_stripped"], "## When to Use", "{receipt}");
    assert_eq!(
        receipt["guidance"],
        crystalline_service::engine::HEADING_STRIPPED_GUIDANCE
    );
    assert!(
        receipt.get("manifest_findings").is_none(),
        "the MANIFEST still routes: {receipt}"
    );

    let on_disk = std::fs::read_to_string(tmp.path().join("eng/MANIFEST.md")).unwrap();
    assert_eq!(on_disk.matches("## When to Use").count(), 1, "{on_disk}");
    assert!(
        on_disk.contains("## When to Use\n\n- Route here for eng runbooks"),
        "{on_disk}"
    );
}

/// The same guard on an ordinary engram, through the other guarded
/// operation: nothing about it is MANIFEST-specific.
#[tokio::test]
async fn insert_after_section_drops_a_repeated_heading_on_any_engram() {
    let (tmp, engine) = engine_fixture().await;
    let receipt = engine
        .edit_engram(&section_edit(
            "eng",
            "alpha",
            "insert_after_section",
            "# Alpha",
            "# alpha\n\nA note under the title.",
        ))
        .await
        .unwrap();
    assert_eq!(receipt["heading_stripped"], "# Alpha", "{receipt}");
    assert!(receipt.get("manifest_findings").is_none(), "{receipt}");
    let on_disk = std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap();
    assert!(
        on_disk.contains("# Alpha\n\nA note under the title.\n\nA rule about alpha."),
        "{on_disk}"
    );
}

/// A rewrite that leaves `## When to Use` with no bullets is the MANIFEST
/// breaking routing quietly. It still lands - nothing is refused - and the
/// receipt carries the rule's finding and the sentence that says to fix it.
/// Content that is nothing but the repeated heading earns both notes at once.
#[tokio::test]
async fn a_manifest_edit_that_empties_when_to_use_reports_m004() {
    let (tmp, engine) = engine_fixture().await;
    let receipt = engine
        .edit_engram(&section_edit(
            "eng",
            "manifest",
            "replace_section",
            "## When to Use",
            "## When to Use",
        ))
        .await
        .unwrap();
    assert_eq!(receipt["heading_stripped"], "## When to Use", "{receipt}");
    assert!(
        finding_codes(&receipt).contains(&"M004".to_string()),
        "{receipt}"
    );
    let m004 = receipt["manifest_findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["code"] == "M004")
        .unwrap();
    assert_eq!(m004["severity"], "error");
    assert_eq!(m004["message"], "`## When to Use` has no top-level bullets");
    assert!(m004["line"].is_null(), "{m004}");
    let guidance = receipt["guidance"].as_str().unwrap();
    assert!(
        guidance.contains(crystalline_service::engine::HEADING_STRIPPED_GUIDANCE)
            && guidance.contains(crystalline_service::engine::MANIFEST_BROKEN_GUIDANCE),
        "{guidance}"
    );
    // Landed all the same: the finding is advice, not a refusal.
    let on_disk = std::fs::read_to_string(tmp.path().join("eng/MANIFEST.md")).unwrap();
    assert!(
        !on_disk.contains("Route here for eng questions"),
        "{on_disk}"
    );
}

/// `insert_before_section` is not guarded - a same-named heading above the
/// target is a second section, which an author can mean - so on a MANIFEST it
/// can still double a heading. The rules say so: `M103` is a warning, and with
/// no error among the findings the receipt says nothing about broken routing.
#[tokio::test]
async fn a_manifest_edit_that_doubles_a_heading_reports_m103() {
    let (_tmp, engine) = engine_fixture().await;
    let receipt = engine
        .edit_engram(&section_edit(
            "eng",
            "manifest",
            "insert_before_section",
            "## When to Use",
            "## When to Use\n\n- Route here first",
        ))
        .await
        .unwrap();
    assert!(receipt.get("heading_stripped").is_none(), "{receipt}");
    assert_eq!(finding_codes(&receipt), ["M103"], "{receipt}");
    let m103 = &receipt["manifest_findings"][0];
    assert_eq!(m103["severity"], "warning");
    assert!(m103["line"].is_u64(), "{m103}");
    assert!(receipt.get("guidance").is_none(), "{receipt}");
}

/// A MANIFEST edit that leaves it routing adds no key at all, so the receipt
/// is the one it always was.
#[tokio::test]
async fn a_clean_manifest_edit_adds_nothing_to_the_receipt() {
    let (_tmp, engine) = engine_fixture().await;
    let receipt = engine
        .edit_engram(&section_edit(
            "eng",
            "manifest",
            "insert_after_section",
            "## Scope",
            "- Also the eng tooling",
        ))
        .await
        .unwrap();
    assert!(receipt.get("heading_stripped").is_none(), "{receipt}");
    assert!(receipt.get("manifest_findings").is_none(), "{receipt}");
    assert!(receipt.get("guidance").is_none(), "{receipt}");
}

/// A virtual domain's MANIFEST is a row, and its edit goes through the other
/// landing arm: both notes come back the same way.
#[tokio::test]
async fn a_virtual_manifest_edit_reports_the_same_way() {
    let (_tmp, engine) = engine_fixture().await;
    engine
        .scaffold_virtual_manifest(
            "scratch",
            "---\ntype: manifest\ntitle: scratch\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# scratch\n\n## Scope\n\n- Scratch work\n\n## When to Use\n\n- Route here for scratch work\n",
        )
        .await
        .unwrap();
    let receipt = engine
        .edit_engram(&section_edit(
            "scratch",
            "manifest",
            "replace_section",
            "## When to Use",
            "## when to use\n",
        ))
        .await
        .unwrap();
    assert_eq!(receipt["heading_stripped"], "## When to Use", "{receipt}");
    assert!(
        finding_codes(&receipt).contains(&"M004".to_string()),
        "{receipt}"
    );
    let text = engine.engram_text("scratch", "manifest").await.unwrap();
    assert_eq!(text.content.matches("## When to Use").count(), 1);
}

/// A capture titled "MANIFEST" slugifies to `manifest.md`, which a
/// case-insensitive filesystem opens as the domain's own `MANIFEST.md`. An
/// overwriting write used to replace the MANIFEST and only then fail on the
/// permalink check. It is refused before anything is written, and the
/// MANIFEST is byte for byte what it was. A virtual domain is left alone: a
/// capture titled after its MANIFEST is how one is written there.
#[tokio::test]
async fn a_capture_titled_manifest_never_replaces_the_domains_manifest() {
    let (tmp, engine) = engine_fixture().await;
    let manifest = tmp.path().join("eng").join("MANIFEST.md");
    let before = std::fs::read(&manifest).unwrap();
    for title in ["MANIFEST", "Manifest", "manifest"] {
        let mut params = write_params("eng", title, "- a capture\n");
        params.overwrite = true;
        let err = engine
            .write_engram(&params)
            .await
            .expect_err("a capture never lands on the MANIFEST");
        assert!(
            err.to_string().contains("edit_engram"),
            "the refusal names the way to change a MANIFEST: {err}"
        );
    }
    assert_eq!(
        std::fs::read(&manifest).unwrap(),
        before,
        "the MANIFEST is untouched"
    );
}

// ---------------------------------------------------------------------------
// domain name normalization: every write stores a cross-domain
// link with the canonical domain name, wherever the registrations resolve it
// back to the same domain.
// ---------------------------------------------------------------------------

/// Three domains: `eng-knowledge` (its MANIFEST declares `domain_name: eng`,
/// with the machine-local alias `engineering`), a plain `platform`, and
/// `platform-2`, whose MANIFEST also declares `domain_name: platform` - taken
/// already by the local name `platform`, so it is shadowed. Synced.
async fn normalize_fixture() -> (tempfile::TempDir, Arc<Engine>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig::default();

    let eng_dir = root.join("eng-knowledge");
    std::fs::create_dir_all(&eng_dir).unwrap();
    std::fs::write(
        eng_dir.join("MANIFEST.md"),
        crystalline_core::manifest_template("eng", "2026-01-01"),
    )
    .unwrap();
    let mut eng_entry = DomainEntry::file(eng_dir);
    eng_entry.aliases = vec!["engineering".to_string()];
    cfg.domains.insert("eng-knowledge".to_string(), eng_entry);

    let platform_dir = root.join("platform");
    std::fs::create_dir_all(&platform_dir).unwrap();
    std::fs::write(
        platform_dir.join("MANIFEST.md"),
        crystalline_core::manifest_template("platform", "2026-01-01"),
    )
    .unwrap();
    cfg.domains
        .insert("platform".to_string(), DomainEntry::file(platform_dir));

    let platform2_dir = root.join("platform-2");
    std::fs::create_dir_all(&platform2_dir).unwrap();
    std::fs::write(
        platform2_dir.join("MANIFEST.md"),
        crystalline_core::manifest_template("platform", "2026-01-01"),
    )
    .unwrap();
    cfg.domains
        .insert("platform-2".to_string(), DomainEntry::file(platform2_dir));

    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        Some(config_path),
    ));
    engine.sync(None).await.unwrap();
    (tmp, engine)
}

/// Every spelling of `eng-knowledge` a body can carry - its own local name,
/// its alias, and inside a `crystalline://` URL - is stored as the canonical
/// `eng`; the fourth, already canonical, is left exactly as written.
#[tokio::test]
async fn write_engram_normalizes_every_cross_domain_spelling_to_the_canonical_name() {
    let (tmp, engine) = normalize_fixture().await;

    let written = engine
        .write_engram(&write_params(
            "eng-knowledge",
            "Cross Links",
            "[[eng-knowledge:a]] [[engineering:b]] crystalline://eng-knowledge/c [[eng:d]]",
        ))
        .await
        .unwrap();
    assert_eq!(written["domain_names_normalized"], 3, "{written}");

    let stored = std::fs::read_to_string(tmp.path().join("eng-knowledge/cross-links.md")).unwrap();
    assert!(
        stored.contains("[[eng:a]] [[eng:b]] crystalline://eng/c [[eng:d]]"),
        "{stored}"
    );
}

/// `edit_engram`'s `append` introduces a fresh cross-domain link spelled with
/// the local name that a MANIFEST shadows behind its canonical one; the
/// appended text lands normalized, and the receipt says so.
#[tokio::test]
async fn edit_engram_normalizes_a_newly_introduced_cross_domain_link() {
    let (tmp, engine) = normalize_fixture().await;
    engine
        .write_engram(&write_params("eng-knowledge", "Target", "the body"))
        .await
        .unwrap();

    let edited = engine
        .edit_engram(&EditParams {
            identifier: "target".to_string(),
            domain: "eng-knowledge".to_string(),
            operation: "append".to_string(),
            content: Some("See [[eng-knowledge:x]] for more.".to_string()),
            ..EditParams::default()
        })
        .await
        .unwrap();
    assert_eq!(edited["domain_names_normalized"], 1, "{edited}");

    let stored = std::fs::read_to_string(tmp.path().join("eng-knowledge/target.md")).unwrap();
    assert!(stored.contains("[[eng:x]]"), "{stored}");
}

/// A body with no cross-domain link at all is written byte for byte, and the
/// receipt carries no `domain_names_normalized` key rather than a zero.
#[tokio::test]
async fn a_body_with_no_cross_domain_link_carries_no_receipt_field() {
    let (_tmp, engine) = normalize_fixture().await;
    let written = engine
        .write_engram(&write_params(
            "eng-knowledge",
            "Plain",
            "Nothing here points at another domain.",
        ))
        .await
        .unwrap();
    assert!(
        written.get("domain_names_normalized").is_none(),
        "{written}"
    );
}

/// `platform-2` declares `domain_name: platform`, but the local name
/// `platform` is already somebody else's: the canonical is shadowed, so
/// `NameTable::normalize` answers `None` for it, and a link spelled with the
/// local name it was actually written in is left exactly as it was. No
/// receipt field either, since nothing was rewritten.
#[tokio::test]
async fn a_shadowed_canonical_name_is_never_normalized_into() {
    let (tmp, engine) = normalize_fixture().await;
    let written = engine
        .write_engram(&write_params(
            "platform-2",
            "Shadowed Link",
            "[[platform-2:x]]",
        ))
        .await
        .unwrap();
    assert!(
        written.get("domain_names_normalized").is_none(),
        "{written}"
    );
    let stored = std::fs::read_to_string(tmp.path().join("platform-2/shadowed-link.md")).unwrap();
    assert!(stored.contains("[[platform-2:x]]"), "{stored}");
}

/// `save_engram`, the Fluid editor's full-document PUT, normalizes the same
/// way as `write_engram` and `edit_engram`: it is the funnel every other
/// write's final text passes through, not a route around it.
#[tokio::test]
async fn save_engram_normalizes_cross_domain_links_too() {
    let (tmp, engine) = normalize_fixture().await;
    engine
        .write_engram(&write_params("eng-knowledge", "Target", "the body"))
        .await
        .unwrap();
    let (checksum, content) = checksum_of(&engine, "eng-knowledge", "target").await;
    let edited = content.replace("the body", "the body, see [[engineering:x]].");

    let saved = engine
        .save_engram(
            &SaveParams {
                domain: "eng-knowledge".to_string(),
                identifier: "target".to_string(),
                content: edited,
                expected_checksum: checksum,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(saved["domain_names_normalized"], 1, "{saved}");

    let stored = std::fs::read_to_string(tmp.path().join("eng-knowledge/target.md")).unwrap();
    assert!(stored.contains("[[eng:x]]"), "{stored}");
}

fn user(account: &str) -> Scope {
    Scope::User {
        account: account.to_string(),
        admin: false,
    }
}

/// A caller who cannot see `eng-knowledge` writes `[[eng-knowledge:x]]` and
/// `[[engineering:y]]` (its alias) into a domain they CAN write, and gets
/// back exactly what writing `[[nobody:x]]` would: the text unchanged, byte
/// for byte, and no `domain_names_normalized` key at all. Rewriting either
/// spelling would tell a stranger both that `eng-knowledge` exists and what
/// its canonical name is - the same oracle `localize_visible` and
/// `localized_for` exist to close for every other spelling a caller types.
///
/// The same body, written by a caller who CAN see it (`keeper`, who holds the
/// domain), still normalizes ordinarily - the guard is about visibility, not
/// about breaking normalization for everyone once one domain is private.
#[tokio::test]
async fn a_hidden_domain_is_never_normalized_into() {
    let (tmp, engine) = normalize_fixture().await;
    let auth = Arc::new(
        AuthStore::open(&tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    for name in ["keeper", "out"] {
        auth.add_user(name, name, None, Role::Editor, "pw12345678")
            .await
            .unwrap();
    }
    auth.set_domain_visibility("eng-knowledge", true, "keeper")
        .await
        .unwrap();
    engine.set_domain_access(Arc::new(DomainAccess::new(auth)));

    let stranger = user("out");
    let written = engine
        .write_engram_as(
            &write_params(
                "platform",
                "Stranger Link",
                "[[eng-knowledge:x]] [[engineering:y]]",
            ),
            None,
            &stranger,
        )
        .await
        .unwrap();
    assert!(
        written.get("domain_names_normalized").is_none(),
        "a caller who cannot see eng-knowledge gets no oracle about it: {written}"
    );
    let stored = std::fs::read_to_string(tmp.path().join("platform/stranger-link.md")).unwrap();
    assert!(
        stored.contains("[[eng-knowledge:x]] [[engineering:y]]"),
        "unchanged, byte for byte, exactly as an unknown domain would be: {stored}"
    );

    // The domain's owner still gets the ordinary rewrite: the guard is about
    // this caller's own visibility, not a global switch normalization is
    // turned off by once any domain anywhere is private.
    let keeper = user("keeper");
    let seen = engine
        .write_engram_as(
            &write_params("platform", "Keeper Link", "[[eng-knowledge:x]]"),
            None,
            &keeper,
        )
        .await
        .unwrap();
    assert_eq!(seen["domain_names_normalized"], 1, "{seen}");
    let stored = std::fs::read_to_string(tmp.path().join("platform/keeper-link.md")).unwrap();
    assert!(stored.contains("[[eng:x]]"), "{stored}");
}

// ---------------------------------------------------------------------------
// the reparse after a parser change
// ---------------------------------------------------------------------------

/// Rewrite one engram's rows to what the parser before generation 1 derived
/// from a bullet that wraps: the observation is its first line, without the
/// tag its continuation line carries. Everything else, the stamp and the
/// stored content included, stays as it is.
async fn stage_fragment(
    store: &dyn crystalline_index::Store,
    domain: crystalline_index::DomainId,
    path: &str,
    content: &str,
    keep_content: bool,
) {
    let stamp = store.file_stamps(domain).await.unwrap()[path].clone();
    let engram = crystalline_core::parse_engram(content).unwrap();
    let mut record = crystalline_index::EngramRecord::from_engram(&engram, path, stamp);
    if keep_content {
        record.content = content.to_string();
    }
    let obs = record
        .observations
        .iter_mut()
        .find(|o| o.tags.contains(&"purge".to_string()))
        .expect("the wrapped bullet carries #purge");
    obs.content = "the purge runs before every mix swap,".to_string();
    obs.tags.clear();
    store.upsert_engram(domain, &record).await.unwrap();
    store.set_parse_generation(domain, 0).await.unwrap();
}

async fn purge_observations(store: &dyn crystalline_index::Store, domain: &str) -> i64 {
    store
        .vocabulary(Some(domain), None)
        .await
        .unwrap()
        .tags
        .iter()
        .find(|t| t.name == "purge")
        .map(|t| t.observations)
        .unwrap_or(0)
}

/// The upgrade as a daemon sees it: an index an older parser built, a file
/// domain and a virtual domain both holding a wrapped bullet as a fragment,
/// and the startup sync. Both domains come out with the joined observation,
/// nothing on disk or in the stored documents changed, and nobody ran a
/// reindex.
#[tokio::test]
async fn the_sync_after_a_parser_change_reparses_file_and_virtual_domains_once() {
    let (tmp, engine) = engine_fixture().await;
    let wrapped_body = "The purge rules.\n\n- [fact] the purge runs before every mix swap,\n  which is why the swap waits for night #purge\n";
    let file = format!(
        "---\ntype: engram\ntitle: Purge\npermalink: purge\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Purge\n\n{wrapped_body}"
    );
    let file_path = tmp.path().join("eng/purge.md");
    std::fs::write(&file_path, &file).unwrap();
    engine.sync(None).await.unwrap();
    engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "scratch".to_string(),
            title: "Purge Notes".to_string(),
            content: Some(wrapped_body.to_string()),
            folder: None,
            engram_type: None,
            tags: vec![],
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    // An engram the parser change does not touch.
    engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "scratch".to_string(),
            title: "Other Notes".to_string(),
            content: Some("Nothing here wraps, so nothing changes.".to_string()),
            folder: None,
            engram_type: None,
            tags: vec![],
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();

    let store = engine.store();
    let stored_before = {
        let store = store.lock().await;
        let eng = store.domain_id("eng").await.unwrap().unwrap();
        let scratch = store.domain_id("scratch").await.unwrap().unwrap();
        assert_eq!(purge_observations(&*store, "eng").await, 1);
        assert_eq!(purge_observations(&*store, "scratch").await, 1);
        stage_fragment(&*store, eng, "purge.md", &file, false).await;
        let rows = store.all_engram_contents(scratch).await.unwrap();
        let row = rows.iter().find(|r| r.content.contains("#purge")).unwrap();
        stage_fragment(&*store, scratch, &row.path, &row.content, true).await;
        assert_eq!(purge_observations(&*store, "eng").await, 0);
        assert_eq!(purge_observations(&*store, "scratch").await, 0);
        rows
    };
    let mut rx = engine.changes().subscribe();

    engine.sync(None).await.unwrap();

    // The two engrams whose rows changed are announced, and nothing else.
    let mut announced = Vec::new();
    while let Ok(envelope) = rx.try_recv() {
        if let crystalline_service::changes::Change::Engram(change) = envelope.change {
            announced.push((change.domain, change.permalink));
        }
    }
    announced.sort();
    assert_eq!(
        announced,
        [
            ("eng".to_string(), "purge".to_string()),
            ("scratch".to_string(), "purge-notes".to_string())
        ]
    );
    let store = store.lock().await;
    assert_eq!(purge_observations(&*store, "eng").await, 1);
    assert_eq!(purge_observations(&*store, "scratch").await, 1);
    for name in ["eng", "scratch"] {
        let id = store.domain_id(name).await.unwrap().unwrap();
        assert_eq!(
            store.parse_generation(id).await.unwrap(),
            crystalline_core::PARSE_GENERATION,
            "{name} is stamped current"
        );
    }
    assert_eq!(std::fs::read_to_string(&file_path).unwrap(), file);
    let scratch = store.domain_id("scratch").await.unwrap().unwrap();
    let stored_after = store.all_engram_contents(scratch).await.unwrap();
    assert_eq!(
        stored_after
            .iter()
            .map(|r| (&r.path, &r.content, &r.sha256))
            .collect::<Vec<_>>(),
        stored_before
            .iter()
            .map(|r| (&r.path, &r.content, &r.sha256))
            .collect::<Vec<_>>(),
        "the stored documents are byte for byte what they were"
    );
}

/// A virtual domain whose reparse leaves a row out never holds up the sync: the
/// row is reported under `failed`, the domain is stamped all the same, so the
/// next sync is quiet, and the file domains are synced as on any other day. The failure is
/// a stored row whose document claims a permalink another row owns, which the
/// index refuses.
#[tokio::test]
async fn a_failing_virtual_reparse_does_not_stop_the_sync() {
    let (tmp, engine) = engine_fixture().await;
    for (title, content) in [
        ("First Note", "The first note, long enough to stand."),
        ("Second Note", "The second note, long enough to stand."),
    ] {
        engine
            .write_engram(&crystalline_service::params::WriteParams {
                path: None,
                base64: None,
                domain: "scratch".to_string(),
                title: title.to_string(),
                content: Some(content.to_string()),
                folder: None,
                engram_type: None,
                tags: vec![],
                status: None,
                metadata: None,
                overwrite: false,
                share_link: None,
                model: None,
                expected_checksum: None,
            })
            .await
            .unwrap();
    }
    let store = engine.store();
    let scratch = {
        let store = store.lock().await;
        let scratch = store.domain_id("scratch").await.unwrap().unwrap();
        let rows = store.all_engram_contents(scratch).await.unwrap();
        let (first, second) = (&rows[0], &rows[1]);
        // The second row's stored document now claims the first one's
        // permalink, while its index row still answers to its own.
        let clash = second.content.replace(
            &format!("permalink: {}", second.permalink),
            &format!("permalink: {}", first.permalink),
        );
        assert_ne!(clash, second.content);
        let engram = crystalline_core::parse_engram(&clash).unwrap();
        let stamp = store.file_stamps(scratch).await.unwrap()[&second.path].clone();
        let mut record = crystalline_index::EngramRecord::from_engram(&engram, &second.path, stamp);
        record.permalink = second.permalink.clone();
        record.content = clash.clone();
        record.stamp.sha256 = {
            use sha2::Digest;
            crystalline_index::hex_lower(&sha2::Sha256::digest(clash.as_bytes()))
        };
        store.upsert_engram(scratch, &record).await.unwrap();
        store.set_parse_generation(scratch, 0).await.unwrap();
        scratch
    };
    std::fs::write(
        tmp.path().join("eng/beta.md"),
        "---\ntype: engram\ntitle: Beta\npermalink: beta\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Beta\n\nA file that arrived while the reparse was failing.\n",
    )
    .unwrap();

    let result = engine.sync(None).await.expect("the sync goes on");
    let failed = result["failed"].as_array().unwrap();
    assert!(
        failed.iter().any(|f| f["domain"] == "scratch"),
        "the failure is reported: {result}"
    );
    let store = store.lock().await;
    assert_eq!(
        store.parse_generation(scratch).await.unwrap(),
        crystalline_core::PARSE_GENERATION,
        "a refused row does not hold the domain back"
    );
    assert!(
        store.find_engram("eng", "beta").await.unwrap().is_some(),
        "the file domain was synced"
    );
    drop(store);
    let result = engine.sync(None).await.unwrap();
    assert_eq!(result["failed"], serde_json::json!([]), "said once");
}

/// A sync over all domains walks and applies every file domain before it
/// compares the first one after a parser change, so a small domain never waits
/// for a large one, and the virtual domains come last. Read from the order of
/// the announcements; the report of each domain holds walk and reparse.
#[tokio::test]
async fn a_sync_walks_every_domain_before_it_reparses_one() {
    let (tmp, first) = engine_fixture().await;
    drop(first);
    let text = |name: &str| {
        format!(
            "---\ntype: engram\ntitle: {name}\npermalink: {name}\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {name}\n\n- [fact] the purge runs before every mix swap,\n  which is why the swap waits for night #purge\n- relates_to [[two:late]]\n"
        )
    };
    let mut cfg = GlobalConfig::default();
    for name in ["one", "two"] {
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("staged.md"), text("staged")).unwrap();
        cfg.domains.insert(name.to_string(), DomainEntry::file(dir));
    }
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    let config_path = tmp.path().join("two-domains.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        Some(config_path),
    );
    engine.sync(None).await.unwrap();
    {
        let store = engine.store();
        let store = store.lock().await;
        for name in ["one", "two"] {
            let domain = store.domain_id(name).await.unwrap().unwrap();
            stage_fragment(&*store, domain, "staged.md", &text("staged"), false).await;
        }
        let notes = store
            .upsert_domain("notes", None, crystalline_index::DomainKind::Virtual)
            .await
            .unwrap();
        let text = text("staged");
        let stamp = crystalline_index::FileStamp {
            mtime: 1_700_000_000,
            size: text.len() as u64,
            sha256: {
                use sha2::Digest;
                crystalline_index::hex_lower(&sha2::Sha256::digest(text.as_bytes()))
            },
        };
        let mut record = crystalline_index::EngramRecord::from_engram(
            &crystalline_core::parse_engram(&text).unwrap(),
            "staged.md",
            stamp,
        );
        record.content = text.clone();
        store.upsert_engram(notes, &record).await.unwrap();
        stage_fragment(&*store, notes, "staged.md", &text, true).await;
    }
    for name in ["one", "two"] {
        std::fs::write(tmp.path().join(name).join("late.md"), text("late")).unwrap();
    }
    let mut rx = engine.changes().subscribe();

    let result = engine.sync(None).await.unwrap();

    let mut announced = Vec::new();
    while let Ok(envelope) = rx.try_recv() {
        if let crystalline_service::changes::Change::Engram(change) = envelope.change {
            announced.push(format!("{}/{}", change.domain, change.permalink));
        }
    }
    assert_eq!(
        announced,
        [
            "one/late",
            "two/late",
            "one/staged",
            "two/staged",
            "notes/staged"
        ]
    );
    assert_eq!(result["failed"], serde_json::json!([]));
    let reports = result["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 2, "{result}");
    for report in reports {
        assert_eq!(report["added"], 1, "{report}");
        assert_eq!(report["updated"], 1, "{report}");
    }
    // The cross-domain pass at the end saw every rewritten row.
    let store = engine.store();
    let store = store.lock().await;
    let staged = store.lookup_id("one", "staged").await.unwrap().unwrap();
    let refs = store.outbound_refs(staged, None).await.unwrap();
    assert!(
        !refs.is_empty() && refs.iter().all(|r| r.resolved),
        "{refs:?}"
    );
}

/// The MANIFEST editor's verb is refused on a read-only domain, the
/// switch-off included (decision D4: the policies card is the way back), and
/// its switch-on runs the owner check, which the machine owner passes.
#[tokio::test]
async fn save_manifest_refuses_a_read_only_domain_and_checks_the_switch_on() {
    let (tmp, engine) = engine_fixture().await;
    let path = tmp.path().join("eng/MANIFEST.md");
    let current = std::fs::read_to_string(&path).unwrap();
    let on = current.replacen("\n---\n", "\nread_only: on\n---\n", 1);
    engine
        .save_manifest(
            "eng",
            &on,
            &crate::support::sha256_hex(current.as_bytes()),
            &Scope::Unrestricted,
            false,
        )
        .await
        .expect("the machine owner switches it on");
    assert!(engine.domain_is_read_only("eng").await);

    let back = on.replace("read_only: on", "read_only: off");
    let err = engine
        .save_manifest(
            "eng",
            &back,
            &crate::support::sha256_hex(on.as_bytes()),
            &Scope::Unrestricted,
            false,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::DomainReadOnly(_)), "{err}");
    assert_eq!(
        err.to_string(),
        "'eng' is read-only; its owner or a manager switches read_only off in the domain policies"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        on,
        "nothing was written"
    );
}

/// The CLI's `crystalline write` reaches the engine through the data-verb
/// dispatch (in process, or the daemon's ctl `tool` command), not through MCP,
/// so the close-folder hint is attached there too and the CLI can print it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_write_that_starts_a_close_folder_carries_the_hint() {
    let (_tmp, engine) = engine_fixture().await;
    let agent = crystalline_remote::ForwardedAgent::default();
    let write = |title: &str, folder: &str| {
        crystalline_service::route::run_tool_routed(
            &engine,
            "write_engram",
            serde_json::json!({
                "domain": "eng",
                "title": title,
                "folder": folder,
                "content": "A fact about the topic.",
            }),
            &agent,
            None,
        )
    };
    write("Roadmap", "atlas").await.unwrap();
    let second = write("Budget", "atlas").await.unwrap();
    assert!(second.get("close_folders").is_none(), "{second}");

    let receipt = write("Standup", "atlas-work").await.unwrap();
    assert_eq!(
        receipt["close_folders"],
        serde_json::json!([{"folder": "atlas", "engrams": 2}]),
        "{receipt}"
    );
    assert_eq!(
        receipt["folder_guidance"],
        crystalline_core::folders::FOLDER_GUIDANCE,
        "{receipt}"
    );
}

/// The data-verb dispatch (the CLI in process, and the daemon's ctl `tool`
/// command) uploads a file when `write_engram` names a `path`, as the MCP
/// tool does, and refuses `base64` without one. Before, an upload fell
/// through to an engram write and was refused for its missing title.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_write_with_a_path_uploads_the_file() {
    let (_tmp, engine) = engine_fixture().await;
    let agent = crystalline_remote::ForwardedAgent::default();
    let receipt = crystalline_service::route::run_tool_routed(
        &engine,
        "write_engram",
        serde_json::json!({
            "domain": "eng",
            "path": "assets/notes/hello.txt",
            "base64": "aGk=",
        }),
        &agent,
        None,
    )
    .await
    .unwrap();
    assert_eq!(receipt["path"], "assets/notes/hello.txt", "{receipt}");
    assert_eq!(receipt["size"], 2, "{receipt}");
    let (bytes, _) = engine
        .attachment_read("eng", "assets/notes/hello.txt")
        .await
        .unwrap();
    assert_eq!(bytes, b"hi");

    let err = crystalline_service::route::run_tool_routed(
        &engine,
        "write_engram",
        serde_json::json!({ "domain": "eng", "title": "Bytes", "base64": "aGk=" }),
        &agent,
        None,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("pass path"), "{err}");
}

/// The data-verb dispatch reads a file when `read_engram` names an
/// `assets/` path, as the MCP tool does: the file answer (path, mime, size,
/// sha256 and its text), and a refusal that asks for the domain without
/// one. Before, the identifier was looked up as an engram and missed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_read_of_an_assets_path_reads_the_file() {
    let (_tmp, engine) = engine_fixture().await;
    let agent = crystalline_remote::ForwardedAgent::default();
    crystalline_service::route::run_tool_routed(
        &engine,
        "write_engram",
        serde_json::json!({
            "domain": "eng",
            "path": "assets/notes/hello.txt",
            "base64": "aGk=",
        }),
        &agent,
        None,
    )
    .await
    .unwrap();
    let answer = crystalline_service::route::run_tool_routed(
        &engine,
        "read_engram",
        serde_json::json!({ "domain": "eng", "identifier": "assets/notes/hello.txt" }),
        &agent,
        None,
    )
    .await
    .unwrap();
    assert_eq!(answer["path"], "assets/notes/hello.txt", "{answer}");
    assert_eq!(answer["domain"], "eng", "{answer}");
    assert_eq!(answer["size"], 2, "{answer}");
    assert_eq!(answer["text"], "hi", "{answer}");
    assert!(answer["sha256"].is_string(), "{answer}");

    let err = crystalline_service::route::run_tool_routed(
        &engine,
        "read_engram",
        serde_json::json!({ "identifier": "assets/notes/hello.txt" }),
        &agent,
        None,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("needs domain"), "{err}");
}

/// An unknown status colour is named on the write that made it, at the line
/// the file holds it on.
#[tokio::test]
async fn a_write_with_an_unknown_status_colour_carries_markdown_findings() {
    let (tmp, engine) = engine_fixture().await;
    let receipt = engine
        .write_engram(&write_params(
            "eng",
            "Colours",
            "First line.\n\nBuild is :status[Done]{orange} today.",
        ))
        .await
        .unwrap();
    let finding = &receipt["markdown_findings"][0];
    assert_eq!(finding["code"], "Q006", "{receipt}");
    let on_disk = std::fs::read_to_string(tmp.path().join("eng/colours.md")).unwrap();
    let line = on_disk
        .lines()
        .position(|l| l.contains(":status[Done]{orange}"))
        .unwrap()
        + 1;
    assert_eq!(finding["line"], line, "{receipt}\n{on_disk}");
}

#[tokio::test]
async fn a_clean_write_has_no_markdown_findings_key() {
    let (_tmp, engine) = engine_fixture().await;
    let receipt = engine
        .write_engram(&write_params(
            "eng",
            "Clean",
            "Build is :status[Done]{green} today.",
        ))
        .await
        .unwrap();
    assert!(receipt.get("markdown_findings").is_none(), "{receipt}");
}

/// The edit receipt hears about the text the edit left behind.
#[tokio::test]
async fn an_edit_with_an_unknown_callout_kind_carries_markdown_findings() {
    let (_tmp, engine) = engine_fixture().await;
    let receipt = engine
        .edit_engram(&section_edit(
            "eng",
            "alpha",
            "insert_after_section",
            "# Alpha",
            "> [!DANGER]\n> Careful.",
        ))
        .await
        .unwrap();
    assert_eq!(receipt["markdown_findings"][0]["code"], "Q007", "{receipt}");
}

/// The receipt reads a domain's verify overrides the way validate does: a
/// dialect rule turned off is not named, a re-levelled one carries its new
/// severity.
#[tokio::test]
async fn markdown_findings_follow_the_domains_verify_overrides() {
    let (tmp, engine) = engine_fixture().await;
    std::fs::write(
        tmp.path().join("eng/.crystalline.yaml"),
        "verify:\n  rules:\n    Q006: off\n    Q007: error\n",
    )
    .unwrap();
    let written = engine
        .write_engram(&write_params(
            "eng",
            "Colours",
            "Build is :status[Done]{orange} today.",
        ))
        .await
        .unwrap();
    assert!(written.get("markdown_findings").is_none(), "{written}");

    let edited = engine
        .edit_engram(&section_edit(
            "eng",
            "alpha",
            "insert_after_section",
            "# Alpha",
            "> [!DANGER]\n> Careful.",
        ))
        .await
        .unwrap();
    let finding = &edited["markdown_findings"][0];
    assert_eq!(finding["code"], "Q007", "{edited}");
    assert_eq!(finding["severity"], "error", "{edited}");
}

/// A MANIFEST is rendered on the domain home, so its receipt names the
/// dialect findings the way validate does for it.
#[tokio::test]
async fn a_manifest_edit_with_an_unknown_callout_kind_carries_markdown_findings() {
    let (_tmp, engine) = engine_fixture().await;
    let receipt = engine
        .edit_engram(&section_edit(
            "eng",
            "manifest",
            "insert_after_section",
            "## When to Use",
            "> [!DANGER]\n> Careful.",
        ))
        .await
        .unwrap();
    assert_eq!(receipt["markdown_findings"][0]["code"], "Q007", "{receipt}");
}
