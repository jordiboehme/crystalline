//! A domain held as installed: a connected server's domain whose bundle
//! this machine cannot use right now. Its files, MCP servers and receipt
//! rows stay through an apply and a session start, the receipt on disk never
//! loses them, and no other domain's artifact takes its keys.

use super::*;
use crystalline_core::config::Provision;

/// `harbor` installed into Claude Code under `home`, its MCP server too.
fn install_harbor(home: &Path, receipt_path: &Path) -> tempfile::TempDir {
    let domain_dir = tempfile::tempdir().unwrap();
    write_harbor(domain_dir.path());
    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(Provision::all());
    let previous = set_home(home);
    let report = provision::apply(
        &config_with("harbor", entry),
        receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut RecordingRunner::new(),
        &no_env(),
    );
    restore_home(previous);
    report.unwrap();
    domain_dir
}

/// The domains the receipt holds a file row and an MCP row of.
fn rows(receipt_path: &Path) -> (BTreeSet<String>, BTreeSet<String>) {
    let receipt = provision::load(receipt_path).unwrap();
    let files = receipt
        .harnesses
        .values()
        .flat_map(|s| s.files.values().map(|r| r.domain.clone()))
        .collect();
    let mcps = receipt
        .harnesses
        .values()
        .flat_map(|s| s.mcps.values().map(|r| r.domain.clone()))
        .collect();
    (files, mcps)
}

use std::collections::BTreeSet;

#[test]
fn a_held_domain_keeps_files_mcp_servers_and_rows_through_apply_and_session_start() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let _harbor = install_harbor(home.path(), &receipt_path);
    let held: HashSet<String> = ["harbor".to_string()].into();
    let empty = GlobalConfig::default();

    let previous = set_home(home.path());
    let mut runner = RecordingRunner::new();
    let report = provision::apply_holding(
        &empty,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut runner,
        &no_env(),
        &held,
    );
    let notices = provision::session_notices_holding(
        &empty,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
        &held,
    );
    restore_home(previous);
    report.unwrap();
    assert!(
        runner.calls.is_empty(),
        "no MCP server was removed: {:?}",
        runner.calls
    );
    assert!(
        notices.is_empty(),
        "nothing to do at session start: {notices:?}"
    );
    assert!(
        home.path()
            .join(".claude/skills/tide-tables/SKILL.md")
            .exists()
    );
    assert!(
        home.path()
            .join(".claude/commands/charts/plot-route.md")
            .exists()
    );
    let harbor: BTreeSet<String> = ["harbor".to_string()].into();
    assert_eq!(rows(&receipt_path), (harbor.clone(), harbor));
    let receipt = provision::load(&receipt_path).unwrap();
    assert!(
        receipt.sources.contains_key("harbor"),
        "its stamps stay too"
    );
}

/// While an apply with a held domain runs, the receipt on disk still holds
/// the held domain's rows: a stripped receipt is never written, so a crash
/// or a concurrent reconcile cannot lose them.
#[test]
fn apply_holding_never_writes_a_receipt_without_the_held_rows() {
    struct Peeking {
        receipt_path: std::path::PathBuf,
        seen: Vec<bool>,
    }
    impl McpRunner for Peeking {
        fn add(&mut self, _h: HarnessKind, _n: &str, _s: &str) -> McpOutcome {
            let on_disk = provision::load(&self.receipt_path).unwrap();
            self.seen.push(
                on_disk
                    .harnesses
                    .values()
                    .any(|s| s.files.values().any(|r| r.domain == "harbor")),
            );
            McpOutcome::applied()
        }
        fn remove(&mut self, _h: HarnessKind, _n: &str) -> McpOutcome {
            McpOutcome::applied()
        }
    }
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let _harbor = install_harbor(home.path(), &receipt_path);
    // Another domain with an MCP server of its own, so the runner runs.
    let fleet = tempfile::tempdir().unwrap();
    write_manifest(fleet.path(), "- mcps: mcps\n");
    write(
        fleet.path(),
        "mcps/beacon.json",
        r#"{"name": "beacon", "server": {"type": "http", "url": "https://example.test/b"}}"#,
    );
    let mut entry = DomainEntry::file(fleet.path());
    entry.provision = Some(Provision::all());
    let mut runner = Peeking {
        receipt_path: receipt_path.clone(),
        seen: Vec::new(),
    };
    let previous = set_home(home.path());
    let report = provision::apply_holding(
        &config_with("fleet", entry),
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut runner,
        &no_env(),
        &["harbor".to_string()].into(),
    );
    restore_home(previous);
    report.unwrap();
    assert_eq!(
        runner.seen,
        vec![true],
        "the receipt on disk kept harbor's rows"
    );
    assert!(rows(&receipt_path).0.contains("harbor"));
}

/// Two domains shipped a skill of the same name, so each copy carries its
/// domain's name. While one of them is held, its copy, its row and its name
/// record stay as they are.
#[test]
fn a_held_skill_is_not_replaced_by_another_domains_skill_of_the_same_name() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let harbor = tempfile::tempdir().unwrap();
    write_harbor(harbor.path());
    let fleet = tempfile::tempdir().unwrap();
    write_manifest(fleet.path(), "- skills: skills\n");
    write(
        fleet.path(),
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\n---\n\nThe fleet's own tables.\n",
    );
    let entry = |dir: &Path| {
        let mut entry = DomainEntry::file(dir);
        entry.provision = Some(Provision::all());
        entry
    };
    let mut both = config_with("harbor", entry(harbor.path()));
    both.domains
        .insert("fleet".to_string(), entry(fleet.path()));
    let previous = set_home(home.path());
    let first = provision::apply(
        &both,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut RecordingRunner::new(),
        &no_env(),
    );
    let skill_md = home
        .path()
        .join(".claude/skills/harbor-tide-tables/SKILL.md");
    let before = std::fs::read(&skill_md);
    let held = provision::apply_holding(
        &config_with("fleet", entry(fleet.path())),
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut RecordingRunner::new(),
        &no_env(),
        &["harbor".to_string()].into(),
    );
    let after = std::fs::read(&skill_md);
    restore_home(previous);
    first.unwrap();
    held.unwrap();
    let before = before.expect("the clash gave harbor's copy its domain's name");
    assert_eq!(after.unwrap(), before, "the held copy stays");
    let receipt = provision::load(&receipt_path).unwrap();
    let row = &receipt.harnesses["claude-code"].files["skills/harbor-tide-tables/SKILL.md"];
    assert_eq!(row.domain, "harbor");
    assert_eq!(
        receipt
            .skill_names
            .get("harbor")
            .and_then(|n| n.get("tide-tables")),
        Some(&Some("harbor-tide-tables".to_string())),
        "the held domain keeps its name record: {:?}",
        receipt.skill_names
    );
}

/// A domain that arrives with a skill of the held domain's plain name gets
/// no copy into the held domain's folder while it is held: nothing is
/// replaced or set aside.
#[test]
fn a_held_skill_folder_is_not_taken_by_a_newcomer_of_the_same_name() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let _harbor = install_harbor(home.path(), &receipt_path);
    let skill_md = home.path().join(".claude/skills/tide-tables/SKILL.md");
    let before = std::fs::read(&skill_md).unwrap();
    let fleet = tempfile::tempdir().unwrap();
    write_manifest(fleet.path(), "- skills: skills\n");
    write(
        fleet.path(),
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\n---\n\nThe fleet's own tables.\n",
    );
    let mut entry = DomainEntry::file(fleet.path());
    entry.provision = Some(Provision::all());
    let previous = set_home(home.path());
    let report = provision::apply_holding(
        &config_with("fleet", entry),
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut RecordingRunner::new(),
        &no_env(),
        &["harbor".to_string()].into(),
    );
    restore_home(previous);
    let report = report.unwrap();
    assert_eq!(
        std::fs::read(&skill_md).unwrap(),
        before,
        "the held copy stays"
    );
    let receipt = provision::load(&receipt_path).unwrap();
    let row = &receipt.harnesses["claude-code"].files["skills/tide-tables/SKILL.md"];
    assert_eq!(row.domain, "harbor");
    assert!(
        report.notices.iter().all(|n| !n.contains(".bak")),
        "{:?}",
        report.notices
    );
}
