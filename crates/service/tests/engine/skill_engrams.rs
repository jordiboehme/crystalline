//! The write rules for skill engrams: a `type: skill` engram whose files live
//! under `assets/skills/<name>/`. A write, an edit and a save that leave a
//! skill behind are checked for a taken name, a provisioned folder and a
//! malformed version; a new skill gets version 1.0.0; and the receipt names
//! what keeps a skill from being served and when its version was not raised.
//! A co-editing room's save only notes: it sees half-typed values.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crystalline_core::config::{
    DomainEntry, GlobalConfig, ResponseFormat, ReviewMode, ServiceConfig,
};
use crystalline_core::skill_engram::SkillEngram;
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::collab::control::{self, Control};
use crystalline_service::collab::session::{CollabSessions, Joined};
use crystalline_service::params::{
    DeleteParams, EditParams, MoveParams, ReadParams, SaveParams, WriteParams,
};
use crystalline_service::{Engine, EngineError, Scope};
use serde_json::{Value, json};
use yrs::sync::{Message, MessageReader, SyncMessage};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{Doc, GetString, Options, ReadTxn, Text, Transact, Update};

const ALPHA: &str = "---\ntype: engram\ntitle: Alpha\npermalink: alpha\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Alpha\n\nA rule about alpha.\n";

fn manifest(name: &str, provisioning: Option<&str>) -> String {
    let provisioning = provisioning
        .map(|bullets| format!("\n## Provisioning\n\n{bullets}\n"))
        .unwrap_or_default();
    format!(
        "---\ntype: manifest\ntitle: {name}\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {name}\n\n## Scope\n\n- Everything about {name}\n\n## When to Use\n\n- Route here for {name} questions\n{provisioning}"
    )
}

/// A file domain `eng` holding MANIFEST (with `provisioning` bullets when
/// given) and alpha. `setup` runs on the temp root and the domain folder
/// before the first sync. The domain reviews changes when `review` is set.
async fn fixture_with(
    provisioning: Option<&str>,
    review: bool,
    setup: impl FnOnce(&std::path::Path, &std::path::Path),
) -> (
    tempfile::TempDir,
    Arc<Engine>,
    std::path::PathBuf,
    crate::support::ScratchStateDir,
) {
    fixture_in(provisioning, review, false, setup).await
}

/// [`fixture_with`], with a second file domain `ops` (MANIFEST only, at
/// `<root>/ops`) when `ops` is set.
async fn fixture_in(
    provisioning: Option<&str>,
    review: bool,
    ops: bool,
    setup: impl FnOnce(&std::path::Path, &std::path::Path),
) -> (
    tempfile::TempDir,
    Arc<Engine>,
    std::path::PathBuf,
    crate::support::ScratchStateDir,
) {
    fixture_built(provisioning, review, ops, false, setup).await
}

/// [`fixture`] with `eng` decided "serve everything", so its skills are
/// served, reviewing changes when `review` is set.
async fn served_fixture(
    review: bool,
) -> (
    tempfile::TempDir,
    Arc<Engine>,
    std::path::PathBuf,
    crate::support::ScratchStateDir,
) {
    fixture_built(None, review, false, true, |_, _| {}).await
}

/// [`fixture_in`], with `eng` decided "serve everything" when `decided` is
/// set.
async fn fixture_built(
    provisioning: Option<&str>,
    review: bool,
    ops: bool,
    decided: bool,
    setup: impl FnOnce(&std::path::Path, &std::path::Path),
) -> (
    tempfile::TempDir,
    Arc<Engine>,
    std::path::PathBuf,
    crate::support::ScratchStateDir,
) {
    let scratch = crate::support::ScratchStateDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig::default();
    let dir = root.join("eng");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("MANIFEST.md"), manifest("eng", provisioning)).unwrap();
    std::fs::write(dir.join("alpha.md"), ALPHA).unwrap();
    setup(&root, &dir);
    let mut entry = DomainEntry::file(dir.clone());
    if review {
        entry.review = Some(ReviewMode::Overlay);
    }
    if decided {
        entry.provision = Some(crystalline_core::config::Provision::all());
    }
    cfg.domains.insert("eng".to_string(), entry);
    if ops {
        let ops_dir = root.join("ops");
        std::fs::create_dir_all(&ops_dir).unwrap();
        std::fs::write(ops_dir.join("MANIFEST.md"), manifest("ops", None)).unwrap();
        cfg.domains
            .insert("ops".to_string(), DomainEntry::file(ops_dir));
    }
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(
        Engine::new(
            Arc::new(StoreLock::new(store)),
            cfg,
            None,
            Some(config_path),
        )
        .with_state_dir(root.join("state")),
    );
    engine.sync(None).await.unwrap();
    (tmp, engine, dir, scratch)
}

async fn fixture() -> (
    tempfile::TempDir,
    Arc<Engine>,
    std::path::PathBuf,
    crate::support::ScratchStateDir,
) {
    fixture_with(None, false, |_, _| {}).await
}

/// A `write_engram` of a skill engram titled `title` in `agent-skills/`,
/// carrying `metadata` as its skill keys.
fn skill(title: &str, metadata: Value) -> WriteParams {
    WriteParams {
        path: None,
        base64: None,
        domain: "eng".to_string(),
        title: title.to_string(),
        content: Some("## Steps\n\nDo it.".to_string()),
        folder: Some("agent-skills".to_string()),
        engram_type: Some("skill".to_string()),
        tags: vec!["eng".to_string()],
        status: None,
        metadata: Some(metadata),
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

/// A valid skill named `name` at version 1.0.0.
fn full(title: &str, name: &str) -> WriteParams {
    skill(
        title,
        json!({"name": name, "description": format!("The {name} skill."), "version": "1.0.0"}),
    )
}

fn edit(identifier: &str, operation: &str) -> EditParams {
    EditParams {
        identifier: identifier.to_string(),
        domain: "eng".to_string(),
        operation: operation.to_string(),
        ..EditParams::default()
    }
}

fn find_replace(identifier: &str, find: &str, with: &str) -> EditParams {
    EditParams {
        find_text: Some(find.to_string()),
        content: Some(with.to_string()),
        ..edit(identifier, "find_replace")
    }
}

fn alice() -> Scope {
    Scope::User {
        account: "alice".to_string(),
        admin: false,
    }
}

fn bob() -> Scope {
    Scope::User {
        account: "bob".to_string(),
        admin: false,
    }
}

fn message(e: &EngineError) -> String {
    e.to_string()
}

fn read_file(dir: &std::path::Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap()
}

fn has_skill_keys(receipt: &Value) -> bool {
    ["skill_findings", "skill_hint", "skill_notice"]
        .iter()
        .any(|key| receipt.get(key).is_some())
}

#[tokio::test]
async fn a_skill_engram_write_lands_with_no_skill_keys_on_the_receipt() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    let receipt = engine.write_engram(&full("One", "one")).await.unwrap();
    assert!(!has_skill_keys(&receipt), "{receipt}");
    assert!(dir.join("agent-skills/one.md").exists());
}

#[tokio::test]
async fn a_new_skill_without_version_gets_1_0_0_and_a_notice() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    let receipt = engine
        .write_engram(&skill(
            "One",
            json!({"name": "one", "description": "The one skill."}),
        ))
        .await
        .unwrap();
    let stored = read_file(&dir, "agent-skills/one.md");
    assert!(stored.contains("\nversion: 1.0.0\n"), "{stored}");
    let notice = receipt["skill_notice"].as_str().unwrap();
    assert!(notice.contains("1.0.0"), "{notice}");
    assert!(notice.contains("`one`"), "{notice}");
    let parsed = SkillEngram::from_source("agent-skills/one.md", &stored).unwrap();
    assert_eq!(parsed.version.as_deref(), Some("1.0.0"));
}

#[tokio::test]
async fn a_malformed_version_is_refused() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    let refused = engine
        .write_engram(&skill(
            "One",
            json!({"name": "one", "description": "d", "version": "1.0"}),
        ))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    assert!(message(&refused).contains("MAJOR.MINOR.PATCH"), "{refused}");
    assert!(!dir.join("agent-skills/one.md").exists());

    engine.write_engram(&full("Two", "two")).await.unwrap();
    let refused = engine
        .edit_engram(&find_replace("two", "version: 1.0.0", "version: v2"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    assert!(message(&refused).contains("`v2`"), "{refused}");
    assert!(message(&refused).contains("MAJOR.MINOR.PATCH"), "{refused}");
    assert!(read_file(&dir, "agent-skills/two.md").contains("version: 1.0.0"));
}

#[tokio::test]
async fn an_edit_that_keeps_an_old_malformed_version_lands() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, false, |_, dir| {
        std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
        std::fs::write(
            dir.join("agent-skills/old.md"),
            "---\ntype: skill\ntitle: Old\npermalink: old\nname: old\ndescription: An old skill.\nversion: 2\nstatus: stable\n---\n\n# Old\n\nSteps.\n",
        )
        .unwrap();
    })
    .await;
    let receipt = engine
        .edit_engram(&EditParams {
            content: Some("More steps.".to_string()),
            ..edit("old", "append")
        })
        .await
        .unwrap();
    let findings = receipt["skill_findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| f["code"] == "K003"), "{receipt}");
    assert!(
        findings.iter().all(|f| f["message"]
            .as_str()
            .unwrap()
            .contains("is not served until this is fixed")),
        "{receipt}"
    );
    let stored = read_file(&dir, "agent-skills/old.md");
    assert!(stored.contains("More steps."), "{stored}");
    assert!(stored.contains("version: 2\n"), "{stored}");
}

#[tokio::test]
async fn a_second_skill_with_a_taken_name_is_refused_naming_the_first() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "shared")).await.unwrap();
    let refused = engine
        .write_engram(&full("Two", "shared"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    let text = message(&refused);
    assert!(text.contains("skill name `shared`"), "{text}");
    assert!(text.contains("agent-skills/one.md"), "{text}");
    assert!(text.contains("domain `eng`"), "{text}");
    assert!(!dir.join("agent-skills/two.md").exists());
}

#[tokio::test]
async fn a_skill_named_like_a_folder_skill_is_refused() {
    let (_tmp, engine, _dir, _scratch) = fixture_with(Some("- skills: tools"), false, |_, dir| {
        std::fs::create_dir_all(dir.join("tools/x")).unwrap();
        std::fs::write(
            dir.join("tools/x/SKILL.md"),
            "---\nname: x\ndescription: The x skill.\n---\n\n# x\n",
        )
        .unwrap();
    })
    .await;
    let refused = engine.write_engram(&full("X", "x")).await.unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    let text = message(&refused);
    assert!(text.contains("folder skill"), "{text}");
    assert!(text.contains("tools/x"), "{text}");
}

#[tokio::test]
async fn a_folder_skill_outside_the_domain_blocks_only_the_owner() {
    let (_tmp, engine, _dir, _scratch) =
        fixture_with(Some("- skills: ../tools"), false, |root, _| {
            std::fs::create_dir_all(root.join("tools/x")).unwrap();
            std::fs::write(
                root.join("tools/x/SKILL.md"),
                "---\nname: x\ndescription: The x skill.\n---\n\n# x\n",
            )
            .unwrap();
        })
        .await;
    let refused = engine
        .write_engram_as(&full("X", "x"), None, &Scope::Unrestricted)
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert!(message(&refused).contains("folder skill"), "{refused}");

    let receipt = engine
        .write_engram_as(&full("X", "x"), None, &alice())
        .await
        .unwrap();
    let text = receipt.to_string();
    assert!(
        !text.contains("tools"),
        "no outside folder is named: {text}"
    );
}

#[tokio::test]
async fn a_skill_engram_in_a_provisioned_folder_is_refused_with_agent_skills_suggested() {
    let (_tmp, engine, dir, _scratch) =
        fixture_with(Some("- skills: skills\n- commands: cmds"), false, |_, _| {}).await;
    for (folder, declared) in [
        ("skills", "skills"),
        ("skills/sub", "skills"),
        ("cmds", "cmds"),
    ] {
        let refused = engine
            .write_engram(&WriteParams {
                folder: Some(folder.to_string()),
                ..full("X", "x")
            })
            .await
            .unwrap_err();
        assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
        let text = message(&refused);
        assert!(text.contains(&format!("`{declared}/`")), "{text}");
        assert!(text.contains("agent-skills/"), "{text}");
        assert!(!dir.join(folder).join("x.md").exists());
    }
    let plain = engine
        .write_engram(&WriteParams {
            folder: Some("skills".to_string()),
            engram_type: Some("engram".to_string()),
            ..full("Plain", "plain")
        })
        .await;
    if let Err(e) = plain {
        assert!(
            !message(&e).contains("skill engrams cannot live"),
            "a plain engram is not refused by the skill rule: {e}"
        );
    }
}

#[tokio::test]
async fn an_edit_that_turns_an_engram_into_a_skill_is_checked_like_a_create() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    // Without a name and a description it is refused, as a create is.
    let refused = engine
        .edit_engram(&find_replace("alpha", "type: engram", "type: skill"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    let text = message(&refused);
    assert!(
        text.contains("`name`") && text.contains("`description`"),
        "{text}"
    );
    // An edit writes frontmatter, not the metadata parameter.
    assert!(text.contains("keys to the frontmatter"), "{text}");
    assert!(!text.contains("metadata"), "{text}");
    assert!(read_file(&dir, "alpha.md").contains("type: engram"));

    let receipt = engine
        .edit_engram(&find_replace(
            "alpha",
            "type: engram",
            "type: skill\nname: alpha\ndescription: The alpha skill.",
        ))
        .await
        .unwrap();
    let stored = read_file(&dir, "alpha.md");
    assert!(stored.contains("\nversion: 1.0.0\n"), "{stored}");
    assert!(
        receipt["skill_notice"].as_str().unwrap().contains("1.0.0"),
        "{receipt}"
    );

    engine.write_engram(&full("One", "taken")).await.unwrap();
    engine
        .write_engram(&WriteParams {
            engram_type: Some("engram".to_string()),
            ..full("Beta", "taken")
        })
        .await
        .unwrap();
    let refused = engine
        .edit_engram(&find_replace("beta", "type: engram", "type: skill"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert!(
        message(&refused).contains("agent-skills/one.md"),
        "{refused}"
    );
}

#[tokio::test]
async fn a_new_skill_without_name_or_description_is_refused() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    let refused = engine
        .write_engram(&skill("One", json!({"name": "one", "version": "1.0.0"})))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    let text = message(&refused);
    assert!(text.contains("`description`"), "{text}");
    assert!(!text.contains("`name`"), "{text}");
    assert!(text.contains("plain keys in metadata"), "{text}");
    assert!(!dir.join("agent-skills/one.md").exists());

    let refused = engine
        .write_engram(&skill("Two", json!({"description": "Does two."})))
        .await
        .unwrap_err();
    let text = message(&refused);
    assert!(
        text.contains("`name`") && text.contains("lowercase letters"),
        "the refusal names the field and the Agent Skills rule: {text}"
    );
    assert!(!dir.join("agent-skills/two.md").exists());

    // Only the version missing: filled, never refused.
    let receipt = engine
        .write_engram(&skill(
            "Three",
            json!({"name": "three", "description": "Does three."}),
        ))
        .await
        .unwrap();
    assert!(receipt.get("skill_findings").is_none(), "{receipt}");
}

#[tokio::test]
async fn a_skill_with_a_listed_allowed_tools_lands_with_a_k002_finding() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    let receipt = engine
        .write_engram(&skill(
            "One",
            json!({
                "name": "one",
                "description": "The one skill.",
                "version": "1.0.0",
                "allowed-tools": ["Bash", "Read"],
            }),
        ))
        .await
        .unwrap();
    assert_eq!(receipt["skill_findings"][0]["code"], "K002", "{receipt}");
    assert!(
        receipt["skill_findings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("`allowed-tools`"),
        "{receipt}"
    );
    assert!(dir.join("agent-skills/one.md").exists());
}

#[tokio::test]
async fn an_edit_that_changes_the_body_without_a_raise_carries_a_hint() {
    let (_tmp, engine, _dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    let receipt = engine
        .edit_engram(&EditParams {
            section: Some("Steps".to_string()),
            content: Some("Do it twice.".to_string()),
            ..edit("one", "replace_section")
        })
        .await
        .unwrap();
    let hint = receipt["skill_hint"].as_str().unwrap();
    assert!(hint.contains("1.0.0"), "{hint}");
}

#[tokio::test]
async fn an_edit_that_raises_the_version_carries_no_hint() {
    let (_tmp, engine, _dir, _scratch) = fixture().await;
    engine
        .write_engram(&WriteParams {
            content: Some("## Steps\n\nWorks with 1.0.0.".to_string()),
            ..full("One", "one")
        })
        .await
        .unwrap();
    // Both the version and the body change in one write.
    let receipt = engine
        .edit_engram(&find_replace("one", "1.0.0", "1.1.0"))
        .await
        .unwrap();
    assert!(receipt.get("skill_hint").is_none(), "{receipt}");
    assert!(!has_skill_keys(&receipt), "{receipt}");
}

#[tokio::test]
async fn an_edit_of_tags_only_carries_no_hint() {
    let (_tmp, engine, _dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    let receipt = engine
        .edit_engram(&EditParams {
            key: Some("tags".to_string()),
            values: Some(vec!["eng".to_string(), "more".to_string()]),
            ..edit("one", "set_frontmatter")
        })
        .await
        .unwrap();
    assert!(!has_skill_keys(&receipt), "{receipt}");
}

#[tokio::test]
async fn an_old_skill_typed_engram_without_name_still_edits() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, false, |_, dir| {
        std::fs::write(
            dir.join("legacy.md"),
            "---\ntype: skill\ntitle: Legacy\npermalink: legacy\nstatus: stable\n---\n\n# Legacy\n\nOld text.\n",
        )
        .unwrap();
    })
    .await;
    let receipt = engine
        .edit_engram(&EditParams {
            content: Some("New text.".to_string()),
            ..edit("legacy", "append")
        })
        .await
        .unwrap();
    let stored = read_file(&dir, "legacy.md");
    assert!(stored.contains("New text."), "{stored}");
    assert!(!stored.contains("version:"), "no fill on an edit: {stored}");
    assert!(receipt.get("skill_notice").is_none(), "{receipt}");
    assert_eq!(receipt["skill_findings"][0]["code"], "K001", "{receipt}");
}

#[tokio::test]
async fn an_overwrite_of_a_skill_keeps_its_own_name() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    engine
        .write_engram(&WriteParams {
            overwrite: true,
            content: Some("## Steps\n\nDo it again.".to_string()),
            ..skill(
                "One",
                json!({"name": "one", "description": "d", "version": "1.0.1"}),
            )
        })
        .await
        .unwrap();
    assert!(read_file(&dir, "agent-skills/one.md").contains("Do it again."));
}

/// The three skill keys land once each, at the top level, and the model reads
/// them back.
fn assert_top_level_skill_keys(stored: &str) {
    let lines: Vec<&str> = stored.lines().collect();
    let count = |prefix: &str| lines.iter().filter(|l| l.starts_with(prefix)).count();
    assert_eq!(count("description:"), 1, "{stored}");
    assert_eq!(count("name: n"), 1, "{stored}");
    assert_eq!(count("version: 1.0.0"), 1, "{stored}");
    let parsed = SkillEngram::from_source("agent-skills/n.md", stored).unwrap();
    assert_eq!(parsed.name.as_deref(), Some("n"));
    assert_eq!(parsed.description.as_deref(), Some("d"));
    assert_eq!(parsed.version.as_deref(), Some("1.0.0"));
}

#[tokio::test]
async fn skill_keys_passed_as_metadata_land_as_top_level_frontmatter() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine
        .write_engram(&skill(
            "N",
            json!({"name": "n", "description": "d", "version": "1.0.0"}),
        ))
        .await
        .unwrap();
    assert_top_level_skill_keys(&read_file(&dir, "agent-skills/n.md"));
}

#[tokio::test]
async fn skill_keys_in_a_content_frontmatter_block_land_the_same_way() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine
        .write_engram(&WriteParams {
            content: Some(
                "---\nname: n\ndescription: d\nversion: 1.0.0\n---\n\n## Steps\n\nDo it."
                    .to_string(),
            ),
            metadata: None,
            ..skill("N", Value::Null)
        })
        .await
        .unwrap();
    assert_top_level_skill_keys(&read_file(&dir, "agent-skills/n.md"));
}

#[tokio::test]
async fn a_review_mode_write_checks_names_against_the_authors_view() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, true, |_, _| {}).await;
    let drafted = engine
        .write_engram_as(&full("One", "n"), None, &alice())
        .await
        .unwrap();
    assert_eq!(drafted["draft"], true, "{drafted}");
    assert!(!dir.join("agent-skills/one.md").exists());

    // Bob does not see alice's draft, so her name does not block his.
    engine
        .write_engram_as(&full("Bobs", "n"), None, &bob())
        .await
        .unwrap();
    // Alice's own draft blocks her second skill of that name.
    let refused = engine
        .write_engram_as(&full("Two", "n"), None, &alice())
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert!(
        message(&refused).contains("agent-skills/one.md"),
        "{refused}"
    );
}

/// A REST save (Fluid's Mod-S save outside a room) meets the write rules.
#[tokio::test]
async fn a_save_outside_a_room_refuses_a_malformed_version() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "one".to_string(),
                domain: Some("eng".to_string()),
                ..ReadParams::default()
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let stored = read_file(&dir, "agent-skills/one.md");
    let refused = engine
        .save_engram_joined(
            &SaveParams {
                domain: "eng".to_string(),
                identifier: "one".to_string(),
                content: stored.replace("version: 1.0.0", "version: 1.1"),
                expected_checksum: read["checksum"].as_str().unwrap().to_string(),
            },
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
}

// --- the co-editing room ----------------------------------------------------

fn frame_update(update: Vec<u8>) -> Vec<u8> {
    Message::Sync(SyncMessage::Update(update)).encode_v1()
}

fn messages_of(bytes: &[u8]) -> Vec<Message> {
    let mut decoder = DecoderV1::from(bytes);
    MessageReader::new(&mut decoder)
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A JS-shaped client doc, synced against the session.
async fn sync_client(joined: &Joined) -> Doc {
    let doc = Doc::with_options(Options {
        offset_kind: yrs::OffsetKind::Utf16,
        ..Options::default()
    });
    let sv = doc.transact().state_vector();
    let replies = joined
        .session
        .handle_frame(
            joined.conn,
            &Message::Sync(SyncMessage::SyncStep1(sv)).encode_v1(),
        )
        .await;
    let Message::Sync(SyncMessage::SyncStep2(update)) = &messages_of(&replies[0])[0] else {
        panic!("step1 is answered with step2");
    };
    doc.transact_mut()
        .apply_update(Update::decode_v1(update).unwrap())
        .unwrap();
    doc
}

/// Clear the text and refill it with `content`, in one transaction.
async fn replace_all(joined: &Joined, doc: &Doc, content: &str) {
    let text = doc.get_or_insert_text("content");
    let update = {
        let mut txn = doc.transact_mut();
        let len = text.get_string(&txn).encode_utf16().count() as u32;
        text.remove_range(&mut txn, 0, len);
        text.insert(&mut txn, 0, content);
        txn.encode_update_v1()
    };
    joined
        .session
        .handle_frame(joined.conn, &frame_update(update))
        .await;
}

/// The next control on this receiver, skipping sync and awareness frames.
async fn next_control(
    rx: &mut tokio::sync::broadcast::Receiver<crystalline_service::collab::session::Frame>,
) -> Control {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a control frame arrives in time")
            .expect("the broadcast channel stays open");
        let mut decoder = DecoderV1::from(frame.bytes.as_ref());
        for message in MessageReader::new(&mut decoder).flatten() {
            if let Message::Custom(control::CONTROL_TAG, payload) = message
                && let Some(found) = control::decode(&payload)
            {
                return found;
            }
        }
    }
}

/// A room saves on a debounce while somebody types, so it sees a half-typed
/// `version: 1.1` and a half-typed `name`. Its save lands them as typed: no
/// refusal, no fill, and the skill's files stay where they are. (The receipt
/// notes are pinned by the unit tests in `skill_engrams.rs`: a room's receipt
/// does not reach its clients.)
#[tokio::test]
async fn a_room_save_only_notes_and_never_refuses_a_half_typed_version() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    engine
        .attachment_write("eng", "assets/skills/one/run.sh", b"echo hi\n".to_vec())
        .await
        .unwrap();
    let stored = read_file(&dir, "agent-skills/one.md");
    let typed = stored
        .replace("version: 1.0.0", "version: 1.1")
        .replace("name: one", "name: release-c");

    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions.join("eng", "one", None).await.unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &typed).await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let saved = next_control(&mut joined.rx).await;
    assert!(matches!(saved, Control::Saved { .. }), "{saved:?}");

    let landed = read_file(&dir, "agent-skills/one.md");
    assert_eq!(landed, typed, "the room's text lands as typed");
    assert!(dir.join("assets/skills/one/run.sh").exists());
    assert!(!dir.join("assets/skills/release-c").exists());
}

// --- skill files: the limits and the version hint ------------------------

/// A text `write_engram` upload of `path` holding `content`.
fn upload(path: &str, content: &str, overwrite: bool) -> WriteParams {
    WriteParams {
        path: Some(path.to_string()),
        base64: None,
        domain: "eng".to_string(),
        title: String::new(),
        content: Some(content.to_string()),
        folder: None,
        engram_type: None,
        tags: Vec::new(),
        status: None,
        metadata: None,
        overwrite,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

/// Upload `count` small files into `assets/skills/<name>/` as `scope`.
async fn upload_many(engine: &Engine, name: &str, count: usize, scope: &Scope) {
    for i in 0..count {
        engine
            .upload_attachment(
                &upload(&format!("assets/skills/{name}/f{i}.txt"), "x", false),
                scope,
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("upload {i}: {e}"));
    }
}

const MIB: usize = 1024 * 1024;

#[tokio::test]
async fn the_513th_file_of_a_skill_is_refused() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    upload_many(&engine, "release-checks", 512, &Scope::Unrestricted).await;
    let refused = engine
        .upload_attachment(
            &upload("assets/skills/release-checks/last.txt", "x", false),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    assert!(message(&refused).contains("512 files"), "{refused}");
    assert!(message(&refused).contains("release-checks"), "{refused}");
    assert!(!dir.join("assets/skills/release-checks/last.txt").exists());
    // Another skill's folder has its own count.
    engine
        .upload_attachment(
            &upload("assets/skills/other/a.txt", "x", false),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_file_that_takes_a_skill_past_16_mib_is_refused() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    let eight = "a".repeat(8 * MIB);
    for name in ["one", "two"] {
        engine
            .upload_attachment(
                &upload(&format!("assets/skills/big/{name}.txt"), &eight, false),
                &Scope::Unrestricted,
                None,
            )
            .await
            .unwrap();
    }
    let refused = engine
        .upload_attachment(
            &upload("assets/skills/big/three.txt", &"b".repeat(1024), false),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    assert!(message(&refused).contains("16 MiB"), "{refused}");
    assert!(!dir.join("assets/skills/big/three.txt").exists());
}

#[tokio::test]
async fn replacing_a_file_counts_its_new_size_only() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    let eight = "a".repeat(8 * MIB);
    for name in ["one", "two"] {
        engine
            .upload_attachment(
                &upload(&format!("assets/skills/big/{name}.txt"), &eight, false),
                &Scope::Unrestricted,
                None,
            )
            .await
            .unwrap();
    }
    let other = "c".repeat(8 * MIB);
    engine
        .upload_attachment(
            &upload("assets/skills/big/one.txt", &other, true),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap();
    assert_eq!(read_file(&dir, "assets/skills/big/one.txt"), other);
}

/// A replaced file is not counted twice: 8 MiB and 7 MiB, then the 7 MiB
/// file grows to 8 MiB, which is 16 MiB and allowed (23 MiB if its old size
/// still counted).
#[tokio::test]
async fn a_replacement_that_grows_counts_its_old_size_out() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    for (name, len) in [("one", 8 * MIB), ("two", 7 * MIB)] {
        engine
            .upload_attachment(
                &upload(
                    &format!("assets/skills/big/{name}.txt"),
                    &"a".repeat(len),
                    false,
                ),
                &Scope::Unrestricted,
                None,
            )
            .await
            .unwrap();
    }
    let grown = "c".repeat(8 * MIB);
    engine
        .upload_attachment(
            &upload("assets/skills/big/two.txt", &grown, true),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap();
    assert_eq!(read_file(&dir, "assets/skills/big/two.txt"), grown);
}

#[tokio::test]
async fn an_upload_into_a_skill_folder_names_the_version_to_raise() {
    let (_tmp, engine, _dir, _scratch) = fixture().await;
    engine
        .write_engram(&full("Release checks", "release-checks"))
        .await
        .unwrap();
    let receipt = engine
        .upload_attachment(
            &upload("assets/skills/release-checks/run.sh", "echo hi\n", false),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap();
    let hint = receipt["skill_hint"].as_str().unwrap_or_default();
    assert!(hint.contains("release-checks"), "{receipt}");
    assert!(hint.contains("1.0.0"), "{receipt}");
    assert!(hint.contains("`release-checks`"), "{receipt}");

    // A delete of a skill file names the version to raise as well.
    let deleted = engine
        .delete_engram(&DeleteParams {
            identifier: "assets/skills/release-checks/run.sh".to_string(),
            domain: "eng".to_string(),
            expected_checksum: None,
        })
        .await
        .unwrap();
    let hint = deleted["skill_hint"].as_str().unwrap_or_default();
    assert!(
        hint.contains("release-checks") && hint.contains("1.0.0"),
        "{deleted}"
    );
}

#[tokio::test]
async fn an_unchanged_upload_or_one_with_no_skill_engram_has_no_hint() {
    let (_tmp, engine, _dir, _scratch) = fixture().await;
    engine
        .write_engram(&full("Release checks", "release-checks"))
        .await
        .unwrap();
    let file = upload("assets/skills/release-checks/run.sh", "echo hi\n", true);
    engine
        .upload_attachment(&file, &Scope::Unrestricted, None)
        .await
        .unwrap();
    let again = engine
        .upload_attachment(&file, &Scope::Unrestricted, None)
        .await
        .unwrap();
    assert_eq!(again["unchanged"], true, "{again}");
    assert!(again.get("skill_hint").is_none(), "{again}");

    let orphan = engine
        .upload_attachment(
            &upload("assets/skills/orphan/run.sh", "echo hi\n", false),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap();
    assert!(orphan.get("skill_hint").is_none(), "{orphan}");
    let plain = engine
        .upload_attachment(
            &upload("assets/notes.txt", "hi", false),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap();
    assert!(plain.get("skill_hint").is_none(), "{plain}");
}

#[tokio::test]
async fn limits_count_the_authors_draft_files_in_review_mode() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, true, |_, _| {}).await;
    upload_many(&engine, "release-checks", 512, &alice()).await;
    assert!(!dir.join("assets/skills/release-checks/f0.txt").exists());
    let refused = engine
        .upload_attachment(
            &upload("assets/skills/release-checks/last.txt", "x", false),
            &alice(),
            None,
        )
        .await
        .unwrap_err();
    assert!(message(&refused).contains("512 files"), "{refused}");
    // Bob does not see alice's drafts, so his upload is his first file.
    let landed = engine
        .upload_attachment(
            &upload("assets/skills/release-checks/last.txt", "x", false),
            &bob(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(landed["draft"], true, "{landed}");
}

// --- the folder follows the skill: rename, move and delete -----------------

const RUN: &[u8] = b"echo run\n";
const NOTES: &[u8] = b"unlinked notes\n";

/// A skill engram titled `title` named `name`, whose body links
/// `run.sh` in its folder, plus that file and an unlinked `notes.txt`.
async fn skill_with_files(engine: &Engine, title: &str, name: &str) {
    engine
        .write_engram(&WriteParams {
            content: Some(format!(
                "## Steps\n\nRun [the script](../assets/skills/{name}/run.sh)."
            )),
            ..full(title, name)
        })
        .await
        .unwrap();
    for (file, bytes) in [("run.sh", RUN), ("notes.txt", NOTES)] {
        engine
            .attachment_write(
                "eng",
                &format!("assets/skills/{name}/{file}"),
                bytes.to_vec(),
            )
            .await
            .unwrap();
    }
}

/// The attachment paths `domain` lists, sorted.
async fn listed(engine: &Engine, domain: &str) -> Vec<String> {
    let mut paths: Vec<String> = engine
        .attachment_list(domain)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.path)
        .collect();
    paths.sort();
    paths
}

fn set_key(identifier: &str, key: &str, value: &str) -> EditParams {
    EditParams {
        key: Some(key.to_string()),
        value: Some(value.to_string()),
        ..edit(identifier, "set_frontmatter")
    }
}

fn move_to(identifier: &str, destination: &str, domain: Option<&str>) -> MoveParams {
    MoveParams {
        identifier: identifier.to_string(),
        domain: "eng".to_string(),
        destination: destination.to_string(),
        destination_domain: domain.map(str::to_string),
        permalink: None,
        update_links: None,
    }
}

fn delete(identifier: &str) -> DeleteParams {
    DeleteParams {
        identifier: identifier.to_string(),
        domain: "eng".to_string(),
        expected_checksum: None,
    }
}

fn paths_of(receipt: &Value, key: &str) -> Vec<String> {
    let mut paths: Vec<String> = receipt[key]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| entry["path"].as_str().unwrap().to_string())
        .collect();
    paths.sort();
    paths
}

#[tokio::test]
async fn renaming_a_skill_moves_its_whole_folder() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    let receipt = engine
        .edit_engram(&set_key("n", "name", "m"))
        .await
        .unwrap();

    assert_eq!(
        listed(&engine, "eng").await,
        ["assets/skills/m/notes.txt", "assets/skills/m/run.sh"]
    );
    assert!(!dir.join("assets/skills/n/run.sh").exists());
    assert_eq!(read_file(&dir, "assets/skills/m/run.sh").as_bytes(), RUN);
    let moved = receipt["skill_files_moved"].as_array().unwrap();
    assert_eq!(moved.len(), 2, "{receipt}");
    assert!(
        moved.contains(&json!({"from": "assets/skills/n/run.sh", "to": "assets/skills/m/run.sh"})),
        "{receipt}"
    );
    assert!(receipt.get("skill_files_left").is_none(), "{receipt}");
    let stored = read_file(&dir, "agent-skills/n.md");
    assert!(stored.contains("(../assets/skills/m/run.sh)"), "{stored}");
    assert!(stored.contains("\nname: m\n"), "{stored}");
}

#[tokio::test]
async fn a_rename_onto_a_folder_with_files_is_refused() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    engine
        .attachment_write("eng", "assets/skills/m/x.sh", b"x".to_vec())
        .await
        .unwrap();
    let refused = engine
        .edit_engram(&set_key("n", "name", "m"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert!(
        message(&refused).contains("assets/skills/m/ already holds files"),
        "{refused}"
    );
    assert_eq!(
        listed(&engine, "eng").await,
        [
            "assets/skills/m/x.sh",
            "assets/skills/n/notes.txt",
            "assets/skills/n/run.sh"
        ]
    );
    assert!(read_file(&dir, "agent-skills/n.md").contains("\nname: n\n"));
}

/// A room save renamed `one` to `release-c` and left the files where they
/// were (the state is placed on disk here). Setting the name back to `one`
/// lands, since the folder is the skill's own, and setting `release-c` again
/// then moves the files.
#[tokio::test]
async fn renaming_a_skill_back_onto_its_own_stranded_folder_lands() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, false, |_, dir| {
        std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
        std::fs::write(
            dir.join("agent-skills/one.md"),
            "---\ntype: skill\ntitle: One\npermalink: one\nname: release-c\ndescription: The one skill.\nversion: 1.0.0\nstatus: stable\n---\n\n# One\n\nRun [it](../assets/skills/one/run.sh).\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("assets/skills/one")).unwrap();
        std::fs::write(dir.join("assets/skills/one/run.sh"), RUN).unwrap();
        std::fs::write(dir.join("assets/skills/one/notes.txt"), NOTES).unwrap();
    })
    .await;
    let back = engine
        .edit_engram(&set_key("one", "name", "one"))
        .await
        .unwrap();
    assert!(back.get("skill_files_left").is_none(), "{back}");
    assert!(read_file(&dir, "agent-skills/one.md").contains("\nname: one\n"));
    assert!(dir.join("assets/skills/one/run.sh").exists());

    let renamed = engine
        .edit_engram(&set_key("one", "name", "release-c"))
        .await
        .unwrap();
    assert_eq!(
        renamed["skill_files_moved"].as_array().unwrap().len(),
        2,
        "{renamed}"
    );
    assert_eq!(
        listed(&engine, "eng").await,
        [
            "assets/skills/release-c/notes.txt",
            "assets/skills/release-c/run.sh"
        ]
    );
    let stored = read_file(&dir, "agent-skills/one.md");
    assert!(
        stored.contains("(../assets/skills/release-c/run.sh)"),
        "{stored}"
    );
}

/// The literal room case: a room save renamed `one` to `release-c` and left
/// the files in `assets/skills/one/`, with a body that links nothing there.
/// Following the room's notice, `name: one` lands (the skill holds no files
/// under `release-c`, so it takes its folder back), and `release-c` then
/// moves the files.
#[tokio::test]
async fn the_room_notice_steps_move_the_files_after_a_room_rename() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    engine
        .attachment_write("eng", "assets/skills/one/run.sh", RUN.to_vec())
        .await
        .unwrap();
    let typed = read_file(&dir, "agent-skills/one.md").replace("name: one", "name: release-c");
    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions.join("eng", "one", None).await.unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &typed).await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let saved = next_control(&mut joined.rx).await;
    assert!(matches!(saved, Control::Saved { .. }), "{saved:?}");
    assert_eq!(read_file(&dir, "agent-skills/one.md"), typed);

    let back = engine
        .edit_engram(&set_key("one", "name", "one"))
        .await
        .unwrap();
    assert!(back.get("skill_files_left").is_none(), "{back}");
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/one/run.sh"]);

    let renamed = engine
        .edit_engram(&set_key("one", "name", "release-c"))
        .await
        .unwrap();
    assert_eq!(
        renamed["skill_files_moved"],
        json!([{"from": "assets/skills/one/run.sh", "to": "assets/skills/release-c/run.sh"}]),
        "{renamed}"
    );
    assert_eq!(
        listed(&engine, "eng").await,
        ["assets/skills/release-c/run.sh"]
    );
    assert!(dir.join("assets/skills/release-c/run.sh").exists());
    assert!(!dir.join("assets/skills/one/run.sh").exists());
}

/// Two skill engrams named `n` came in through a merge; renaming one leaves
/// the folder to the other.
#[tokio::test]
async fn a_rename_leaves_the_folder_while_another_skill_keeps_the_old_name() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, false, |_, dir| {
        std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
        for title in ["first", "second"] {
            std::fs::write(
                dir.join(format!("agent-skills/{title}.md")),
                format!("---\ntype: skill\ntitle: {title}\npermalink: {title}\nname: n\ndescription: The n skill.\nversion: 1.0.0\nstatus: stable\n---\n\n# {title}\n\nSteps.\n"),
            )
            .unwrap();
        }
        std::fs::create_dir_all(dir.join("assets/skills/n")).unwrap();
        std::fs::write(dir.join("assets/skills/n/run.sh"), RUN).unwrap();
    })
    .await;
    let receipt = engine
        .edit_engram(&set_key("first", "name", "m"))
        .await
        .unwrap();
    assert!(receipt.get("skill_files_moved").is_none(), "{receipt}");
    assert!(
        receipt["skill_notice"]
            .as_str()
            .unwrap()
            .contains("agent-skills/second.md"),
        "{receipt}"
    );
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/n/run.sh"]);
    assert!(dir.join("assets/skills/n/run.sh").exists());
}

#[tokio::test]
async fn set_frontmatter_version_on_a_skill_meets_the_version_rules() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("N", "n")).await.unwrap();
    engine
        .edit_engram(&set_key("n", "version", "1.1.0"))
        .await
        .unwrap();
    assert!(read_file(&dir, "agent-skills/n.md").contains("\nversion: 1.1.0\n"));
    let refused = engine
        .edit_engram(&set_key("n", "version", "1.2"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    assert!(message(&refused).contains("MAJOR.MINOR.PATCH"), "{refused}");
    assert!(read_file(&dir, "agent-skills/n.md").contains("\nversion: 1.1.0\n"));
    let cleared = engine
        .edit_engram(&EditParams {
            value: None,
            ..set_key("n", "version", "")
        })
        .await
        .unwrap_err();
    assert!(message(&cleared).contains("cannot be removed"), "{cleared}");
}

#[tokio::test]
async fn set_frontmatter_name_refuses_an_invalid_or_taken_name() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("N", "n")).await.unwrap();
    engine.write_engram(&full("Other", "other")).await.unwrap();
    let invalid = engine
        .edit_engram(&set_key("n", "name", "Bad/Name"))
        .await
        .unwrap_err();
    assert!(matches!(invalid, EngineError::Invalid(_)), "{invalid:?}");
    assert!(message(&invalid).contains("`Bad/Name`"), "{invalid}");
    let taken = engine
        .edit_engram(&set_key("n", "name", "other"))
        .await
        .unwrap_err();
    assert!(matches!(taken, EngineError::Conflict(_)), "{taken:?}");
    assert!(read_file(&dir, "agent-skills/n.md").contains("\nname: n\n"));
}

#[tokio::test]
async fn set_frontmatter_name_and_version_are_refused_on_a_plain_engram() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    for key in ["name", "version"] {
        let refused = engine
            .edit_engram(&set_key("alpha", key, "x"))
            .await
            .unwrap_err();
        assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
        assert!(
            message(&refused).contains("type: skill"),
            "{key}: {refused}"
        );
    }
    let typed = engine
        .edit_engram(&set_key("alpha", "type", "skill"))
        .await
        .unwrap_err();
    assert!(message(&typed).contains("cannot set 'type'"), "{typed}");
    assert_eq!(read_file(&dir, "alpha.md"), ALPHA);
}

#[tokio::test]
async fn moving_a_skill_engram_within_a_domain_leaves_its_folder() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    let receipt = engine
        .move_engram(&move_to("n", "ops/n.md", None), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(receipt["to"]["path"], "ops/n.md", "{receipt}");
    assert_eq!(
        listed(&engine, "eng").await,
        ["assets/skills/n/notes.txt", "assets/skills/n/run.sh"]
    );
    assert!(dir.join("ops/n.md").exists());
}

#[tokio::test]
async fn a_move_of_a_skill_into_a_provisioned_folder_is_refused() {
    let (_tmp, engine, dir, _scratch) =
        fixture_with(Some("- skills: skills"), false, |_, _| {}).await;
    skill_with_files(&engine, "N", "n").await;
    let refused = engine
        .move_engram(&move_to("n", "skills/n.md", None), &Scope::Unrestricted)
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    let text = message(&refused);
    assert!(text.contains("`skills/`"), "{text}");
    assert!(text.contains("agent-skills/"), "{text}");
    assert!(dir.join("agent-skills/n.md").exists());
    assert!(!dir.join("skills/n.md").exists());
    // A plain engram may still move there.
    engine
        .move_engram(
            &move_to("alpha", "skills/alpha.md", None),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn deleting_a_skill_engram_deletes_its_asset_folder() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    let receipt = engine.delete_engram(&delete("n")).await.unwrap();
    assert_eq!(
        paths_of(&receipt, "skill_files_deleted"),
        ["assets/skills/n/notes.txt", "assets/skills/n/run.sh"]
    );
    assert_eq!(
        receipt["skill_notice"],
        "deleted the files of skill `n` under assets/skills/n/"
    );
    assert!(listed(&engine, "eng").await.is_empty());
    assert!(!dir.join("assets/skills/n/run.sh").exists());
}

#[tokio::test]
async fn a_delete_keeps_the_folder_while_another_skill_has_the_name() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, false, |_, dir| {
        std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
        for title in ["first", "second"] {
            std::fs::write(
                dir.join(format!("agent-skills/{title}.md")),
                format!("---\ntype: skill\ntitle: {title}\npermalink: {title}\nname: n\ndescription: The n skill.\nversion: 1.0.0\nstatus: stable\n---\n\n# {title}\n\nSteps.\n"),
            )
            .unwrap();
        }
        std::fs::create_dir_all(dir.join("assets/skills/n")).unwrap();
        std::fs::write(dir.join("assets/skills/n/run.sh"), RUN).unwrap();
    })
    .await;
    let receipt = engine.delete_engram(&delete("first")).await.unwrap();
    assert!(receipt.get("skill_files_deleted").is_none(), "{receipt}");
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/n/run.sh"]);
    assert!(dir.join("assets/skills/n/run.sh").exists());
}

#[tokio::test]
async fn deleting_a_plain_engram_touches_no_assets() {
    let (_tmp, engine, _dir, _scratch) = fixture().await;
    for path in ["assets/skills/alpha/a.sh", "assets/alpha.png"] {
        engine
            .attachment_write("eng", path, b"x".to_vec())
            .await
            .unwrap();
    }
    let receipt = engine.delete_engram(&delete("alpha")).await.unwrap();
    assert!(receipt.get("skill_files_deleted").is_none(), "{receipt}");
    assert_eq!(
        listed(&engine, "eng").await,
        ["assets/alpha.png", "assets/skills/alpha/a.sh"]
    );
}

#[tokio::test]
async fn a_cross_domain_move_of_a_skill_carries_its_whole_folder_at_the_same_paths() {
    let (_tmp, engine, dir, _scratch) = fixture_in(None, false, true, |_, _| {}).await;
    skill_with_files(&engine, "N", "n").await;
    let receipt = engine
        .move_engram(
            &move_to("n", "agent-skills/n.md", Some("ops")),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(receipt["cross_domain"], true, "{receipt}");
    // The receipt names each file the move carried, in both domains.
    let carried = receipt["files_carried"].as_array().unwrap();
    assert_eq!(carried.len(), 2, "{receipt}");
    assert!(
        carried.contains(&json!({
            "from": { "domain": "eng", "path": "assets/skills/n/notes.txt" },
            "to": { "domain": "ops", "path": "assets/skills/n/notes.txt" },
            "written": true,
            "removed": true,
        })),
        "{receipt}"
    );
    assert_eq!(
        listed(&engine, "ops").await,
        ["assets/skills/n/notes.txt", "assets/skills/n/run.sh"]
    );
    assert!(listed(&engine, "eng").await.is_empty());
    let ops = dir.parent().unwrap().join("ops");
    assert_eq!(
        std::fs::read(ops.join("assets/skills/n/notes.txt")).unwrap(),
        NOTES
    );
    let stored = read_file(&ops, "agent-skills/n.md");
    assert!(stored.contains("(../assets/skills/n/run.sh)"), "{stored}");
    // No link got a collision suffix. Only the body counts: a date in the
    // frontmatter holds a "-2" of its own from the 20th to the 29th.
    let (_, body) = stored.split_once("\n---\n").unwrap();
    assert!(!body.contains("-2"), "{stored}");
}

#[tokio::test]
async fn a_cross_domain_move_onto_an_existing_skill_folder_is_refused() {
    let (_tmp, engine, dir, _scratch) = fixture_in(None, false, true, |_, _| {}).await;
    skill_with_files(&engine, "N", "n").await;
    engine
        .attachment_write("ops", "assets/skills/n/other.sh", b"x".to_vec())
        .await
        .unwrap();
    let refused = engine
        .move_engram(
            &move_to("n", "agent-skills/n.md", Some("ops")),
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert_eq!(
        message(&refused),
        "domain `ops` already has skill `n` or files under assets/skills/n/"
    );
    assert!(dir.join("agent-skills/n.md").exists());
    assert_eq!(
        listed(&engine, "eng").await,
        ["assets/skills/n/notes.txt", "assets/skills/n/run.sh"]
    );
    assert_eq!(listed(&engine, "ops").await, ["assets/skills/n/other.sh"]);
}

// --- fix round: a folder another skill links into is not taken over -------

/// A skill `x` at `agent-skills/x.md` named `name`, whose body links into
/// `assets/skills/one/` (a room save renamed it and left the files), with
/// `assets/skills/one/run.sh` on disk.
fn stranded_x(dir: &std::path::Path, name: &str) {
    std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
    std::fs::write(
        dir.join("agent-skills/x.md"),
        format!("---\ntype: skill\ntitle: X\npermalink: x\nname: {name}\ndescription: The x skill.\nversion: 1.0.0\nstatus: stable\n---\n\n# X\n\nRun [it](../assets/skills/one/run.sh).\n"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("assets/skills/one")).unwrap();
    std::fs::write(dir.join("assets/skills/one/run.sh"), RUN).unwrap();
}

#[tokio::test]
async fn a_rename_does_not_take_over_a_folder_another_skill_links_into() {
    let (_tmp, engine, dir, _scratch) =
        fixture_with(None, false, |_, dir| stranded_x(dir, "release-c")).await;
    engine.write_engram(&full("Y", "y")).await.unwrap();
    let refused = engine
        .edit_engram(&set_key("y", "name", "one"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert!(message(&refused).contains("agent-skills/x.md"), "{refused}");
    assert!(read_file(&dir, "agent-skills/y.md").contains("\nname: y\n"));
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/one/run.sh"]);
}

#[tokio::test]
async fn a_new_skill_does_not_take_over_a_folder_another_skill_links_into() {
    let (_tmp, engine, dir, _scratch) =
        fixture_with(None, false, |_, dir| stranded_x(dir, "release-c")).await;
    let refused = engine.write_engram(&full("New", "one")).await.unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert!(message(&refused).contains("agent-skills/x.md"), "{refused}");
    assert!(!dir.join("agent-skills/new.md").exists());
}

/// A skill named `one` came in beside `x` (whose name is not even a valid
/// skill name) through a merge. Deleting `one` keeps the files `x` links.
#[tokio::test]
async fn deleting_a_skill_keeps_a_folder_another_skill_links_into() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, false, |_, dir| {
        stranded_x(dir, "Bad Name");
        std::fs::write(
            dir.join("agent-skills/one.md"),
            "---\ntype: skill\ntitle: One\npermalink: one\nname: one\ndescription: The one skill.\nversion: 1.0.0\nstatus: stable\n---\n\n# One\n\nSteps.\n",
        )
        .unwrap();
    })
    .await;
    let receipt = engine.delete_engram(&delete("one")).await.unwrap();
    assert!(receipt.get("skill_files_deleted").is_none(), "{receipt}");
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/one/run.sh"]);
    assert!(dir.join("assets/skills/one/run.sh").exists());
}

/// A rename back onto the skill's own stranded folder brings its new files
/// along; one that would take the joined folder past the limits is refused.
#[tokio::test]
async fn a_rename_back_over_the_skill_limits_is_refused() {
    let (_tmp, engine, dir, _scratch) =
        fixture_with(None, false, |_, dir| stranded_x(dir, "release-c")).await;
    for (path, size) in [
        ("assets/skills/one/big.txt", 9 * 1024 * 1024),
        ("assets/skills/release-c/more.txt", 8 * 1024 * 1024),
    ] {
        engine
            .attachment_write("eng", path, vec![0u8; size])
            .await
            .unwrap();
    }
    let refused = engine
        .edit_engram(&set_key("x", "name", "one"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    assert!(
        message(&refused).contains("skill `one` would hold"),
        "{refused}"
    );
    assert!(read_file(&dir, "agent-skills/x.md").contains("\nname: release-c\n"));
    assert!(dir.join("assets/skills/release-c/more.txt").exists());
}

/// A write that lands live in an open room renames the skill there, but the
/// stored text still has the old name, so the files stay and the receipt
/// says how to move them once the room saved.
#[tokio::test]
async fn a_write_that_lands_live_leaves_the_files_and_says_how_to_move_them() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    let sessions = CollabSessions::new(engine.clone());
    engine.set_collab_sessions(&sessions);
    let mut joined = sessions.join("eng", "agent-skills/n", None).await.unwrap();
    let _doc = sync_client(&joined).await;

    let receipt = engine
        .write_engram(&WriteParams {
            overwrite: true,
            content: Some("## Steps\n\nRun [the script](../assets/skills/n/run.sh).".to_string()),
            ..full("N", "m")
        })
        .await
        .unwrap();
    assert_eq!(receipt["landed"], "live", "{receipt}");
    assert!(receipt.get("skill_files_moved").is_none(), "{receipt}");
    assert_eq!(
        receipt["skill_notice"],
        "the files of this skill stay under assets/skills/n/; to move them, set name back to `n` with edit_engram set_frontmatter, then set the new name the same way"
    );
    assert_eq!(
        listed(&engine, "eng").await,
        ["assets/skills/n/notes.txt", "assets/skills/n/run.sh"]
    );

    // The room saves the new name; the notice's two steps then move them.
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    // The write's compose is announced to the room first.
    let mut saved = next_control(&mut joined.rx).await;
    while matches!(saved, Control::Merged) {
        saved = next_control(&mut joined.rx).await;
    }
    assert!(matches!(saved, Control::Saved { .. }), "{saved:?}");
    assert!(read_file(&dir, "agent-skills/n.md").contains("\nname: m\n"));
    engine
        .edit_engram(&set_key("n", "name", "n"))
        .await
        .unwrap();
    engine
        .edit_engram(&set_key("n", "name", "m"))
        .await
        .unwrap();
    assert_eq!(
        listed(&engine, "eng").await,
        ["assets/skills/m/notes.txt", "assets/skills/m/run.sh"]
    );
}

/// A cross-domain move into a domain that takes no writes is refused for
/// that, ahead of the provisioned-folder refusal.
#[tokio::test]
async fn a_cross_domain_move_into_a_read_only_domain_names_that_first() {
    let (_tmp, engine, dir, _scratch) = fixture_in(None, false, true, |_, _| {}).await;
    skill_with_files(&engine, "N", "n").await;
    let ops = dir.parent().unwrap().join("ops");
    std::fs::write(
        ops.join("MANIFEST.md"),
        manifest("ops", Some("- skills: skills"))
            .replace("status: current", "status: current\nread_only: on"),
    )
    .unwrap();
    let refused = engine
        .move_engram(
            &move_to("n", "skills/n.md", Some("ops")),
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(refused, EngineError::DomainReadOnly(_)),
        "{refused:?}"
    );
}

// --- the skill watch: writers with no announce of their own ---------------

/// Wait up to five seconds for `sink` to have been told `n` times about the
/// skill list.
async fn told(sink: &crate::support::Recording, n: usize) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while sink.resources() < n {
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

/// A room's save of a skill engram announces nothing itself (it runs on a
/// debounce while somebody types), and with no daemon watcher nothing walks
/// the file it wrote; the skill watch hears its committed change and tells
/// the subscriber.
#[tokio::test]
async fn a_room_save_of_a_skill_is_announced_with_no_watcher() {
    let (_tmp, engine, dir, _scratch) = served_fixture(false).await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    Engine::watch_skill_changes(&engine);
    let sink = Arc::new(crate::support::Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let typed = read_file(&dir, "agent-skills/one.md").replace("Do it.", "Do it twice.");

    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions.join("eng", "one", None).await.unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &typed).await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let saved = next_control(&mut joined.rx).await;
    assert!(matches!(saved, Control::Saved { .. }), "{saved:?}");
    assert_eq!(read_file(&dir, "agent-skills/one.md"), typed);
    assert!(told(&sink, 1).await, "the room's save is announced");
}

/// A room's save into its author's draft moves her own skill list (she is
/// served her draft), and she is told; decided by test (Task 8 sweep).
#[tokio::test]
async fn a_room_save_into_a_draft_tells_its_author() {
    let (tmp, engine, _dir, _scratch) = served_fixture(true).await;
    // She goes by her own decision, so she holds the machine's.
    crate::support::accounts_deciding(
        &engine,
        &tmp.path().join("web-auth.db"),
        &["ada"],
        &[("eng", crystalline_core::config::Provision::all())],
    )
    .await;
    let ada = Scope::User {
        account: "ada".into(),
        admin: false,
    };
    engine
        .write_engram_as(&full("One", "one"), None, &ada)
        .await
        .unwrap();
    Engine::watch_skill_changes(&engine);
    let sink = Arc::new(crate::support::Recording::default());
    let _g = engine.register_list_sink(sink.clone(), ada.clone()).await;
    let served = |engine: Arc<Engine>, ada: Scope| async move {
        let skill = engine
            .served_skill(&ada, "domain/eng", "one")
            .await
            .unwrap()
            .expect("her draft skill is served to her");
        String::from_utf8(skill.files[0].bytes.clone()).unwrap()
    };
    assert!(
        !served(engine.clone(), ada.clone())
            .await
            .contains("Do it twice.")
    );

    let sessions = CollabSessions::new(engine.clone());
    engine.set_collab_sessions(&sessions);
    let mut joined = sessions
        .join("eng", "agent-skills/one", Some("ada"))
        .await
        .unwrap();
    let doc = sync_client(&joined).await;
    let text = doc.get_or_insert_text("content");
    let typed = text
        .get_string(&doc.transact())
        .replace("Do it.", "Do it twice.");
    replace_all(&joined, &doc, &typed).await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let saved = next_control(&mut joined.rx).await;
    assert!(matches!(saved, Control::Saved { .. }), "{saved:?}");
    assert!(
        served(engine.clone(), ada.clone())
            .await
            .contains("Do it twice.")
    );
    assert!(told(&sink, 1).await, "the draft room's save is announced");
}

/// A file written into a skill's folder by a bulk path (an archive import,
/// a transfer or a carried move write through the engine's own file write,
/// which announces nothing) is heard by the skill watch.
#[tokio::test]
async fn a_skill_file_a_bulk_path_writes_is_announced() {
    let (_tmp, engine, _dir, _scratch) = served_fixture(false).await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    Engine::watch_skill_changes(&engine);
    let sink = Arc::new(crate::support::Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    engine
        .attachment_write("eng", "assets/skills/one/run.sh", b"echo hi\n".to_vec())
        .await
        .unwrap();
    assert!(told(&sink, 1).await, "the bulk write is announced");
    engine
        .attachment_write("eng", "assets/pic.png", b"\x89PNG".to_vec())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(sink.resources(), 1, "a file outside a skill moves nothing");
}

/// A split of a skill engram rewrites the skill's text through the edit's
/// common path and writes the split-off part as a plain engram, and the
/// skill watch tells the subscriber that the skill moved.
#[tokio::test]
async fn a_split_of_a_skill_engram_is_announced() {
    let (_tmp, engine, dir, _scratch) = served_fixture(false).await;
    let mut params = full("One", "one");
    params.content = Some(
        "## Steps\n\n- Do it.\n- Check it.\n- Ship it.\n\n## Background\n\n- Why it is done.\n- Who asked.\n- When.".to_string(),
    );
    engine.write_engram(&params).await.unwrap();
    Engine::watch_skill_changes(&engine);
    let sink = Arc::new(crate::support::Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let split = engine
        .split_engram(&crystalline_service::params::SplitParams {
            domain: "eng".to_string(),
            identifier: "one".to_string(),
            title: "One background".to_string(),
            folder: None,
            observations: Vec::new(),
            sections: vec!["Background".to_string()],
            expected_checksum: None,
        })
        .await;
    assert!(split.is_ok(), "{split:?}");
    assert!(told(&sink, 1).await, "the split is announced");
    let skill = engine
        .served_skill(&Scope::Unrestricted, "domain/eng", "one")
        .await
        .unwrap()
        .expect("still served");
    let md = String::from_utf8(skill.files[0].bytes.clone()).unwrap();
    assert!(!md.contains("Why it is done."), "{md}");
    // The split-off part is a plain engram: no skill name, never served.
    let part = read_file(&dir, "one-background.md");
    assert!(part.contains("type: engram"), "{part}");
    assert!(!part.contains("\nname:"), "{part}");
    let served = engine.served_skills(&Scope::Unrestricted).await.unwrap();
    assert_eq!(
        served
            .iter()
            .filter(|s| s.prefix == "domain/eng")
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["one"]
    );
}

/// A skill's `SKILL.md` carries the address of every engram it links, so a
/// move of a linked engram moves the skill's digest. The move announces on
/// the change bus as a moved engram, and the skill watch reads every move
/// again, so the subscriber is told and its list carries the new digest.
#[tokio::test]
async fn a_move_of_a_linked_engram_is_announced_with_the_new_digest() {
    let (_tmp, engine, _dir, _scratch) = served_fixture(false).await;
    let mut params = full("One", "one");
    params.content = Some("## Steps\n\nRead [alpha](../alpha.md) first.".to_string());
    engine.write_engram(&params).await.unwrap();
    let digest = |engine: Arc<Engine>| async move {
        let skill = engine
            .served_skill(&Scope::Unrestricted, "domain/eng", "one")
            .await
            .unwrap()
            .expect("served");
        String::from_utf8(skill.files[0].bytes.clone()).unwrap()
    };
    let before = digest(engine.clone()).await;
    assert!(before.contains("crystalline://eng/alpha"), "{before}");
    Engine::watch_skill_changes(&engine);
    let sink = Arc::new(crate::support::Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let mut moved = move_to("alpha", "lore/alpha.md", None);
    moved.permalink = Some("lore/alpha".to_string());
    engine
        .move_engram(&moved, &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(told(&sink, 1).await, "the move is announced");
    assert_ne!(digest(engine.clone()).await, before);
}

/// A skill's `SKILL.md` shows a link that does not resolve as written, so a
/// new engram that the link now names moves the skill. The skill watch
/// reads an engram written in a domain with skill engrams again, and the
/// subscriber is told. An unrelated write first, so the watch has looked at
/// the domain already: it moves no list and tells nothing.
#[tokio::test]
async fn a_new_engram_a_skill_links_is_announced() {
    let (_tmp, engine, _dir, _scratch) = served_fixture(false).await;
    let mut params = full("One", "one");
    params.content = Some("## Steps\n\nRead [[Future Notes]] first.".to_string());
    engine.write_engram(&params).await.unwrap();
    Engine::watch_skill_changes(&engine);
    let sink = Arc::new(crate::support::Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let plain = |title: &str| WriteParams {
        engram_type: None,
        folder: None,
        metadata: None,
        content: Some("Some notes.".to_string()),
        ..skill(title, json!({}))
    };
    engine.write_engram(&plain("Unrelated")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(sink.resources(), 0, "an unrelated engram moves nothing");
    engine.write_engram(&plain("Future Notes")).await.unwrap();
    assert!(told(&sink, 1).await, "the link resolves now");
}

/// A room's save that turns a skill engram into a plain engram announces
/// nothing itself; it is the first change the skill watch sees in the
/// domain, and the watch reads it again (it may have been a skill), so the
/// subscriber is told the skill left. No evolve verb retypes an engram, so
/// the room save is the writer that shows it.
#[tokio::test]
async fn a_first_change_that_retypes_a_skill_is_announced() {
    let (_tmp, engine, dir, _scratch) = served_fixture(false).await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    Engine::watch_skill_changes(&engine);
    let sink = Arc::new(crate::support::Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let typed = read_file(&dir, "agent-skills/one.md").replace("type: skill", "type: engram");
    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions.join("eng", "one", None).await.unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &typed).await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let saved = next_control(&mut joined.rx).await;
    assert!(matches!(saved, Control::Saved { .. }), "{saved:?}");
    assert!(told(&sink, 1).await, "the retype is announced");
    assert!(
        engine
            .served_skill(&Scope::Unrestricted, "domain/eng", "one")
            .await
            .unwrap()
            .is_none()
    );
}

/// A section split off a skill engram is a plain engram. A link it carries
/// into the skill's folder is not one a skill engram holds, so it does not
/// keep the skill from being renamed, and the rename, which moves the
/// folder, leaves that link pointing at the old name. The capture skill
/// says so.
#[tokio::test]
async fn a_rename_leaves_a_split_off_link_into_the_folder_behind() {
    let (_tmp, engine, dir, _scratch) = served_fixture(false).await;
    let mut params = full("One", "one");
    params.content = Some(
        "## Steps\n\n- Do it.\n- Check it.\n- Ship it.\n\n## Script\n\n- Run [run.sh](../assets/skills/one/run.sh).\n- Twice.\n- Then stop."
            .to_string(),
    );
    engine.write_engram(&params).await.unwrap();
    engine
        .attachment_write("eng", "assets/skills/one/run.sh", b"echo hi\n".to_vec())
        .await
        .unwrap();
    engine
        .split_engram(&crystalline_service::params::SplitParams {
            domain: "eng".to_string(),
            identifier: "one".to_string(),
            title: "One script".to_string(),
            folder: None,
            observations: Vec::new(),
            sections: vec!["Script".to_string()],
            expected_checksum: None,
        })
        .await
        .unwrap();
    let renamed = engine.edit_engram(&set_key("one", "name", "two")).await;
    assert!(renamed.is_ok(), "{renamed:?}");
    let part = read_file(&dir, "one-script.md");
    assert!(part.contains("assets/skills/one/run.sh"), "{part}");
    assert!(dir.join("assets/skills/two/run.sh").exists());
    assert!(!dir.join("assets/skills/one/run.sh").exists());
}

// --- restore and import meet the skill rules ------------------------------

/// The text of a skill engram at `agent-skills/<name>.md` with these
/// frontmatter lines between `type` and `status`.
fn skill_text(title: &str, keys: &str) -> String {
    format!(
        "---\ntype: skill\ntitle: {title}\npermalink: {title}\n{keys}status: stable\n---\n\n# {title}\n\nSteps.\n"
    )
}

/// A restore that recreates a skill engram meets the create rules: a name,
/// a description, a free name and a sound version. What lands is the text
/// as sent: no version is filled in, since a room goes on with its own text.
#[tokio::test]
async fn a_restore_that_recreates_a_skill_meets_the_create_rules() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    let restore = |path: &'static str, text: String| {
        let engine = engine.clone();
        async move {
            engine
                .restore_engram("eng", path, &text, &Scope::Unrestricted)
                .await
        }
    };

    let refused = restore("agent-skills/two.md", skill_text("two", "name: two\n"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    let text = message(&refused);
    assert!(text.contains("`description`"), "{text}");
    assert!(text.contains("keys to the frontmatter"), "{text}");
    assert!(!dir.join("agent-skills/two.md").exists());

    let refused = restore(
        "agent-skills/two.md",
        skill_text("two", "name: one\ndescription: Two.\nversion: 1.0.0\n"),
    )
    .await
    .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert!(
        message(&refused).contains("agent-skills/one.md"),
        "{refused}"
    );

    let refused = restore(
        "agent-skills/two.md",
        skill_text("two", "name: two\ndescription: Two.\nversion: 1.0\n"),
    )
    .await
    .unwrap_err();
    assert!(message(&refused).contains("MAJOR.MINOR.PATCH"), "{refused}");
    assert!(!dir.join("agent-skills/two.md").exists());

    // No version: it lands as sent, and the receipt says why it is not served.
    let sent = skill_text("two", "name: two\ndescription: Two.\n");
    let receipt = restore("agent-skills/two.md", sent.clone()).await.unwrap();
    assert_eq!(read_file(&dir, "agent-skills/two.md"), sent);
    let findings = receipt["skill_findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| f["code"] == "K001"), "{receipt}");
}

/// A restore over a skill engram that stands at the path is an edit of it:
/// an older text without a description lands, with the finding noted.
#[tokio::test]
async fn a_restore_over_an_existing_skill_is_an_edit() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    let older = skill_text("one", "name: one\nversion: 0.9.0\n");
    let receipt = engine
        .restore_engram("eng", "agent-skills/one.md", &older, &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(read_file(&dir, "agent-skills/one.md"), older);
    let findings = receipt["skill_findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| f["code"] == "K001"), "{receipt}");
}

/// An import lands a skill engram whose name the domain already uses, and
/// notes the clash in verify's K006 words; so does a second engram of one
/// batch that takes a name an earlier one took.
#[tokio::test]
async fn an_import_notes_a_skill_name_clash_the_way_verify_does() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    let files = vec![
        (
            "agent-skills/two.md".to_string(),
            skill_text("two", "name: one\ndescription: Two.\nversion: 1.0.0\n"),
        ),
        (
            "agent-skills/three.md".to_string(),
            skill_text(
                "three",
                "name: fresh\ndescription: Three.\nversion: 1.0.0\n",
            ),
        ),
        (
            "agent-skills/four.md".to_string(),
            skill_text("four", "name: fresh\ndescription: Four.\nversion: 1.0.0\n"),
        ),
    ];
    for dry_run in [true, false] {
        let outcome = engine
            .import_domain_files("eng", &files, false, dry_run)
            .await
            .unwrap();
        let rows = outcome["files"].as_array().unwrap();
        let clash = |i: usize| {
            rows[i]["skill_clash"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        assert!(clash(0).contains("skill name `one`"), "{outcome}");
        assert!(clash(0).contains("`agent-skills/one.md`"), "{outcome}");
        assert!(rows[1].get("skill_clash").is_none(), "{outcome}");
        assert!(clash(2).contains("`agent-skills/three.md`"), "{outcome}");
        assert_eq!(rows[0]["action"], "create", "{outcome}");
    }
    assert!(dir.join("agent-skills/two.md").exists());
}

/// Somebody working inside another person's draft is refused a taken name
/// without the path of the owner's other draft.
#[tokio::test]
async fn a_joined_refusal_names_the_skill_and_no_draft_path() {
    let (_tmp, engine, _dir, _scratch) = fixture_with(None, true, |_, _| {}).await;
    for (title, name) in [("Secret plan", "one"), ("Two", "two")] {
        engine
            .write_engram_as(&full(title, name), None, &alice())
            .await
            .unwrap();
    }
    let join = crystalline_service::Join {
        account: "bob".to_string(),
        holder: crystalline_service::Holder::Process(1),
        domain: "eng".to_string(),
        path: "agent-skills/two.md".to_string(),
        owner: "alice".to_string(),
        expires_at: None,
    };
    let refused = engine
        .edit_engram_joined(
            &set_key("agent-skills/two", "name", "one"),
            None,
            &bob(),
            Some(&join),
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    let text = message(&refused);
    assert!(text.contains("skill name `one`"), "{text}");
    assert!(!text.contains("secret-plan"), "{text}");
    assert!(!text.contains("agent-skills/"), "{text}");
}

/// Renaming a skill moves its whole folder, which would break the links
/// another skill engram has into it; the rename is refused while one does,
/// naming that engram, and nothing moves.
#[tokio::test]
async fn a_rename_is_refused_while_another_skill_links_into_its_folder() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, false, |_, dir| {
        stranded_x(dir, "release-c");
        std::fs::write(
            dir.join("agent-skills/one.md"),
            "---\ntype: skill\ntitle: One\npermalink: one\nname: one\ndescription: The one skill.\nversion: 1.0.0\nstatus: stable\n---\n\n# One\n\nSteps.\n",
        )
        .unwrap();
    })
    .await;
    let refused = engine
        .edit_engram(&set_key("one", "name", "two"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    let text = message(&refused);
    assert!(text.contains("agent-skills/x.md"), "{text}");
    assert!(text.contains("skill `one` cannot be renamed"), "{text}");
    assert!(read_file(&dir, "agent-skills/one.md").contains("\nname: one\n"));
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/one/run.sh"]);
}

// --- the domain's skill name lock -----------------------------------------

/// Two creates of one skill name at once: the first is held after its check
/// and before its write, and the second waits for the domain's skill name
/// lock instead of finding the name free. One lands, the other is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_creates_of_one_skill_name_at_once_land_one() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    let (entered, release) = engine.hold_next_skill_check_until();
    let first = tokio::spawn({
        let engine = engine.clone();
        async move { engine.write_engram(&full("First", "shared")).await }
    });
    entered.notified().await;
    let second = tokio::spawn({
        let engine = engine.clone();
        async move { engine.write_engram(&full("Second", "shared")).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second create waits for the lock"
    );
    release.notify_one();
    let first = first.await.unwrap();
    let second = second.await.unwrap();
    assert!(first.is_ok(), "{first:?}");
    let refused = second.unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert!(
        message(&refused).contains("agent-skills/first.md"),
        "{refused}"
    );
    assert!(!dir.join("agent-skills/second.md").exists());
}

/// Two uploads into a skill at its 511th and 512th place at once: the first
/// is held after its limit check, and the second waits for the lock and
/// then counts the first's file, so it is the 513th and is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_uploads_at_once_cannot_both_pass_the_skill_limit() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    upload_many(&engine, "full", 511, &Scope::Unrestricted).await;
    let (entered, release) = engine.hold_next_skill_check_until();
    let first = tokio::spawn({
        let engine = engine.clone();
        async move {
            engine
                .upload_attachment(
                    &upload("assets/skills/full/a.txt", "x", false),
                    &Scope::Unrestricted,
                    None,
                )
                .await
        }
    });
    entered.notified().await;
    let second = tokio::spawn({
        let engine = engine.clone();
        async move {
            engine
                .upload_attachment(
                    &upload("assets/skills/full/b.txt", "x", false),
                    &Scope::Unrestricted,
                    None,
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second upload waits for the lock"
    );
    release.notify_one();
    assert!(first.await.unwrap().is_ok());
    let refused = second.await.unwrap().unwrap_err();
    assert!(message(&refused).contains("512 files"), "{refused}");
    assert!(!dir.join("assets/skills/full/b.txt").exists());
}

/// The upload limit counts what the index holds, as serving and verify's
/// K005 do: a hidden file, a disallowed extension and a reserved name put
/// into the folder on disk count in none of them, so the 512th indexed
/// file still lands.
#[tokio::test]
async fn the_upload_limit_counts_only_the_files_the_index_holds() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, false, |_, dir| {
        let folder = dir.join("assets/skills/many");
        std::fs::create_dir_all(&folder).unwrap();
        for i in 0..511 {
            std::fs::write(folder.join(format!("f{i}.txt")), "x").unwrap();
        }
        for extra in [".hidden.txt", "tool.exe", "SKILL.md"] {
            std::fs::write(folder.join(extra), "x").unwrap();
        }
    })
    .await;
    assert_eq!(
        listed(&engine, "eng")
            .await
            .iter()
            .filter(|p| p.starts_with("assets/skills/many/"))
            .count(),
        511
    );
    engine
        .upload_attachment(
            &upload("assets/skills/many/last.txt", "x", false),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap();
    let refused = engine
        .upload_attachment(
            &upload("assets/skills/many/over.txt", "x", false),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap_err();
    assert!(message(&refused).contains("512 files"), "{refused}");
    assert!(dir.join("assets/skills/many/.hidden.txt").exists());
}

/// The hint finds the skill by its name, the author's own draft included:
/// in review mode alice's draft skill names its version on her upload, and
/// bob, who does not see her draft, gets no hint.
#[tokio::test]
async fn an_upload_hint_finds_the_authors_draft_skill_by_name() {
    let (_tmp, engine, _dir, _scratch) = fixture_with(None, true, |_, _| {}).await;
    engine
        .write_engram_as(&full("Release checks", "release-checks"), None, &alice())
        .await
        .unwrap();
    let file = upload("assets/skills/release-checks/run.sh", "echo hi\n", false);
    let mine = engine
        .upload_attachment(&file, &alice(), None)
        .await
        .unwrap();
    let hint = mine["skill_hint"].as_str().unwrap_or_default();
    assert!(
        hint.contains("`release-checks`") && hint.contains("1.0.0"),
        "{mine}"
    );
    let his = engine.upload_attachment(&file, &bob(), None).await.unwrap();
    assert!(his.get("skill_hint").is_none(), "{his}");
}

/// A delete of a skill engram whose files cannot be deleted (their folder
/// is read-only) lands, and the receipt names each file left behind with
/// why. The files stay.
#[cfg(unix)]
#[tokio::test]
async fn a_cascade_that_cannot_delete_the_files_names_them_as_left() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    let folder = dir.join("assets/skills/n");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(folder.join("probe.txt"), "x").is_ok() {
        // Running as a user the mode does not stop: nothing to show.
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let receipt = engine.delete_engram(&delete("n")).await;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    let receipt = receipt.unwrap();
    assert!(!dir.join("agent-skills/n.md").exists());
    assert_eq!(
        paths_of(&receipt, "skill_files_left"),
        ["assets/skills/n/notes.txt", "assets/skills/n/run.sh"],
        "{receipt}"
    );
    assert!(
        receipt["skill_files_left"]
            .as_array()
            .unwrap()
            .iter()
            .all(|left| !left["error"].as_str().unwrap_or_default().is_empty()),
        "{receipt}"
    );
    assert!(receipt.get("skill_files_deleted").is_none(), "{receipt}");
    assert!(folder.join("run.sh").exists());
}

// --- the room save path calls the skill rules ------------------------------

/// Join a room on `identifier` (as `author`'s draft when given), replace its
/// text with what `edit` makes of it, flush and save, and return the control
/// the save sent.
async fn room_save(
    engine: &Arc<Engine>,
    identifier: &str,
    author: Option<&str>,
    edit: impl FnOnce(String) -> String,
) -> Control {
    let sessions = CollabSessions::new(engine.clone());
    engine.set_collab_sessions(&sessions);
    let mut joined = sessions.join("eng", identifier, author).await.unwrap();
    let doc = sync_client(&joined).await;
    let text = doc.get_or_insert_text("content");
    let typed = edit(text.get_string(&doc.transact()));
    replace_all(&joined, &doc, &typed).await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    next_control(&mut joined.rx).await
}

/// A room's save goes through the skill rules: a plain engram in a folder
/// the MANIFEST provisions, turned into a skill engram in a room, is not
/// saved, and the room is told why. Typing is otherwise never refused.
#[tokio::test]
async fn a_room_save_that_makes_a_skill_in_a_provisioned_folder_is_refused() {
    let (_tmp, engine, dir, _scratch) =
        fixture_with(Some("- skills: skills"), false, |_, _| {}).await;
    engine
        .write_engram(&WriteParams {
            folder: Some("skills".to_string()),
            engram_type: Some("engram".to_string()),
            ..full("Plain", "plain")
        })
        .await
        .unwrap();
    let before = read_file(&dir, "skills/plain.md");
    let control = room_save(&engine, "plain", None, |text| {
        text.replace("type: engram", "type: skill")
    })
    .await;
    let Control::SaveFailed { detail } = &control else {
        panic!("the save is refused: {control:?}");
    };
    assert!(
        detail.contains("`skills/`") && detail.contains("agent-skills/"),
        "{detail}"
    );
    assert_eq!(read_file(&dir, "skills/plain.md"), before);
}

/// The same refusal for a room on the author's own draft (review mode, the
/// overlay): the draft is not saved and the base never changes.
#[tokio::test]
async fn a_draft_room_save_that_makes_a_skill_in_a_provisioned_folder_is_refused() {
    let (_tmp, engine, dir, _scratch) =
        fixture_with(Some("- skills: skills"), true, |_, _| {}).await;
    let ada = Scope::User {
        account: "ada".into(),
        admin: false,
    };
    engine
        .write_engram_as(
            &WriteParams {
                folder: Some("skills".to_string()),
                engram_type: Some("engram".to_string()),
                ..full("Plain", "plain")
            },
            None,
            &ada,
        )
        .await
        .unwrap();
    let draft = draft_text(&engine, &ada).await;
    let control = room_save(&engine, "skills/plain", Some("ada"), |text| {
        text.replace("type: engram", "type: skill")
    })
    .await;
    let Control::SaveFailed { detail } = &control else {
        panic!("the draft save is refused: {control:?}");
    };
    assert!(detail.contains("`skills/`"), "{detail}");
    assert_eq!(
        draft_text(&engine, &ada).await,
        draft,
        "the draft keeps its text"
    );
    assert!(!dir.join("skills/plain.md").exists());
}

/// What `scope` reads of `skills/plain` in `eng`: its draft when it has one.
async fn draft_text(engine: &Engine, scope: &Scope) -> String {
    let read = engine
        .read_engram(
            &ReadParams {
                identifier: "skills/plain".to_string(),
                domain: Some("eng".to_string()),
                ..ReadParams::default()
            },
            scope,
        )
        .await
        .unwrap();
    read.to_string()
}

// --- fix round ---------------------------------------------------------------

/// An import takes the domain's skill name lock, as a create does: a create
/// of `shared` held after its check makes the import wait, and the import
/// then finds the name taken and notes the clash. Without the lock both
/// would land with no note.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_and_a_create_of_one_name_at_once_note_the_clash() {
    let (_tmp, engine, _dir, _scratch) = fixture().await;
    let (entered, release) = engine.hold_next_skill_check_until();
    let create = tokio::spawn({
        let engine = engine.clone();
        async move { engine.write_engram(&full("First", "shared")).await }
    });
    entered.notified().await;
    let import = tokio::spawn({
        let engine = engine.clone();
        async move {
            let files = vec![(
                "agent-skills/imported.md".to_string(),
                skill_text(
                    "imported",
                    "name: shared\ndescription: Imported.\nversion: 1.0.0\n",
                ),
            )];
            engine
                .import_domain_files("eng", &files, false, false)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!import.is_finished(), "the import waits for the lock");
    release.notify_one();
    create.await.unwrap().unwrap();
    let outcome = import.await.unwrap().unwrap();
    let clash = outcome["files"][0]["skill_clash"]
        .as_str()
        .unwrap_or_default();
    assert!(clash.contains("shared"), "{outcome}");
}

/// A restore over a skill engram that stands at the path is an edit with no
/// folder move: a text whose name is not a valid skill name lands as sent,
/// the files stay in the folder of the name the engram had, and the
/// receipt notes K002.
#[tokio::test]
async fn a_restore_with_an_invalid_name_lands_and_keeps_the_files() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    let older = skill_text("n", "name: Not_Valid\ndescription: N.\nversion: 1.0.0\n");
    let receipt = engine
        .restore_engram("eng", "agent-skills/n.md", &older, &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(read_file(&dir, "agent-skills/n.md"), older);
    let findings = receipt["skill_findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| f["code"] == "K002"), "{receipt}");
    assert!(dir.join("assets/skills/n/run.sh").exists());
}

// --- final fix wave: names in any letter case, the delete cascade lock ------

/// A create of a skill engram whose name is not a valid skill name is
/// refused with the message a rename and `set_frontmatter` give.
#[tokio::test]
async fn a_new_skill_with_an_invalid_name_is_refused() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    let refused = engine
        .write_engram(&full("Upper", "Foo"))
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Invalid(_)), "{refused:?}");
    assert_eq!(
        message(&refused),
        "skill name `Foo` is not valid: use lowercase letters, digits and single hyphens, at most 64 characters"
    );
    assert!(!dir.join("agent-skills/upper.md").exists());
}

/// A domain with skill `foo` (whose body links its `run.sh`) at
/// `agent-skills/foo.md` and a skill engram named `Foo` at
/// `agent-skills/upper.md`, both written by sync, with
/// `assets/skills/foo/run.sh` on disk. `ops` is a second domain.
async fn foo_and_upper_foo() -> (
    tempfile::TempDir,
    Arc<Engine>,
    std::path::PathBuf,
    crate::support::ScratchStateDir,
) {
    fixture_in(None, false, true, |_, dir| {
        std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
        std::fs::write(
            dir.join("agent-skills/foo.md"),
            skill_text("foo", "name: foo\ndescription: Foo.\nversion: 1.0.0\n")
                .replace("Steps.", "Run [it](../assets/skills/foo/run.sh)."),
        )
        .unwrap();
        std::fs::write(
            dir.join("agent-skills/upper.md"),
            skill_text("upper", "name: Foo\ndescription: Upper.\nversion: 1.0.0\n"),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("assets/skills/foo")).unwrap();
        std::fs::write(dir.join("assets/skills/foo/run.sh"), RUN).unwrap();
    })
    .await
}

#[tokio::test]
async fn deleting_a_skill_named_foo_in_another_case_leaves_the_files_of_foo() {
    let (_tmp, engine, dir, _scratch) = foo_and_upper_foo().await;
    let receipt = engine.delete_engram(&delete("upper")).await.unwrap();
    assert!(receipt.get("skill_files_deleted").is_none(), "{receipt}");
    assert!(receipt.get("skill_notice").is_none(), "{receipt}");
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/foo/run.sh"]);
    assert!(dir.join("assets/skills/foo/run.sh").exists());
}

#[tokio::test]
async fn renaming_a_skill_named_foo_in_another_case_leaves_the_files_of_foo() {
    let (_tmp, engine, dir, _scratch) = foo_and_upper_foo().await;
    let receipt = engine
        .edit_engram(&set_key("upper", "name", "bar"))
        .await
        .unwrap();
    assert!(receipt.get("skill_files_moved").is_none(), "{receipt}");
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/foo/run.sh"]);
    assert!(dir.join("assets/skills/foo/run.sh").exists());
    assert!(!dir.join("assets/skills/bar").exists());
}

#[tokio::test]
async fn a_cross_domain_move_of_a_skill_named_foo_in_another_case_carries_nothing_of_foo() {
    let (_tmp, engine, dir, _scratch) = foo_and_upper_foo().await;
    let receipt = engine
        .move_engram(
            &move_to("upper", "agent-skills/upper.md", Some("ops")),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(receipt["cross_domain"], true, "{receipt}");
    assert!(receipt.get("files_carried").is_none(), "{receipt}");
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/foo/run.sh"]);
    assert!(listed(&engine, "ops").await.is_empty());
    assert!(dir.join("assets/skills/foo/run.sh").exists());
}

/// Two skill engrams named `n` (from a merge) and an unlinked file in
/// their folder: a cross-domain move of one carries no file, since the
/// folder is still the other's, and the receipt says so.
#[tokio::test]
async fn a_cross_domain_move_leaves_the_folder_while_another_skill_has_the_name() {
    let (_tmp, engine, dir, _scratch) = fixture_in(None, false, true, |_, dir| {
        std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
        for title in ["first", "second"] {
            std::fs::write(
                dir.join(format!("agent-skills/{title}.md")),
                skill_text(
                    title,
                    "name: n\ndescription: The n skill.\nversion: 1.0.0\n",
                ),
            )
            .unwrap();
        }
        std::fs::create_dir_all(dir.join("assets/skills/n")).unwrap();
        std::fs::write(dir.join("assets/skills/n/run.sh"), RUN).unwrap();
    })
    .await;
    let receipt = engine
        .move_engram(
            &move_to("first", "agent-skills/first.md", Some("ops")),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(receipt.get("files_carried").is_none(), "{receipt}");
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/n/run.sh"]);
    assert!(listed(&engine, "ops").await.is_empty());
    assert!(dir.join("assets/skills/n/run.sh").exists());
    let warnings = receipt["attachment_warnings"].to_string();
    assert!(
        warnings.contains("agent-skills/second.md") && warnings.contains("assets/skills/n/"),
        "{receipt}"
    );
}

/// An edit that turns a skill engram into another type leaves its folder
/// where it is and says so.
#[tokio::test]
async fn a_retype_away_from_skill_says_the_files_stay() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    let receipt = engine
        .edit_engram(&find_replace("n", "type: skill", "type: engram"))
        .await
        .unwrap();
    assert_eq!(
        receipt["skill_notice"],
        "this engram is no skill any more: the files under assets/skills/n/ stay where they are and no longer belong to it"
    );
    assert!(dir.join("assets/skills/n/run.sh").exists());
}

/// The delete cascade checks who owns the folder and deletes under the
/// domain's skill name lock: a new skill of the name created inside that
/// window waits, so the file it uploads is never deleted with the old ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_skill_created_during_a_delete_cascade_keeps_its_file() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    let (entered, release) = engine.hold_next_skill_check_until();
    let deleted = tokio::spawn({
        let engine = engine.clone();
        async move { engine.delete_engram(&delete("n")).await }
    });
    entered.notified().await;
    let created = tokio::spawn({
        let engine = engine.clone();
        async move {
            engine.write_engram(&full("Again", "n")).await?;
            engine
                .attachment_write("eng", "assets/skills/n/new.sh", b"new\n".to_vec())
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    release.notify_one();
    let receipt = deleted.await.unwrap().unwrap();
    created.await.unwrap().unwrap();
    assert!(
        !paths_of(&receipt, "skill_files_deleted").contains(&"assets/skills/n/new.sh".to_string()),
        "{receipt}"
    );
    assert!(dir.join("assets/skills/n/new.sh").exists());
    assert_eq!(listed(&engine, "eng").await, ["assets/skills/n/new.sh"]);
}

/// The upload's hint finds its skill by the exact name: a dozen skills whose
/// names contain it (and fill the search's page) do not push it out.
#[tokio::test]
async fn an_upload_hint_finds_its_skill_among_many_names_that_contain_it() {
    let (_tmp, engine, _dir, _scratch) = fixture().await;
    for n in 1..=12 {
        engine
            .write_engram(&full(&format!("Test {n}"), &format!("test-{n}")))
            .await
            .unwrap();
    }
    engine.write_engram(&full("Test", "test")).await.unwrap();
    let receipt = engine
        .upload_attachment(
            &upload("assets/skills/test/run.sh", "echo hi\n", false),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap();
    let hint = receipt["skill_hint"].as_str().unwrap_or_default();
    assert!(hint.contains("skill `test`"), "{receipt}");
}

/// The skill list's fingerprint takes a skill engram's files by the digests
/// their rows record, without reading them: a change of a file's bytes (at
/// the same size) still moves it and tells the subscriber, and a rewrite
/// with the same bytes does not.
#[tokio::test]
async fn the_skill_list_fingerprint_moves_when_a_skill_file_changes() {
    let (_tmp, engine, _dir, _scratch) = served_fixture(false).await;
    engine.write_engram(&full("One", "one")).await.unwrap();
    engine
        .attachment_write("eng", "assets/skills/one/run.sh", b"echo a\n".to_vec())
        .await
        .unwrap();
    let sink = Arc::new(crate::support::Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let upload_run = |content: &'static str| {
        let engine = engine.clone();
        async move {
            engine
                .upload_attachment(
                    &upload("assets/skills/one/run.sh", content, true),
                    &Scope::Unrestricted,
                    None,
                )
                .await
                .unwrap()
        }
    };
    upload_run("echo b\n").await;
    assert!(told(&sink, 1).await, "a changed file moves the list");
    upload_run("echo b\n").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(sink.resources(), 1, "the same bytes again move nothing");
    let served = engine
        .served_skill(&Scope::Unrestricted, "domain/eng", "one")
        .await
        .unwrap()
        .expect("the skill is served");
    let run = served.files.iter().find(|f| f.path == "run.sh").unwrap();
    assert_eq!(run.bytes, b"echo b\n", "serving still reads the bytes");
}

/// An overwrite that replaces a skill engram with a plain engram leaves the
/// folder where it is and says so, as an edit that retypes it does.
#[tokio::test]
async fn an_overwrite_that_replaces_a_skill_with_a_plain_engram_says_the_files_stay() {
    let (_tmp, engine, dir, _scratch) = fixture().await;
    skill_with_files(&engine, "N", "n").await;
    let receipt = engine
        .write_engram(&WriteParams {
            engram_type: Some("engram".to_string()),
            metadata: None,
            overwrite: true,
            ..skill("N", json!({}))
        })
        .await
        .unwrap();
    assert!(!read_file(&dir, "agent-skills/n.md").contains("type: skill"));
    assert_eq!(
        receipt["skill_notice"],
        "this engram is no skill any more: the files under assets/skills/n/ stay where they are and no longer belong to it",
        "{receipt}"
    );
    assert!(dir.join("assets/skills/n/run.sh").exists());
}

/// A skill name is taken in any letter case, as verify's K006 reads it: a
/// new skill `foo` beside a synced `Foo` is refused, naming it, and `Foo`
/// can still be renamed to `foo`.
#[tokio::test]
async fn a_skill_name_taken_in_another_letter_case_is_refused() {
    let (_tmp, engine, dir, _scratch) = fixture_with(None, false, |_, dir| {
        std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
        std::fs::write(
            dir.join("agent-skills/upper.md"),
            skill_text("upper", "name: Foo\ndescription: Upper.\nversion: 1.0.0\n"),
        )
        .unwrap();
    })
    .await;
    let refused = engine.write_engram(&full("Foo", "foo")).await.unwrap_err();
    assert!(matches!(refused, EngineError::Conflict(_)), "{refused:?}");
    assert!(
        message(&refused).contains("agent-skills/upper.md"),
        "{refused}"
    );
    engine
        .edit_engram(&set_key("upper", "name", "foo"))
        .await
        .unwrap();
    assert!(read_file(&dir, "agent-skills/upper.md").contains("\nname: foo\n"));
}
