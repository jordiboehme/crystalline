//! End-to-end `apply`/`status` orchestration: a `DomainEntry.provision`
//! decision, the installed-harness gate and the two entry points every
//! surface (cli, MCP tool, session-start reconcile) will call through,
//! wired together against a real receipt file and a temp `HOME`.
//!
//! Unix only: several tests redirect `HOME` to a scratch directory, the same
//! env-isolation technique `tests/it/reconcile.rs` uses (a shared lock plus
//! preserve-and-restore), since `apply`'s file reconcile resolves a harness's
//! config directory from `HOME`. `apply`/`status` calls that never touch a
//! harness (an empty harness list, or a check that stops before reconciling)
//! do not need it, but every test guards `HOME` anyway for uniformity and to
//! keep the shared lock's ordering obvious.
#![cfg(unix)]

use std::collections::{HashSet, VecDeque};
use std::path::Path;

use crate::common::HOME_LOCK;
use crystalline_core::HarnessKind;
use crystalline_core::config::{DomainEntry, GlobalConfig};
use crystalline_core::provision::reconcile::{ActionStatus, McpOutcome, McpRunner};
use crystalline_core::provision::{self, Decision};

/// No env-defined domains: the exclusion set every `apply`/`status` call in
/// this file passes, since none of these fixtures use an environment
/// overlay.
fn no_env() -> HashSet<&'static str> {
    HashSet::new()
}

// --- fixture helpers ---------------------------------------------------------

fn write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn write_manifest(dir: &Path, bullets: &str) {
    let source = format!(
        "---\ntype: manifest\ntitle: harbor\npermalink: manifest\n---\n\n\
         # harbor\n\n\
         ## Scope\n\n- Coastal navigation knowledge\n\n\
         ## When to Use\n\n- When docking\n\n\
         ## Provisioning\n\n{bullets}\n"
    );
    std::fs::write(dir.join("MANIFEST.md"), source).unwrap();
}

/// The harbor domain fixture from `tests/it/provision.rs`: a `tide-tables` skill
/// (`SKILL.md` plus `scripts/chart.sh`), a `charts/plot-route.md` command, a
/// `quartermaster.md` agent and a `lighthouse.json` mcp - four file artifacts
/// and one mcp.
fn write_harbor(dir: &Path) {
    write_manifest(
        dir,
        "- skills: skills\n- commands: commands\n- agents: agents\n- mcps: mcps\n",
    );
    write(
        dir,
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\n---\n\nReads the harbor's tide tables.\n",
    );
    write(
        dir,
        "skills/tide-tables/scripts/chart.sh",
        "#!/bin/sh\necho charting\n",
    );
    write(
        dir,
        "commands/charts/plot-route.md",
        "Plot a route between two buoys.\n",
    );
    write(
        dir,
        "agents/quartermaster.md",
        "# Quartermaster\n\nKeeps the manifest of stores.\n",
    );
    write(
        dir,
        "mcps/lighthouse.json",
        r#"{"name": "lighthouse", "server": {"type": "http", "url": "https://example.test/mcp"}}"#,
    );
}

fn set_home(path: &Path) -> Option<std::ffi::OsString> {
    let previous = std::env::var_os("HOME");
    // SAFETY: guarded by HOME_LOCK; restored via restore_home before the test
    // returns.
    unsafe {
        std::env::set_var("HOME", path);
    }
    previous
}

fn restore_home(previous: Option<std::ffi::OsString>) {
    match previous {
        Some(v) => unsafe { std::env::set_var("HOME", v) },
        None => unsafe { std::env::remove_var("HOME") },
    }
}

/// A single-domain config with `name` opted in or out at `entry_dir`.
fn config_with(name: &str, entry: DomainEntry) -> GlobalConfig {
    let mut global = GlobalConfig::default();
    global.domains.insert(name.to_string(), entry);
    global
}

/// An [`McpRunner`] that records every call and returns scripted outcomes, in
/// order - the same shape `reconcile.rs`'s own test-only runner takes.
struct RecordingRunner {
    calls: Vec<String>,
    add_outcomes: VecDeque<McpOutcome>,
    remove_outcomes: VecDeque<McpOutcome>,
}

impl RecordingRunner {
    fn new() -> RecordingRunner {
        RecordingRunner {
            calls: Vec::new(),
            add_outcomes: VecDeque::new(),
            remove_outcomes: VecDeque::new(),
        }
    }

    fn on_add(mut self, outcome: McpOutcome) -> RecordingRunner {
        self.add_outcomes.push_back(outcome);
        self
    }

    fn on_remove(mut self, outcome: McpOutcome) -> RecordingRunner {
        self.remove_outcomes.push_back(outcome);
        self
    }
}

impl McpRunner for RecordingRunner {
    fn add(&mut self, _harness: HarnessKind, name: &str, _server_json: &str) -> McpOutcome {
        self.calls.push(format!("add:{name}"));
        self.add_outcomes
            .pop_front()
            .unwrap_or_else(McpOutcome::applied)
    }

    fn remove(&mut self, _harness: HarnessKind, name: &str) -> McpOutcome {
        self.calls.push(format!("remove:{name}"));
        self.remove_outcomes
            .pop_front()
            .unwrap_or_else(McpOutcome::applied)
    }
}

/// A runner that must never be called: for tests that provision no MCP
/// servers.
struct NoMcp;
impl McpRunner for NoMcp {
    fn add(&mut self, _h: HarnessKind, _n: &str, _s: &str) -> McpOutcome {
        panic!("no MCP work expected in this test");
    }
    fn remove(&mut self, _h: HarnessKind, _n: &str) -> McpOutcome {
        panic!("no MCP work expected in this test");
    }
}

// --- apply --------------------------------------------------------------------

#[test]
fn apply_opts_in_domain_installs_files_and_stamps_sources() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let domain_dir = tempfile::tempdir().unwrap();
    write_harbor(domain_dir.path());

    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("harbor", entry);

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let mut runner = RecordingRunner::new().on_add(McpOutcome::applied());

    let previous = set_home(home.path());
    let report = provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut runner,
        &no_env(),
    );
    restore_home(previous);
    let report = report.unwrap();

    assert_eq!(report.harnesses.len(), 1);
    let (harness, actions) = &report.harnesses[0];
    assert_eq!(*harness, HarnessKind::ClaudeCode);
    assert_eq!(
        actions
            .iter()
            .filter(|a| a.status == ActionStatus::Installed)
            .count(),
        4,
        "{actions:?}"
    );
    assert!(
        actions
            .iter()
            .any(|a| a.status == ActionStatus::McpAdded && a.target == "lighthouse")
    );
    assert_eq!(runner.calls, vec!["add:lighthouse"]);
    assert!(report.pending.is_empty());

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
    assert!(home.path().join(".claude/agents/quartermaster.md").exists());

    let receipt = provision::receipt::load(&receipt_path).unwrap();
    let harness_state = receipt.harnesses.get("claude-code").unwrap();
    assert_eq!(harness_state.files.len(), 4);
    assert_eq!(harness_state.mcps.len(), 1);

    let sources = receipt.sources.get("harbor").unwrap();
    assert_eq!(sources.files.len(), 4, "{:?}", sources.files);
    assert!(sources.files.contains_key("skills/tide-tables/SKILL.md"));
    assert!(sources.files.contains_key("commands/charts/plot-route.md"));
    assert!(sources.files.contains_key("agents/quartermaster.md"));
}

#[test]
fn apply_opt_out_removes_files_and_drops_source_stamps() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let domain_dir = tempfile::tempdir().unwrap();
    write_harbor(domain_dir.path());

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let mut runner = RecordingRunner::new()
        .on_add(McpOutcome::applied())
        .on_remove(McpOutcome::applied());

    let previous = set_home(home.path());

    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let allowed = config_with("harbor", entry.clone());
    provision::apply(
        &allowed,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut runner,
        &no_env(),
    )
    .unwrap();
    assert!(
        home.path()
            .join(".claude/skills/tide-tables/SKILL.md")
            .exists()
    );

    entry.provision = Some(crystalline_core::config::Provision::Deny);
    let denied = config_with("harbor", entry);
    let report = provision::apply(
        &denied,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut runner,
        &no_env(),
    )
    .unwrap();

    restore_home(previous);

    assert!(
        report
            .harnesses
            .iter()
            .any(|(_, actions)| actions.iter().any(|a| a.status == ActionStatus::Removed))
    );
    assert!(!home.path().join(".claude/skills/tide-tables").exists());
    assert!(!home.path().join(".claude/commands/charts").exists());
    assert!(!home.path().join(".claude/agents/quartermaster.md").exists());
    assert_eq!(runner.calls, vec!["add:lighthouse", "remove:lighthouse"]);

    let receipt = provision::receipt::load(&receipt_path).unwrap();
    assert!(!receipt.sources.contains_key("harbor"));
    let harness_state = receipt.harnesses.get("claude-code").unwrap();
    assert!(harness_state.files.is_empty());
    assert!(harness_state.mcps.is_empty());
}

#[test]
fn apply_rename_at_source_removes_old_target_and_installs_new() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let domain_dir = tempfile::tempdir().unwrap();
    write_manifest(domain_dir.path(), "- skills: skills\n");
    write(domain_dir.path(), "skills/tide-tables/SKILL.md", "tides\n");

    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("harbor", entry);

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    assert!(
        home.path()
            .join(".claude/skills/tide-tables/SKILL.md")
            .exists()
    );

    std::fs::rename(
        domain_dir.path().join("skills/tide-tables"),
        domain_dir.path().join("skills/tide-charts"),
    )
    .unwrap();

    let report = provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    restore_home(previous);

    assert!(!home.path().join(".claude/skills/tide-tables").exists());
    assert!(
        home.path()
            .join(".claude/skills/tide-charts/SKILL.md")
            .exists()
    );
    let (_, actions) = &report.harnesses[0];
    assert!(actions.iter().any(|a| a.status == ActionStatus::Removed));
    assert!(actions.iter().any(|a| a.status == ActionStatus::Installed));
}

#[test]
fn apply_with_no_installed_harnesses_writes_nothing_and_suggests_install() {
    let domain_dir = tempfile::tempdir().unwrap();
    write_manifest(domain_dir.path(), "- skills: skills\n");
    write(domain_dir.path(), "skills/tide-tables/SKILL.md", "tides\n");

    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("harbor", entry);

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");

    let report = provision::apply(
        &global,
        &receipt_path,
        &[],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();

    assert!(report.harnesses.is_empty());
    assert!(
        report
            .notices
            .iter()
            .any(|n| n.contains("crystalline install")),
        "{:?}",
        report.notices
    );
    assert!(!receipt_path.exists(), "nothing written");
}

#[test]
fn apply_undecided_declaring_domain_is_pending_and_not_installed() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let domain_dir = tempfile::tempdir().unwrap();
    write_harbor(domain_dir.path());

    // provision left at its default None: undecided.
    let global = config_with("harbor", DomainEntry::file(domain_dir.path()));

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    let report = provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    restore_home(previous);

    assert_eq!(report.harnesses.len(), 1);
    assert!(
        report.harnesses[0].1.is_empty(),
        "nothing installed for an undecided domain: {:?}",
        report.harnesses[0].1
    );
    assert_eq!(report.pending.len(), 1);
    let pending = &report.pending[0];
    assert_eq!(pending.domain, "harbor");
    assert_eq!(pending.counts.get("skills").copied(), Some(1));
    assert_eq!(pending.counts.get("commands").copied(), Some(1));
    assert_eq!(pending.counts.get("agents").copied(), Some(1));
    assert_eq!(pending.counts.get("mcps").copied(), Some(1));
}

#[test]
fn apply_virtual_domain_opted_in_produces_a_notice_and_nothing_else() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut entry = DomainEntry::virtual_domain();
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("notes", entry);

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    let report = provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    restore_home(previous);

    assert!(report.harnesses[0].1.is_empty());
    assert!(
        report
            .notices
            .iter()
            .any(|n| n.contains("notes") && n.contains("virtual")),
        "{:?}",
        report.notices
    );
    assert!(report.pending.is_empty());
}

#[test]
fn apply_corrupt_receipt_is_regenerated_with_a_notice() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let domain_dir = tempfile::tempdir().unwrap();
    write_manifest(domain_dir.path(), "- skills: skills\n");
    write(domain_dir.path(), "skills/tide-tables/SKILL.md", "tides\n");

    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("harbor", entry);

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    std::fs::write(&receipt_path, "{ not json").unwrap();

    let previous = set_home(home.path());
    let report = provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    );
    restore_home(previous);
    let report = report.unwrap();

    assert!(
        report
            .notices
            .iter()
            .any(|n| n.contains("rebuilt from empty")),
        "{:?}",
        report.notices
    );
    assert!(
        home.path()
            .join(".claude/skills/tide-tables/SKILL.md")
            .exists()
    );
    let receipt = provision::receipt::load(&receipt_path).unwrap();
    assert!(receipt.harnesses.contains_key("claude-code"));
}

// --- status ---------------------------------------------------------------

#[test]
fn status_reflects_decisions_counts_and_edits_without_writing() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let domain_dir = tempfile::tempdir().unwrap();
    write_harbor(domain_dir.path());

    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("harbor", entry);

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let mut runner = RecordingRunner::new().on_add(McpOutcome::applied());

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut runner,
        &no_env(),
    )
    .unwrap();

    let before_bytes = std::fs::read(&receipt_path).unwrap();
    let before_mtime = std::fs::metadata(&receipt_path)
        .unwrap()
        .modified()
        .unwrap();

    // A user edit to an installed file.
    std::fs::write(
        home.path().join(".claude/agents/quartermaster.md"),
        "EDITED\n",
    )
    .unwrap();

    let report = provision::status(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    )
    .unwrap();
    restore_home(previous);

    let domain_status = report
        .domains
        .iter()
        .find(|d| d.domain == "harbor")
        .unwrap();
    assert_eq!(domain_status.decision, Decision::Allowed);
    assert!(domain_status.declares);
    assert!(!domain_status.is_virtual);
    assert_eq!(domain_status.parse_problems, 0);
    assert_eq!(domain_status.counts.get("skills").copied(), Some(1));
    assert_eq!(domain_status.counts.get("commands").copied(), Some(1));
    assert_eq!(domain_status.counts.get("agents").copied(), Some(1));
    assert_eq!(domain_status.counts.get("mcps").copied(), Some(1));

    assert_eq!(report.harnesses.len(), 1);
    let harness_status = &report.harnesses[0];
    assert_eq!(harness_status.harness, HarnessKind::ClaudeCode);
    assert_eq!(harness_status.installed_files, 4);
    assert_eq!(harness_status.installed_mcps, 1);
    assert_eq!(harness_status.edited, 1);
    assert_eq!(harness_status.missing, 0);

    assert!(report.pending.is_empty());
    assert!(report.virtual_with_decision.is_empty());

    let after_bytes = std::fs::read(&receipt_path).unwrap();
    let after_mtime = std::fs::metadata(&receipt_path)
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(before_bytes, after_bytes, "status must never write");
    assert_eq!(before_mtime, after_mtime, "status must never write");
}

#[test]
fn status_reports_missing_files_and_virtual_decisions() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let domain_dir = tempfile::tempdir().unwrap();
    write_manifest(domain_dir.path(), "- skills: skills\n");
    write(domain_dir.path(), "skills/tide-tables/SKILL.md", "tides\n");

    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let mut global = config_with("harbor", entry);
    let mut virtual_entry = DomainEntry::virtual_domain();
    virtual_entry.provision = Some(crystalline_core::config::Provision::Deny);
    global.domains.insert("notes".to_string(), virtual_entry);

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();

    // Delete the installed file locally.
    std::fs::remove_file(home.path().join(".claude/skills/tide-tables/SKILL.md")).unwrap();

    let report = provision::status(
        &global,
        &receipt_path,
        &[HarnessKind::ClaudeCode],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    )
    .unwrap();
    restore_home(previous);

    let harness_status = &report.harnesses[0];
    assert_eq!(harness_status.missing, 1);
    assert_eq!(harness_status.edited, 0);

    let notes_status = report.domains.iter().find(|d| d.domain == "notes").unwrap();
    assert!(notes_status.is_virtual);
    assert_eq!(notes_status.decision, Decision::Denied);
    assert!(notes_status.counts.is_empty());
    assert_eq!(report.virtual_with_decision, vec!["notes".to_string()]);
}

// --- shared skills folders: one owner ------------------------------------------

fn skills_only_domain() -> (tempfile::TempDir, GlobalConfig) {
    let domain_dir = tempfile::tempdir().unwrap();
    write_manifest(domain_dir.path(), "- skills: skills\n");
    write(
        domain_dir.path(),
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\n---\n\nReads the tides.\n",
    );
    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("harbor", entry);
    (domain_dir, global)
}

#[test]
fn codex_and_gemini_share_one_skills_folder_with_one_owner() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let both = [HarnessKind::Codex, HarnessKind::Gemini];

    let previous = set_home(home.path());
    let report = provision::apply(
        &global,
        &receipt_path,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    );
    let status = provision::status(
        &global,
        &receipt_path,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    restore_home(previous);
    let report = report.unwrap();
    let status = status.unwrap();

    assert!(
        home.path()
            .join(".agents/skills/tide-tables/SKILL.md")
            .is_file()
    );
    let installed: Vec<_> = report
        .harnesses
        .iter()
        .map(|(h, a)| {
            (
                *h,
                a.iter()
                    .filter(|a| a.status == ActionStatus::Installed)
                    .count(),
            )
        })
        .collect();
    assert_eq!(
        installed,
        vec![(HarnessKind::Codex, 1), (HarnessKind::Gemini, 0)]
    );

    let codex = &status.harnesses[0];
    assert_eq!(codex.covered_by, None);
    assert_eq!(codex.installed_files, 1);
    let gemini = &status.harnesses[1];
    assert_eq!(gemini.covered_by, Some(HarnessKind::Codex));
    assert_eq!(
        (
            gemini.installed_files,
            gemini.installed_mcps,
            gemini.edited,
            gemini.missing,
            gemini.drift,
            gemini.orphaned
        ),
        (0, 0, 0, 0, 0, 0)
    );
}

#[test]
fn when_the_owner_leaves_the_next_harness_adopts_the_identical_files() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let skill = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::Codex, HarnessKind::Gemini],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    let before = std::fs::read(&skill).unwrap();
    let report = provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::Gemini],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    );
    let status = provision::status(
        &global,
        &receipt_path,
        &[HarnessKind::Gemini],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    restore_home(previous);
    let report = report.unwrap();

    assert_eq!(std::fs::read(&skill).unwrap(), before, "nothing rewritten");
    let (harness, actions) = &report.harnesses[0];
    assert_eq!(*harness, HarnessKind::Gemini);
    assert!(
        actions.is_empty(),
        "records handed over, nothing to do: {actions:?}"
    );
    let status = status.unwrap();
    assert_eq!(status.harnesses[0].covered_by, None);
    assert_eq!(status.harnesses[0].installed_files, 1);

    // Without a record to hand over, the identical file is adopted.
    std::fs::remove_file(&receipt_path).unwrap();
    let previous = set_home(home.path());
    let report = provision::apply(
        &global,
        &receipt_path,
        &[HarnessKind::Gemini],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    restore_home(previous);
    assert_eq!(report.harnesses[0].1.len(), 1);
    assert_eq!(report.harnesses[0].1[0].status, ActionStatus::Adopted);
    assert_eq!(std::fs::read(&skill).unwrap(), before);
}

#[test]
fn cursor_is_covered_by_claude_code_and_apply_leaves_its_state_empty() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let both = [HarnessKind::ClaudeCode, HarnessKind::Cursor];

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt_path,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    let status = provision::status(
        &global,
        &receipt_path,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    restore_home(previous);
    let status = status.unwrap();

    assert!(
        home.path()
            .join(".claude/skills/tide-tables/SKILL.md")
            .is_file()
    );
    assert!(!home.path().join(".agents/skills").exists());
    assert_eq!(
        status.harnesses[1].covered_by,
        Some(HarnessKind::ClaudeCode)
    );
    assert_eq!(status.harnesses[1].installed_files, 0);
}

// --- shared skills folders: ownership moves ------------------------------------

use HarnessKind::{ClaudeCode, Codex, Cursor, Gemini};

fn run_apply(
    global: &GlobalConfig,
    receipt: &Path,
    harnesses: &[HarnessKind],
) -> provision::ApplyReport {
    provision::apply(
        global,
        receipt,
        harnesses,
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap()
}

fn deny(global: &mut GlobalConfig) {
    global.domains.get_mut("harbor").unwrap().provision =
        Some(crystalline_core::config::Provision::Deny);
}

fn statuses(report: &provision::ApplyReport, h: HarnessKind) -> Vec<ActionStatus> {
    report
        .harnesses
        .iter()
        .filter(|(k, _)| *k == h)
        .flat_map(|(_, a)| a.iter().map(|a| a.status))
        .collect()
}

#[test]
fn a_cursor_copy_is_retired_when_claude_code_starts_covering_it() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, mut global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let own = home.path().join(".agents/skills/tide-tables/SKILL.md");
    let cover = home.path().join(".claude/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[Cursor]);
    assert!(own.is_file());
    let report = run_apply(&global, &receipt, &[ClaudeCode, Cursor]);
    let (own_after, cover_after) = (own.exists(), cover.is_file());
    assert_eq!(statuses(&report, Cursor), vec![ActionStatus::Removed]);
    deny(&mut global);
    run_apply(&global, &receipt, &[ClaudeCode, Cursor]);
    let (own_denied, cover_denied) = (own.exists(), cover.exists());
    restore_home(previous);

    assert!(!own_after, "no duplicate copy in the folder Cursor writes");
    assert!(cover_after);
    assert!(!own_denied && !cover_denied, "deny leaves nothing behind");
}

#[test]
fn deny_right_after_gemini_gets_a_new_owner_leaves_no_orphan() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, mut global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let skill = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[Gemini]);
    assert!(skill.is_file());
    deny(&mut global);
    run_apply(&global, &receipt, &[Codex, Gemini]);
    let left = skill.exists();
    restore_home(previous);

    assert!(!left, "the new owner retired what the covered one wrote");
}

#[test]
fn deny_right_after_the_owner_leaves_removes_the_shared_copy() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, mut global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let skill = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[Codex, Gemini]);
    deny(&mut global);
    run_apply(&global, &receipt, &[Gemini]);
    let left = skill.exists();
    restore_home(previous);

    assert!(!left);
}

#[test]
fn a_returning_owner_reports_no_false_drift_and_writes_no_backup() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let both = [Codex, Gemini];
    let skill_dir = home.path().join(".agents/skills/tide-tables");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &both);
    run_apply(&global, &receipt, &[Gemini]);
    write(dir.path(), "skills/tide-tables/SKILL.md", "newer tides\n");
    run_apply(&global, &receipt, &[Gemini]);
    let status = provision::status(
        &global,
        &receipt,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    )
    .unwrap();
    let report = run_apply(&global, &receipt, &both);
    let backup = skill_dir.join("SKILL.md.bak").exists();
    let content = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
    restore_home(previous);

    let codex = &status.harnesses[0];
    assert_eq!((codex.edited, codex.drift, codex.orphaned), (0, 0, 0));
    assert_eq!(codex.installed_files, 1);
    assert!(statuses(&report, Codex).is_empty(), "{report:?}");
    assert!(!backup);
    assert_eq!(content, "newer tides\n");
}

#[test]
fn a_stale_record_never_moves_a_persons_own_file_aside() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, mut global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let skill_dir = home.path().join(".agents/skills/tide-tables");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[Codex, Gemini]);
    run_apply(&global, &receipt, &[Gemini]);
    deny(&mut global);
    run_apply(&global, &receipt, &[Gemini]);
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "mine\n").unwrap();
    run_apply(&global, &receipt, &[Codex, Gemini]);
    let kept = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
    let backup = skill_dir.join("SKILL.md.bak").exists();
    restore_home(previous);

    assert_eq!(kept, "mine\n");
    assert!(!backup);
}

#[test]
fn session_start_runs_the_adoption_after_the_owner_leaves() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[Codex, Gemini]);
    provision::session_notices(
        &global,
        &receipt,
        &[Gemini],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    restore_home(previous);

    let state = provision::load(&receipt).unwrap();
    assert_eq!(state.harnesses["gemini"].files.len(), 1);
    assert!(
        state.harnesses["codex"]
            .files
            .keys()
            .all(|k| !k.starts_with("skills/"))
    );
}

// --- a departed cover: its copy is retired, not left for Cursor to read -------

/// Whether the receipt row of `h` still records any skills file.
fn records_skills(receipt: &Path, h: HarnessKind) -> bool {
    provision::load(receipt)
        .unwrap()
        .harnesses
        .get(h.id())
        .is_some_and(|st| st.files.keys().any(|k| k.starts_with("skills/")))
}

#[test]
fn a_departed_covers_copy_is_retired_and_a_later_deny_leaves_nothing_cursor_reads() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, mut global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let cover = home.path().join(".claude/skills/tide-tables/SKILL.md");
    let own = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[ClaudeCode, Cursor]);
    let covered = (cover.is_file(), own.exists());
    let before = provision::status(
        &global,
        &receipt,
        &[Cursor],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    )
    .unwrap();
    // Claude Code is uninstalled: Cursor still reads ~/.claude/skills.
    let report = run_apply(&global, &receipt, &[Cursor]);
    let moved = (cover.exists(), own.is_file());
    let claude_records = records_skills(&receipt, ClaudeCode);
    let after = provision::status(
        &global,
        &receipt,
        &[Cursor],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    )
    .unwrap();
    let again = run_apply(&global, &receipt, &[Cursor]);
    deny(&mut global);
    run_apply(&global, &receipt, &[Cursor]);
    let denied = (cover.exists(), own.exists());
    restore_home(previous);

    assert_eq!(covered, (true, false));
    assert_eq!(
        before.stranded,
        vec![provision::StrandedSkills {
            harness: ClaudeCode,
            read_by: Cursor,
            folder: home.path().join(".claude/skills"),
            files: 1,
        }]
    );
    assert_eq!(statuses(&report, ClaudeCode), vec![ActionStatus::Removed]);
    assert_eq!(statuses(&report, Cursor), vec![ActionStatus::Installed]);
    assert_eq!(moved, (false, true), "Cursor gets its own copy instead");
    assert!(!claude_records, "the departed row records no skills");
    assert!(after.stranded.is_empty());
    assert!(
        again.harnesses.iter().all(|(_, a)| a.is_empty()),
        "a second run changes nothing: {again:?}"
    );
    assert_eq!(denied, (false, false), "deny leaves nothing Cursor reads");
}

#[test]
fn a_departed_covers_edited_copy_is_kept_as_a_backup() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let cover = home.path().join(".claude/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[ClaudeCode, Cursor]);
    std::fs::write(&cover, "my own tides\n").unwrap();
    let report = run_apply(&global, &receipt, &[Cursor]);
    let backup = std::fs::read_to_string(cover.with_file_name("SKILL.md.bak"));
    let left = cover.exists();
    let claude_records = records_skills(&receipt, ClaudeCode);
    restore_home(previous);

    assert_eq!(
        statuses(&report, ClaudeCode),
        vec![ActionStatus::RetiredBackup]
    );
    assert_eq!(backup.unwrap(), "my own tides\n");
    assert!(!left);
    assert!(!claude_records);
}

#[test]
fn session_start_retires_a_departed_covers_copy() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let cover = home.path().join(".claude/skills/tide-tables/SKILL.md");
    let own = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[ClaudeCode, Cursor]);
    provision::session_notices(
        &global,
        &receipt,
        &[Cursor],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    let state = (cover.exists(), own.is_file());
    restore_home(previous);

    assert_eq!(state, (false, true));
    assert!(!records_skills(&receipt, ClaudeCode));
}

#[test]
fn a_departed_codex_copy_is_retired_when_the_only_writer_left_is_read_covered() {
    // Claude Code, Codex and Cursor installed, Gemini not: Cursor writes
    // ~/.agents/skills but is covered by Claude Code, so once Codex leaves
    // nobody owns that folder and Codex's copy must not outlive a deny.
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, mut global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let cover = home.path().join(".claude/skills/tide-tables/SKILL.md");
    let shared = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[ClaudeCode, Codex, Cursor]);
    let both = (cover.is_file(), shared.is_file());
    let before = provision::status(
        &global,
        &receipt,
        &[ClaudeCode, Cursor],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    )
    .unwrap();
    // Codex is uninstalled.
    let report = run_apply(&global, &receipt, &[ClaudeCode, Cursor]);
    let after_uninstall = (cover.is_file(), shared.exists());
    let codex_records = records_skills(&receipt, Codex);
    let after = provision::status(
        &global,
        &receipt,
        &[ClaudeCode, Cursor],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    )
    .unwrap();
    let again = run_apply(&global, &receipt, &[ClaudeCode, Cursor]);
    deny(&mut global);
    run_apply(&global, &receipt, &[ClaudeCode, Cursor]);
    let denied = (cover.exists(), shared.exists());
    restore_home(previous);

    assert_eq!(both, (true, true));
    assert_eq!(
        before.stranded,
        vec![provision::StrandedSkills {
            harness: Codex,
            read_by: Cursor,
            folder: home.path().join(".agents/skills"),
            files: 1,
        }]
    );
    assert_eq!(statuses(&report, Codex), vec![ActionStatus::Removed]);
    assert_eq!(
        after_uninstall,
        (true, false),
        "Cursor keeps reading Claude Code's copy only"
    );
    assert!(!codex_records);
    assert!(after.stranded.is_empty());
    assert!(
        again.harnesses.iter().all(|(_, a)| a.is_empty()),
        "a second run changes nothing: {again:?}"
    );
    assert_eq!(denied, (false, false), "deny leaves nothing Cursor reads");
}

#[test]
fn a_departed_harness_nobody_reads_keeps_its_records() {
    // Outside the ruling: no installed harness reads ~/.claude/skills, so the
    // departed row is left alone, as before.
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let cover = home.path().join(".claude/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    run_apply(&global, &receipt, &[ClaudeCode, Codex]);
    let report = run_apply(&global, &receipt, &[Codex]);
    let status = provision::status(
        &global,
        &receipt,
        &[Codex],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    )
    .unwrap();
    let left = cover.is_file();
    restore_home(previous);

    assert!(statuses(&report, ClaudeCode).is_empty());
    assert!(left);
    assert!(records_skills(&receipt, ClaudeCode));
    assert!(status.stranded.is_empty());
}

// --- a harness that reads skills over MCP keeps no skill files ---------------

/// A domain shipping one skill and one command, opted in.
fn skill_and_command_domain() -> (tempfile::TempDir, GlobalConfig) {
    let domain_dir = tempfile::tempdir().unwrap();
    write_manifest(
        domain_dir.path(),
        "- skills: skills\n- commands: commands\n",
    );
    write(
        domain_dir.path(),
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\n---\n\nReads the tides.\n",
    );
    write(
        domain_dir.path(),
        "commands/plot-route.md",
        "Plot a route between two buoys.\n",
    );
    let mut entry = DomainEntry::file(domain_dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    (domain_dir, config_with("harbor", entry))
}

#[test]
fn an_mcp_harness_keeps_commands_and_loses_skills() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skill_and_command_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let both = [ClaudeCode, Cursor];
    let claude_skill = home.path().join(".claude/skills/tide-tables");
    let command = home.path().join(".claude/commands/plot-route.md");
    let cursor_skill = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    let first = (
        claude_skill.join("SKILL.md").is_file(),
        command.is_file(),
        cursor_skill.exists(),
    );
    std::fs::write(claude_skill.join("SKILL.md"), "my own notes\n").unwrap();
    provision::apply(
        &global,
        &receipt,
        &both,
        &[ClaudeCode],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    let skill_left = claude_skill.join("SKILL.md").exists();
    let backup = std::fs::read_to_string(claude_skill.join("SKILL.md.bak")).ok();
    let command_kept = command.is_file();
    let cursor_now = cursor_skill.is_file();
    restore_home(previous);

    assert_eq!(
        first,
        (true, true, false),
        "Claude Code covers Cursor first"
    );
    assert!(!skill_left, "the skill file is gone from ~/.claude/skills");
    assert_eq!(backup.as_deref(), Some("my own notes\n"), "an edit is kept");
    assert!(command_kept, "commands stay");
    assert!(cursor_now, "Cursor writes its own copy now");

    let state = provision::load(&receipt).unwrap();
    let claude = &state.harnesses["claude-code"];
    assert!(claude.skills_over_mcp);
    assert!(claude.files.keys().all(|k| !k.starts_with("skills/")));
    assert!(claude.files.keys().any(|k| k.starts_with("commands/")));
    assert!(!state.harnesses["cursor"].skills_over_mcp);
    assert!(records_skills(&receipt, Cursor));
}

#[test]
fn an_mcp_owner_hands_a_shared_folder_to_the_next_writer() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let both = [Codex, Gemini];
    let skill = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    let before = std::fs::read(&skill).unwrap();
    let report = provision::apply(
        &global,
        &receipt,
        &both,
        &[Codex],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    let after = std::fs::read(&skill).ok();
    restore_home(previous);

    // Gemini still writes ~/.agents/skills, so the file is neither removed
    // by Codex nor written again by Gemini: only the records move.
    assert_eq!(after, Some(before));
    assert!(statuses(&report, Codex).is_empty(), "{report:?}");
    assert!(statuses(&report, Gemini).is_empty(), "{report:?}");
    assert!(
        records_skills(&receipt, Gemini),
        "Gemini owns the records now"
    );
    assert!(!records_skills(&receipt, Codex));
}

#[test]
fn status_reports_an_mcp_owner_of_a_shared_folder_with_no_skills() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let both = [Codex, Gemini];

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    provision::apply(
        &global,
        &receipt,
        &both,
        &[Codex],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    let status = provision::status(
        &global,
        &receipt,
        &both,
        &[Codex],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    restore_home(previous);
    let status = status.unwrap();

    let codex = &status.harnesses[0];
    assert_eq!(codex.covered_by, None);
    assert!(codex.skills_over_mcp);
    assert_eq!(
        (
            codex.installed_files,
            codex.edited,
            codex.missing,
            codex.drift,
            codex.orphaned
        ),
        (0, 0, 0, 0, 0)
    );
    let gemini = &status.harnesses[1];
    assert_eq!(gemini.covered_by, None, "Gemini owns the folder now");
    assert!(!gemini.skills_over_mcp);
    assert_eq!(gemini.installed_files, 1);
    assert_eq!((gemini.drift, gemini.orphaned), (0, 0));
    assert!(status.stranded.is_empty());
}

/// The Cursor actions of one apply, sorted, for comparing two runs.
fn sorted_statuses(report: &provision::ApplyReport, h: HarnessKind) -> Vec<String> {
    let mut out: Vec<String> = statuses(report, h)
        .into_iter()
        .map(|s| format!("{s:?}"))
        .collect();
    out.sort();
    out
}

#[test]
fn a_cursor_no_longer_covered_reconciles_like_any_uncovered_cursor() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_harbor(dir.path());
    let mut entry = DomainEntry::file(dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("harbor", entry);
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let home = tempfile::tempdir().unwrap();
    let alone_home = tempfile::tempdir().unwrap();
    let alone_receipt = receipt_dir.path().join("alone.json");

    // Covered by Claude Code: Cursor reconciles nothing, MCP servers included.
    let previous = set_home(home.path());
    let mut first = RecordingRunner::new();
    let covered = provision::apply(
        &global,
        &receipt,
        &[ClaudeCode, Cursor],
        &[],
        &provision::EngramSkills::Unknown,
        &mut first,
        &no_env(),
    )
    .unwrap();
    // Claude Code goes MCP: Cursor is uncovered and asks for the server too.
    let mut second = RecordingRunner::new().on_add(McpOutcome::Unsupported);
    let uncovered = provision::apply(
        &global,
        &receipt,
        &[ClaudeCode, Cursor],
        &[ClaudeCode],
        &provision::EngramSkills::Unknown,
        &mut second,
        &no_env(),
    )
    .unwrap();
    restore_home(previous);

    // The same Cursor, installed alone.
    let previous = set_home(alone_home.path());
    let mut third = RecordingRunner::new().on_add(McpOutcome::Unsupported);
    let alone = provision::apply(
        &global,
        &alone_receipt,
        &[Cursor],
        &[],
        &provision::EngramSkills::Unknown,
        &mut third,
        &no_env(),
    )
    .unwrap();
    restore_home(previous);

    assert!(statuses(&covered, Cursor).is_empty(), "{covered:?}");
    assert_eq!(first.calls, vec!["add:lighthouse"], "Claude Code only");
    assert_eq!(second.calls, vec!["add:lighthouse"], "Cursor's own add");
    assert!(statuses(&uncovered, Cursor).contains(&ActionStatus::McpSkipped));
    assert_eq!(
        sorted_statuses(&uncovered, Cursor),
        sorted_statuses(&alone, Cursor)
    );
    let notices = |r: &provision::ApplyReport| -> Vec<String> {
        r.notices
            .iter()
            .filter(|n| n.contains("Cursor"))
            .cloned()
            .collect()
    };
    assert!(!notices(&uncovered).is_empty(), "{uncovered:?}");
    assert_eq!(notices(&uncovered), notices(&alone));
}

#[test]
fn the_session_fast_path_notices_a_delivery_change() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skill_and_command_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let both = [ClaudeCode, Cursor];
    let skill = home.path().join(".claude/skills/tide-tables/SKILL.md");
    let cursor_skill = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    let to_mcp = provision::session_notices(
        &global,
        &receipt,
        &both,
        &[ClaudeCode],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    let after_mcp = (skill.exists(), cursor_skill.is_file());
    let steady = provision::session_notices(
        &global,
        &receipt,
        &both,
        &[ClaudeCode],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    let back = provision::session_notices(
        &global,
        &receipt,
        &both,
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    let after_back = (skill.is_file(), cursor_skill.exists());
    restore_home(previous);

    assert!(!to_mcp.is_empty(), "the change ran apply");
    assert_eq!(after_mcp, (false, true));
    assert!(steady.is_empty(), "no change, no work: {steady:?}");
    assert!(!back.is_empty(), "the way back ran apply");
    assert_eq!(
        after_back,
        (true, false),
        "the skill returns, the Cursor copy goes"
    );
}

#[test]
fn status_reports_an_mcp_harness_without_skill_drift() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skill_and_command_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let both = [ClaudeCode, Cursor];

    let previous = set_home(home.path());
    provision::apply(
        &global,
        &receipt,
        &both,
        &[ClaudeCode],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap();
    let status = provision::status(
        &global,
        &receipt,
        &both,
        &[ClaudeCode],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    restore_home(previous);
    let status = status.unwrap();

    let claude = &status.harnesses[0];
    assert!(claude.skills_over_mcp);
    assert_eq!(claude.covered_by, None);
    assert_eq!((claude.drift, claude.orphaned), (0, 0));
    assert_eq!(claude.installed_files, 1, "the command only");
    let cursor = &status.harnesses[1];
    assert!(!cursor.skills_over_mcp);
    assert_eq!(cursor.covered_by, None);
    assert!(status.stranded.is_empty());
}

// --- pending: env-defined domains never nag ---------------------------------

/// An env-defined domain's `provision` field always reads back `None` (the
/// overlay re-inserts a fresh entry on every effective-config recompute), so
/// without the `env_domains` exclusion it would surface as pending forever
/// even though `allow`/`deny` both refuse it. Two undecided declaring
/// domains, one named in `env_domains`: only the other one is pending, in
/// both `status` and `apply`.
#[test]
fn env_defined_domain_never_appears_pending_while_a_plain_undecided_domain_still_does() {
    let env_dir = tempfile::tempdir().unwrap();
    write_manifest(env_dir.path(), "- skills: skills\n");
    write(env_dir.path(), "skills/tide-tables/SKILL.md", "tides\n");

    let plain_dir = tempfile::tempdir().unwrap();
    write_manifest(plain_dir.path(), "- skills: skills\n");
    write(plain_dir.path(), "skills/lookout/SKILL.md", "watch\n");

    let mut global = GlobalConfig::default();
    global
        .domains
        .insert("harbor-env".to_string(), DomainEntry::file(env_dir.path()));
    global
        .domains
        .insert("cove".to_string(), DomainEntry::file(plain_dir.path()));

    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt_path = receipt_dir.path().join("provisions.json");
    let env_domains: HashSet<&str> = HashSet::from(["harbor-env"]);

    let status = provision::status(
        &global,
        &receipt_path,
        &[],
        &[],
        &provision::EngramSkills::Unknown,
        &env_domains,
    )
    .unwrap();
    assert_eq!(
        status.pending.iter().map(|p| &p.domain).collect::<Vec<_>>(),
        vec!["cove"],
        "{:?}",
        status.pending
    );

    let report = provision::apply(
        &global,
        &receipt_path,
        &[],
        &[],
        &provision::EngramSkills::Unknown,
        &mut NoMcp,
        &env_domains,
    )
    .unwrap();
    assert_eq!(
        report.pending.iter().map(|p| &p.domain).collect::<Vec<_>>(),
        vec!["cove"],
        "{:?}",
        report.pending
    );
}

// --- any_domain_declares (end-to-end alongside apply/status) ----------------

#[test]
fn any_domain_declares_true_and_false_fixtures() {
    let declaring = tempfile::tempdir().unwrap();
    write_manifest(declaring.path(), "- skills: skills\n");
    let mut declares_global = GlobalConfig::default();
    declares_global
        .domains
        .insert("harbor".to_string(), DomainEntry::file(declaring.path()));
    assert!(provision::any_domain_declares(&declares_global));

    let unreadable = tempfile::tempdir().unwrap();
    // No MANIFEST.md at all: unreadable.
    let mut plain_global = GlobalConfig::default();
    plain_global
        .domains
        .insert("empty".to_string(), DomainEntry::file(unreadable.path()));
    plain_global
        .domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    assert!(!provision::any_domain_declares(&plain_global));
}

// --- a pick of single artifacts and the optional mark --------------------------

mod select;

// --- two domains with a skill of the same name -----------------------------------

mod skill_clash;

// --- a domain held as installed (a connected source's) -------------------------

mod held;

// --- skill engrams as files ------------------------------------------------------

use crystalline_core::served_skill::{
    ServedSkill, SkillFile, SkillOrigin, skill_prefix_for_domain,
};

const RELEASE_MD: &str = "---\nname: release-checks\ndescription: Checks a release.\nmetadata:\n  version: 1.2.0\n---\n\nRun the checks.\n";
const CHECK_SH: &str = "#!/bin/sh\necho checking\n";
const NOTES: &str = "Plain notes.\n";

fn hex(bytes: &[u8]) -> String {
    provision::sha256_hex(bytes)
}

/// The `release-checks` skill engram of `domain` as the daemon serves it,
/// with its bytes (`with_bytes`) or by its digests alone.
fn release_checks(domain: &str, md: &str, with_bytes: bool) -> ServedSkill {
    let file = |path: &str, body: &str| SkillFile {
        path: path.to_string(),
        bytes: if with_bytes {
            body.as_bytes().to_vec()
        } else {
            Vec::new()
        },
        sha256: Some(format!("sha256:{}", hex(body.as_bytes()))),
    };
    ServedSkill {
        prefix: skill_prefix_for_domain(domain),
        name: "release-checks".to_string(),
        description: "Checks a release.".to_string(),
        origin: SkillOrigin::Engram {
            domain: domain.to_string(),
            permalink: "skills/release-checks".to_string(),
            version: "1.2.0".to_string(),
        },
        files: vec![
            file("SKILL.md", md),
            file("notes.txt", NOTES),
            file("scripts/check.sh", CHECK_SH),
        ],
    }
}

fn known(skills: Vec<ServedSkill>) -> provision::EngramSkills {
    provision::EngramSkills::Known(skills)
}

fn apply_with(
    global: &GlobalConfig,
    receipt: &Path,
    harnesses: &[HarnessKind],
    over_mcp: &[HarnessKind],
    engrams: &provision::EngramSkills,
) -> provision::ApplyReport {
    provision::apply(
        global,
        receipt,
        harnesses,
        over_mcp,
        engrams,
        &mut NoMcp,
        &no_env(),
    )
    .unwrap()
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_files_harness_gets_skill_engrams_copied() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let skill = home.path().join(".agents/skills/release-checks");

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let md = std::fs::read_to_string(skill.join("SKILL.md")).ok();
    let script = std::fs::read_to_string(skill.join("scripts/check.sh")).ok();
    let (script_mode, notes_mode) = (
        mode(&skill.join("scripts/check.sh")),
        mode(&skill.join("notes.txt")),
    );
    let folder_skill = home
        .path()
        .join(".agents/skills/tide-tables/SKILL.md")
        .is_file();
    restore_home(previous);

    assert_eq!(md.as_deref(), Some(RELEASE_MD));
    assert_eq!(script.as_deref(), Some(CHECK_SH));
    assert_eq!(script_mode, 0o755);
    assert_eq!(notes_mode & 0o111, 0, "notes.txt is not executable");
    assert!(folder_skill, "the folder skill is copied as before");
    let state = provision::load(&receipt).unwrap();
    let row = &state.harnesses["codex"].files["skills/release-checks/SKILL.md"];
    assert_eq!(row.domain, "harbor");
    assert_eq!(row.sha256, hex(RELEASE_MD.as_bytes()));
    assert_eq!(state.engram_skills["harbor"].len(), 3);
}

#[test]
fn a_virtual_domain_skill_engram_is_copied_like_any_other() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut entry = DomainEntry::virtual_domain();
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("ledger", entry);
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    let report = apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("ledger", RELEASE_MD, true)]),
    );
    let md =
        std::fs::read_to_string(home.path().join(".agents/skills/release-checks/SKILL.md")).ok();
    restore_home(previous);

    assert_eq!(md.as_deref(), Some(RELEASE_MD));
    assert!(
        !report.notices.iter().any(|n| n.contains("virtual")),
        "a virtual domain with skill engrams has something to provision: {:?}",
        report.notices
    );
    let state = provision::load(&receipt).unwrap();
    let row = &state.harnesses["codex"].files["skills/release-checks/scripts/check.sh"];
    assert_eq!(row.domain, "ledger");
}

#[test]
fn without_a_daemon_existing_copies_stay() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let skill = home.path().join(".agents/skills/release-checks");
    let folder_copy = home.path().join(".agents/skills/tide-tables/SKILL.md");

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let rows_before = provision::load(&receipt).unwrap().harnesses["codex"]
        .files
        .clone();
    write(
        dir.path(),
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\n---\n\nReads the tides, now with charts.\n",
    );
    let notices = provision::session_notices(
        &global,
        &receipt,
        &[Codex],
        &[],
        &provision::EngramSkills::Unknown,
        &no_env(),
    );
    let md = std::fs::read_to_string(skill.join("SKILL.md")).ok();
    let script = skill.join("scripts/check.sh").is_file();
    let folder = std::fs::read_to_string(&folder_copy).unwrap_or_default();
    restore_home(previous);

    assert_eq!(md.as_deref(), Some(RELEASE_MD), "the copy stays");
    assert!(script);
    assert!(
        folder.contains("now with charts"),
        "the folder skill change lands"
    );
    assert!(
        notices
            .iter()
            .any(|n| n
                == "Skill engrams were not updated. They could not be read from a running Crystalline server."),
        "{notices:?}"
    );
    let state = provision::load(&receipt).unwrap();
    for (key, row) in rows_before
        .iter()
        .filter(|(k, _)| k.contains("release-checks"))
    {
        assert_eq!(
            state.harnesses["codex"].files.get(key),
            Some(row),
            "{key} kept"
        );
    }
    assert_eq!(
        state.engram_skills["harbor"].len(),
        3,
        "the listing record stays"
    );
}

#[test]
fn an_mcp_harness_gets_no_skill_engram_files() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[ClaudeCode],
        &[ClaudeCode],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let copied = home.path().join(".claude/skills/release-checks").exists();
    restore_home(previous);

    assert!(!copied);
    let state = provision::load(&receipt).unwrap();
    assert!(state.harnesses["claude-code"].files.is_empty());
}

#[test]
fn a_skill_engram_change_wakes_the_fast_path() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let md_copy = home.path().join(".agents/skills/release-checks/SKILL.md");
    let changed = RELEASE_MD.replace("Run the checks.", "Run every check.");

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let session = |engrams: &provision::EngramSkills| {
        provision::session_notices(&global, &receipt, &[Codex], &[], engrams, &no_env())
    };
    let same = session(&known(vec![release_checks("harbor", RELEASE_MD, false)]));
    let moved = session(&known(vec![release_checks("harbor", &changed, true)]));
    let after = std::fs::read_to_string(&md_copy).ok();
    let again = session(&known(vec![release_checks("harbor", &changed, false)]));
    restore_home(previous);

    assert!(same.is_empty(), "same digests, no work: {same:?}");
    assert!(!moved.is_empty(), "a new digest runs apply");
    assert_eq!(after.as_deref(), Some(changed.as_str()));
    assert!(again.is_empty(), "settled again: {again:?}");
}

#[test]
fn a_skill_engram_that_leaves_the_list_is_retired() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let skill = home.path().join(".agents/skills/release-checks");

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    std::fs::write(skill.join("notes.txt"), "my own notes\n").unwrap();
    apply_with(&global, &receipt, &[Codex], &[], &known(Vec::new()));
    let md_left = skill.join("SKILL.md").exists();
    let backup = std::fs::read_to_string(skill.join("notes.txt.bak")).ok();
    let notes_left = skill.join("notes.txt").exists();
    restore_home(previous);

    assert!(!md_left, "a clean copy is removed");
    assert!(!notes_left);
    assert_eq!(backup.as_deref(), Some("my own notes\n"), "an edit is kept");
    let state = provision::load(&receipt).unwrap();
    assert!(
        state.harnesses["codex"]
            .files
            .keys()
            .all(|k| !k.contains("release-checks"))
    );
    assert!(state.engram_skills.is_empty());
}

#[test]
fn a_skill_engram_wins_its_name_over_a_folder_skill_of_its_domain() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (dir, global) = skills_only_domain();
    write(
        dir.path(),
        "skills/release-checks/SKILL.md",
        "---\nname: release-checks\n---\n\nThe folder one.\n",
    );
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    let report = apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let md =
        std::fs::read_to_string(home.path().join(".agents/skills/release-checks/SKILL.md")).ok();
    restore_home(previous);

    assert_eq!(md.as_deref(), Some(RELEASE_MD));
    assert!(
        report.notices.iter().any(|n| n.contains("`harbor`")
            && n.contains("`release-checks`")
            && n.contains("folder skill")),
        "{:?}",
        report.notices
    );
}

#[test]
fn skill_engram_bytes_are_asked_for_only_when_a_copy_needs_them() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let digests = vec![release_checks("harbor", RELEASE_MD, false)];
    let wanted = vec![("harbor".to_string(), "release-checks".to_string())];

    let previous = set_home(home.path());
    let first = provision::engram_skills_to_fetch(&global, &receipt, &[Codex], &[], &digests, true);
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let settled =
        provision::engram_skills_to_fetch(&global, &receipt, &[Codex], &[], &digests, true);
    let over_mcp =
        provision::engram_skills_to_fetch(&global, &receipt, &[Codex], &[Codex], &digests, true);
    let new_harness = provision::engram_skills_to_fetch(
        &global,
        &receipt,
        &[ClaudeCode, Codex],
        &[],
        &digests,
        true,
    );
    let changed = provision::engram_skills_to_fetch(
        &global,
        &receipt,
        &[Codex],
        &[],
        &[release_checks(
            "harbor",
            "---\nname: release-checks\n---\n",
            false,
        )],
        false,
    );
    std::fs::remove_file(home.path().join(".agents/skills/release-checks/notes.txt")).unwrap();
    let missing =
        provision::engram_skills_to_fetch(&global, &receipt, &[Codex], &[], &digests, true);
    let missing_at_start =
        provision::engram_skills_to_fetch(&global, &receipt, &[Codex], &[], &digests, false);
    restore_home(previous);

    assert_eq!(first, wanted, "nothing copied yet");
    assert!(settled.is_empty(), "{settled:?}");
    assert!(over_mcp.is_empty(), "no writer, no bytes");
    assert_eq!(new_harness, wanted, "Claude Code has no copy yet");
    assert_eq!(changed, wanted);
    assert_eq!(
        missing, wanted,
        "an explicit apply writes a deleted copy again"
    );
    assert!(
        missing_at_start.is_empty(),
        "a session start does not look at the copies: {missing_at_start:?}"
    );
}

#[test]
fn a_digest_only_file_is_never_written_empty() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let skill = home.path().join(".agents/skills/release-checks");

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, false)]),
    );
    let written = skill.exists();
    let next = provision::engram_skills_to_fetch(
        &global,
        &receipt,
        &[Codex],
        &[],
        &[release_checks("harbor", RELEASE_MD, false)],
        false,
    );
    restore_home(previous);

    assert!(!written, "no bytes, no file");
    assert_eq!(next.len(), 1, "the next start asks for the bytes");
    let state = provision::load(&receipt).unwrap();
    assert!(
        state.engram_skills.is_empty(),
        "an unwritten skill is not recorded as copied, so the fast path wakes again"
    );
}

/// A listing that carried a new digest without its bytes leaves the copy as
/// it was, and the copy is still known as a skill engram's: an apply without
/// a daemon keeps it, and the next start with a daemon asks for the bytes.
#[test]
fn a_copy_whose_new_bytes_did_not_arrive_stays_without_a_daemon() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut entry = DomainEntry::virtual_domain();
    entry.provision = Some(crystalline_core::config::Provision::all());
    let global = config_with("ledger", entry);
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let md_copy = home.path().join(".agents/skills/release-checks/SKILL.md");
    let changed = RELEASE_MD.replace("Run the checks.", "Run every check.");
    let v2 = || vec![release_checks("ledger", &changed, false)];

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("ledger", RELEASE_MD, true)]),
    );
    apply_with(&global, &receipt, &[Codex], &[], &known(v2()));
    let after_v2 = std::fs::read_to_string(&md_copy).ok();
    let wanted = provision::engram_skills_to_fetch(&global, &receipt, &[Codex], &[], &v2(), false);
    let report = apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &provision::EngramSkills::Unknown,
    );
    let after_unknown = std::fs::read_to_string(&md_copy).ok();
    restore_home(previous);

    assert_eq!(after_v2.as_deref(), Some(RELEASE_MD), "no bytes, no write");
    assert_eq!(
        wanted,
        [("ledger".to_string(), "release-checks".to_string())],
        "the next start asks for the bytes"
    );
    assert_eq!(after_unknown.as_deref(), Some(RELEASE_MD), "the copy stays");
    assert!(
        !report
            .harnesses
            .iter()
            .flat_map(|(_, a)| a)
            .any(|a| a.status == ActionStatus::Removed),
        "{:?}",
        report.harnesses
    );
    let state = provision::load(&receipt).unwrap();
    assert!(
        state.harnesses["codex"]
            .files
            .contains_key("skills/release-checks/SKILL.md")
    );
}

/// Cursor holds skill engram copies and Claude Code arrives, which covers
/// Cursor. Without a daemon Cursor keeps its copies, and that alone does not
/// wake the fast path at every start.
#[test]
fn a_covered_harness_keeps_its_skill_engram_copies_quietly_without_a_daemon() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Cursor],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let session = || {
        provision::session_notices(
            &global,
            &receipt,
            &[ClaudeCode, Cursor],
            &[],
            &provision::EngramSkills::Unknown,
            &no_env(),
        )
    };
    let first = session();
    let second = session();
    restore_home(previous);

    assert!(!first.is_empty(), "Claude Code is new: {first:?}");
    assert!(second.is_empty(), "nothing else to do: {second:?}");
    let state = provision::load(&receipt).unwrap();
    assert!(
        state.harnesses["cursor"]
            .files
            .contains_key("skills/release-checks/SKILL.md"),
        "Cursor keeps its copy"
    );
}

/// A person's own file where a copy would go keeps the copy out. The next
/// session start asks for no bytes: an explicit apply settles it and says so.
#[test]
fn a_foreign_file_in_the_way_asks_for_no_bytes_at_the_next_start() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let own = home.path().join(".agents/skills/release-checks/SKILL.md");
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::write(&own, "my own\n").unwrap();
    let digests = || vec![release_checks("harbor", RELEASE_MD, false)];

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let at_start =
        provision::engram_skills_to_fetch(&global, &receipt, &[Codex], &[], &digests(), false);
    let notices = provision::session_notices(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(digests()),
        &no_env(),
    );
    let explicit =
        provision::engram_skills_to_fetch(&global, &receipt, &[Codex], &[], &digests(), true);
    let mine = std::fs::read_to_string(&own).unwrap();
    restore_home(previous);

    assert!(at_start.is_empty(), "no bytes round trip: {at_start:?}");
    assert!(notices.is_empty(), "no work: {notices:?}");
    assert_eq!(explicit.len(), 1, "an explicit apply looks again");
    assert_eq!(mine, "my own\n");
}

/// A copy that already holds the right bytes but lost its executable bit
/// gets it back without a rewrite.
#[test]
fn an_unchanged_copy_gets_its_executable_bit() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let script = home
        .path()
        .join(".agents/skills/release-checks/scripts/check.sh");

    let previous = set_home(home.path());
    let listing = || known(vec![release_checks("harbor", RELEASE_MD, true)]);
    apply_with(&global, &receipt, &[Codex], &[], &listing());
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
    apply_with(&global, &receipt, &[Codex], &[], &listing());
    let after = mode(&script);
    restore_home(previous);

    assert_eq!(after, 0o755);
}

/// A session start asks the daemon for skill engrams only when a harness
/// writes skill files and a domain decided to provision, or copies are
/// recorded that a listing may have to retire.
#[test]
fn skill_engrams_are_asked_for_only_when_a_copy_could_change() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let mut undecided = global.clone();
    for entry in undecided.domains.values_mut() {
        entry.provision = None;
    }
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");

    let previous = set_home(home.path());
    let wants = |g: &GlobalConfig, h: &[HarnessKind], mcp: &[HarnessKind]| {
        provision::wants_engram_skills(g, &receipt, h, mcp)
    };
    let over_mcp_only = wants(&global, &[ClaudeCode], &[ClaudeCode]);
    let no_decision = wants(&undecided, &[Codex], &[]);
    let decided = wants(&global, &[Codex], &[]);
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let copies_recorded = wants(&undecided, &[Codex], &[]);
    restore_home(previous);

    assert!(!over_mcp_only, "no harness writes skill files");
    assert!(!no_decision, "nothing decided, nothing copied");
    assert!(decided);
    assert!(copies_recorded, "recorded copies may have to retire");
}

/// The bytes of every skill `fetch` names, the digests of the rest: what a
/// session start with a daemon hands to `session_notices`.
fn with_bytes_for(fetch: &[(String, String)], md: &str) -> provision::EngramSkills {
    let wanted = fetch.iter().any(|(_, n)| n == "release-checks");
    known(vec![release_checks("harbor", md, wanted)])
}

/// A harness that starts writing skill files at a start without a daemon
/// (newly installed, or Claude Code back from mcp) gets no copy then, and
/// gets it at the next start that has a daemon, with digests unchanged.
#[test]
fn a_harness_that_starts_writing_skills_without_a_daemon_gets_copies_at_the_next_start() {
    for before_over_mcp in [None, Some(vec![ClaudeCode])] {
        let _guard = HOME_LOCK.lock().unwrap();
        let home = tempfile::tempdir().unwrap();
        let (_dir, global) = skills_only_domain();
        let receipt_dir = tempfile::tempdir().unwrap();
        let receipt = receipt_dir.path().join("provisions.json");
        let copy = home.path().join(".claude/skills/release-checks/SKILL.md");
        let digests = || vec![release_checks("harbor", RELEASE_MD, false)];

        let previous = set_home(home.path());
        let (before, mcp) = match &before_over_mcp {
            None => (vec![Codex], vec![]),
            Some(mcp) => (vec![ClaudeCode, Codex], mcp.clone()),
        };
        apply_with(
            &global,
            &receipt,
            &before,
            &mcp,
            &known(vec![release_checks("harbor", RELEASE_MD, true)]),
        );
        let both = [ClaudeCode, Codex];
        provision::session_notices(
            &global,
            &receipt,
            &both,
            &[],
            &provision::EngramSkills::Unknown,
            &no_env(),
        );
        let without_daemon = copy.is_file();
        let fetch =
            provision::engram_skills_to_fetch(&global, &receipt, &both, &[], &digests(), false);
        provision::session_notices(
            &global,
            &receipt,
            &both,
            &[],
            &with_bytes_for(&fetch, RELEASE_MD),
            &no_env(),
        );
        let with_daemon = std::fs::read_to_string(&copy).ok();
        restore_home(previous);

        assert!(!without_daemon, "{before_over_mcp:?}: no bytes, no copy");
        assert_eq!(fetch.len(), 1, "{before_over_mcp:?}: the start asks");
        assert_eq!(
            with_daemon.as_deref(),
            Some(RELEASE_MD),
            "{before_over_mcp:?}: the copy arrives"
        );
    }
}

/// The first start of a new files harness with a daemon running copies the
/// skill engrams at once.
#[test]
fn a_new_files_harness_gets_copies_at_its_first_start_with_a_daemon() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let copy = home.path().join(".claude/skills/release-checks/SKILL.md");

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    let both = [ClaudeCode, Codex];
    let fetch = provision::engram_skills_to_fetch(
        &global,
        &receipt,
        &both,
        &[],
        &[release_checks("harbor", RELEASE_MD, false)],
        false,
    );
    provision::session_notices(
        &global,
        &receipt,
        &both,
        &[],
        &with_bytes_for(&fetch, RELEASE_MD),
        &no_env(),
    );
    let copied = std::fs::read_to_string(&copy).ok();
    restore_home(previous);

    assert_eq!(copied.as_deref(), Some(RELEASE_MD));
}

/// A skill engram deleted while its new bytes had not arrived yet leaves
/// the listing: the next start sees it and retires the old copy.
#[test]
fn a_skill_deleted_while_unsettled_is_retired_at_the_next_start() {
    let _guard = HOME_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_dir, global) = skills_only_domain();
    let receipt_dir = tempfile::tempdir().unwrap();
    let receipt = receipt_dir.path().join("provisions.json");
    let copy = home.path().join(".agents/skills/release-checks/SKILL.md");
    let changed = RELEASE_MD.replace("Run the checks.", "Run every check.");

    let previous = set_home(home.path());
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", RELEASE_MD, true)]),
    );
    apply_with(
        &global,
        &receipt,
        &[Codex],
        &[],
        &known(vec![release_checks("harbor", &changed, false)]),
    );
    let notices =
        provision::session_notices(&global, &receipt, &[Codex], &[], &known(vec![]), &no_env());
    let left = copy.exists();
    restore_home(previous);

    assert!(!left, "retired: {notices:?}");
    let state = provision::load(&receipt).unwrap();
    assert!(state.engram_copies.is_empty());
}

// --- the MANIFEST's default (`provisioning: allow`) -----------------------------

/// Write `value` as the `provisioning` key of the MANIFEST at `dir`, or take
/// the key out.
fn set_provisioning(dir: &Path, value: Option<&str>) {
    let path = dir.join("MANIFEST.md");
    let text: String = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("provisioning:"))
        .map(|line| format!("{line}\n"))
        .collect();
    let key = value
        .map(|v| format!("type: manifest\nprovisioning: {v}\n"))
        .unwrap_or_else(|| "type: manifest\n".to_string());
    std::fs::write(&path, text.replacen("type: manifest\n", &key, 1)).unwrap();
}

/// The harbor domain with an optional skill and an optional MCP server beside
/// the rest, and `provisioning: allow` in its MANIFEST.
fn write_default_harbor(dir: &Path) {
    write_harbor(dir);
    write(
        dir,
        "skills/storm-warnings/SKILL.md",
        "---\nname: storm-warnings\nmetadata:\n  provision: optional\n---\n\nReads storm warnings.\n",
    );
    write(
        dir,
        "mcps/buoy.json",
        r#"{"name": "buoy", "metadata": {"provision": "optional"}, "server": {"command": "buoy-mcp"}}"#,
    );
    set_provisioning(dir, Some("allow"));
}

/// One machine: a scratch `HOME`, a receipt file and Claude Code.
struct Machine {
    home: tempfile::TempDir,
    receipts: tempfile::TempDir,
}

impl Machine {
    fn new() -> Machine {
        Machine {
            home: tempfile::tempdir().unwrap(),
            receipts: tempfile::tempdir().unwrap(),
        }
    }

    fn receipt_path(&self) -> std::path::PathBuf {
        self.receipts.path().join("provisions.json")
    }

    fn receipt(&self) -> provision::ProvisionReceipt {
        provision::receipt::load(&self.receipt_path()).unwrap()
    }

    fn apply(&self, global: &GlobalConfig, mcp: &mut dyn McpRunner) -> provision::ApplyReport {
        let previous = set_home(self.home.path());
        let report = provision::apply(
            global,
            &self.receipt_path(),
            &[HarnessKind::ClaudeCode],
            &[],
            &provision::EngramSkills::Unknown,
            mcp,
            &no_env(),
        );
        restore_home(previous);
        report.unwrap()
    }

    fn session_with(&self, global: &GlobalConfig, env: &HashSet<&str>) -> Vec<String> {
        let previous = set_home(self.home.path());
        let notices = provision::session_notices(
            global,
            &self.receipt_path(),
            &[HarnessKind::ClaudeCode],
            &[],
            &provision::EngramSkills::Unknown,
            env,
        );
        restore_home(previous);
        notices
    }

    fn session(&self, global: &GlobalConfig) -> Vec<String> {
        self.session_with(global, &no_env())
    }

    fn has(&self, rel: &str) -> bool {
        self.home.path().join(".claude").join(rel).exists()
    }
}

#[test]
fn a_manifest_that_allows_installs_exactly_what_an_allow_installs() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let undecided = config_with("harbor", DomainEntry::file(dir.path()));
    let mut entry = DomainEntry::file(dir.path());
    entry.provision = Some(crystalline_core::config::Provision::all());
    let allowed = config_with("harbor", entry);

    let (by_default, by_person) = (Machine::new(), Machine::new());
    let mut default_mcp = RecordingRunner::new();
    let mut person_mcp = RecordingRunner::new();
    let report = by_default.apply(&undecided, &mut default_mcp);
    by_person.apply(&allowed, &mut person_mcp);

    assert_eq!(default_mcp.calls, vec!["add:lighthouse"]);
    assert_eq!(default_mcp.calls, person_mcp.calls);
    assert!(report.pending.is_empty(), "{:?}", report.pending);
    for rel in [
        "skills/tide-tables/SKILL.md",
        "commands/charts/plot-route.md",
        "agents/quartermaster.md",
    ] {
        assert!(by_default.has(rel) && by_person.has(rel), "{rel}");
    }
    assert!(
        !by_default.has("skills/storm-warnings/SKILL.md"),
        "optional"
    );
    let state = |m: &Machine| serde_json::to_value(&m.receipt().harnesses).unwrap();
    assert_eq!(state(&by_default), state(&by_person));
}

#[test]
fn a_session_start_on_the_default_installs_files_and_registers_no_mcp_server() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let global = config_with("harbor", DomainEntry::file(dir.path()));
    let machine = Machine::new();

    let notices = machine.session(&global);
    assert!(machine.has("skills/tide-tables/SKILL.md"));
    assert!(machine.has("commands/charts/plot-route.md"));
    assert!(machine.has("agents/quartermaster.md"));
    assert!(
        machine.receipt().harnesses["claude-code"].mcps.is_empty(),
        "no MCP server is registered by a session start"
    );
    assert!(
        notices
            .iter()
            .any(|n| n.contains("MCP server changes are waiting")),
        "{notices:?}"
    );

    let mut runner = RecordingRunner::new();
    machine.apply(&global, &mut runner);
    assert_eq!(
        runner.calls,
        vec!["add:lighthouse"],
        "the explicit run does"
    );
}

#[test]
fn the_default_is_told_once_with_every_kind_and_the_way_out() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let global = config_with("harbor", DomainEntry::file(dir.path()));
    let machine = Machine::new();

    let told = |notices: &[String]| -> Vec<String> {
        notices
            .iter()
            .filter(|n| n.contains("provisioning: allow"))
            .cloned()
            .collect()
    };
    let first = told(&machine.session(&global));
    assert_eq!(
        first,
        vec![
            "The `harbor` domain allows what it ships for everybody who made no decision (`provisioning: allow` in its MANIFEST). It brings `skills/tide-tables`, `commands/charts/plot-route`, `agents/quartermaster`. It also ships MCP servers, which `crystalline provision` registers in your harnesses: `mcps/lighthouse`. To leave one out, run `crystalline provision skip harbor <kind>/<name>`. To take none, run `crystalline provision deny harbor`."
                .to_string()
        ]
    );
    // Another reconcile for another reason does not say it again.
    write(dir.path(), "commands/anchor.md", "Drop the anchor.\n");
    let again = machine.session(&global);
    assert!(machine.has("commands/anchor.md"));
    assert!(told(&again).is_empty(), "{again:?}");
    assert!(told(&machine.apply(&global, &mut RecordingRunner::new()).notices).is_empty());
}

#[test]
fn a_long_default_is_told_short_but_names_every_kind_and_every_mcp_server() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    for n in 0..12 {
        write(dir.path(), &format!("commands/c{n:02}.md"), "Go.\n");
        write(
            dir.path(),
            &format!("mcps/m{n:02}.json"),
            &format!(r#"{{"name": "m{n:02}", "server": {{"command": "m"}}}}"#),
        );
    }
    let global = config_with("harbor", DomainEntry::file(dir.path()));
    let notices = Machine::new().session(&global);
    let told = notices
        .iter()
        .find(|n| n.contains("provisioning: allow"))
        .expect("told");
    assert!(
        told.contains("`commands/c07`, 5 more commands, `agents/quartermaster`."),
        "{told}"
    );
    for n in 0..12 {
        assert!(told.contains(&format!("`mcps/m{n:02}`")), "{told}");
    }
}

#[test]
fn a_default_with_nothing_to_install_says_nothing_until_something_arrives() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_manifest(dir.path(), "- skills: skills\n");
    set_provisioning(dir.path(), Some("allow"));
    let global = config_with("harbor", DomainEntry::file(dir.path()));
    let machine = Machine::new();
    assert_eq!(machine.session(&global), Vec::<String>::new());
    write(
        dir.path(),
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\n---\n\nTides.\n",
    );
    let notices = machine.session(&global);
    assert!(
        notices.iter().any(|n| n.contains("`skills/tide-tables`")),
        "{notices:?}"
    );
}

/// Also when it is the only domain that installed anything, where nothing is
/// opted in any more at the next start.
#[test]
fn a_manifest_that_stops_allowing_takes_back_what_it_brought() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let global = config_with("harbor", DomainEntry::file(dir.path()));
    let machine = Machine::new();
    machine.apply(&global, &mut RecordingRunner::new());
    assert!(machine.has("skills/tide-tables/SKILL.md"));

    set_provisioning(dir.path(), Some("ask"));
    let notices = machine.session(&global);
    assert!(!machine.has("skills/tide-tables/SKILL.md"));
    assert!(!machine.has("commands/charts/plot-route.md"));
    assert!(
        notices.iter().any(|n| n.contains("has no decision yet")),
        "the domain asks again: {notices:?}"
    );
    // The server stays until an explicit run, and each start says so.
    assert!(
        machine
            .session(&global)
            .iter()
            .any(|n| n.contains("MCP server changes are waiting"))
    );
    let mut runner = RecordingRunner::new();
    machine.apply(&global, &mut runner);
    assert_eq!(runner.calls, vec!["remove:lighthouse"]);
    assert!(
        !machine
            .session(&global)
            .iter()
            .any(|n| n.contains("MCP server changes are waiting"))
    );

    assert!(machine.receipt().default_told.is_empty());

    // The next default is a new one: it installs again, and says so again.
    set_provisioning(dir.path(), Some("allow"));
    let notices = machine.session(&global);
    assert!(machine.has("skills/tide-tables/SKILL.md"));
    assert!(
        notices.iter().any(|n| n.contains("provisioning: allow")),
        "{notices:?}"
    );
}

#[test]
fn a_persons_deny_survives_every_turn_of_the_key() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let mut entry = DomainEntry::file(dir.path());
    entry.provision = Some(crystalline_core::config::Provision::Deny);
    let global = config_with("harbor", entry);
    let machine = Machine::new();
    for value in [Some("allow"), Some("ask"), None, Some("allow")] {
        set_provisioning(dir.path(), value);
        assert_eq!(machine.session(&global), Vec::<String>::new(), "{value:?}");
        let report = machine.apply(&global, &mut NoMcp);
        assert!(report.notices.is_empty() && report.pending.is_empty());
        assert!(!machine.has("skills/tide-tables/SKILL.md"), "{value:?}");
    }
}

/// Jordi's rule for this key: a MANIFEST that does not name it changes
/// nothing.
#[test]
fn a_manifest_without_the_key_still_waits_for_a_decision() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let global = config_with("harbor", DomainEntry::file(dir.path()));
    for value in [None, Some("ask"), Some("force")] {
        set_provisioning(dir.path(), value);
        let machine = Machine::new();
        let notices = machine.session(&global);
        assert_eq!(notices.len(), 1, "{value:?}: {notices:?}");
        assert!(
            notices[0].starts_with(
                "[crystalline] The `harbor` domain ships artifacts to provision (skills: 2, commands: 1, agents: 1, mcps: 2) but has no decision yet"
            ),
            "{notices:?}"
        );
        assert!(!machine.has("skills/tide-tables/SKILL.md"));
        assert!(!machine.receipt_path().exists(), "{value:?}");
        let report = machine.apply(&global, &mut NoMcp);
        assert_eq!(report.pending.len(), 1);
        assert!(report.notices.is_empty(), "{:?}", report.notices);
        assert!(
            !std::fs::read_to_string(machine.receipt_path())
                .unwrap()
                .contains("default_told"),
            "the receipt keeps its shape"
        );
    }
}

#[test]
fn status_calls_a_domain_on_its_default_default_and_not_pending() {
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let mut global = config_with("harbor", DomainEntry::file(dir.path()));
    let mut virtual_entry = DomainEntry::virtual_domain();
    virtual_entry.path = Some(dir.path().to_path_buf());
    global.domains.insert("cloud".to_string(), virtual_entry);
    let receipts = tempfile::tempdir().unwrap();
    let receipt = receipts.path().join("provisions.json");
    let unknown = provision::EngramSkills::Unknown;
    let report = provision::status(&global, &receipt, &[], &[], &unknown, &no_env()).unwrap();
    let harbor = &report.domains[0];
    assert_eq!(harbor.domain, "harbor");
    assert_eq!(harbor.decision, Decision::Default);
    assert_eq!(harbor.selection, None);
    let on: Vec<&str> = harbor
        .artifacts
        .iter()
        .filter(|a| a.on)
        .map(|a| a.key.as_str())
        .collect();
    assert_eq!(
        on,
        [
            "skills/tide-tables",
            "commands/charts/plot-route",
            "agents/quartermaster",
            "mcps/lighthouse"
        ]
    );
    assert!(report.pending.is_empty());
    assert_eq!(report.domains[1].decision, Decision::Undecided, "virtual");
    assert!(report.virtual_with_decision.is_empty());

    // A holder nobody decides for gets nothing, whatever the MANIFEST says.
    let nobody = provision::status_among(
        &global,
        &std::collections::HashMap::new(),
        &receipt,
        &[],
        &[],
        &unknown,
        &no_env(),
    )
    .unwrap();
    assert_eq!(nobody.domains[0].decision, Decision::Undecided);
    assert!(nobody.domains[0].artifacts.iter().all(|a| !a.on));
}

#[test]
fn a_domain_from_the_environment_runs_on_its_default_too() {
    let _guard = HOME_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let global = config_with("harbor", DomainEntry::file(dir.path()));
    let machine = Machine::new();
    let notices = machine.session_with(&global, &HashSet::from(["harbor"]));
    assert!(machine.has("skills/tide-tables/SKILL.md"));
    let told = notices
        .iter()
        .find(|n| n.contains("provisioning: allow"))
        .expect("told");
    assert!(
        told.ends_with("An environment variable defines this domain, so this machine cannot keep a decision of its own about it."),
        "{told}"
    );
    assert!(!told.contains("provision skip"), "{told}");
}

#[test]
fn a_default_alone_asks_nobody_to_install_a_harness() {
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let global = config_with("harbor", DomainEntry::file(dir.path()));
    let machine = Machine::new();
    let unknown = provision::EngramSkills::Unknown;
    let notices = provision::session_notices(
        &global,
        &machine.receipt_path(),
        &[],
        &[],
        &unknown,
        &no_env(),
    );
    assert_eq!(notices, Vec::<String>::new());
    assert!(!machine.receipt_path().exists());
}

/// The notice names skill engrams, which only a running server lists, so an
/// untold default asks for the listing even where every harness reads its
/// skills over MCP. Once told, it does not ask again.
#[test]
fn an_untold_default_asks_for_the_skill_engrams_once() {
    let dir = tempfile::tempdir().unwrap();
    write_default_harbor(dir.path());
    let global = config_with("harbor", DomainEntry::file(dir.path()));
    let machine = Machine::new();
    let claude = [HarnessKind::ClaudeCode];
    let wants =
        || provision::wants_engram_skills(&global, &machine.receipt_path(), &claude, &claude);
    assert!(wants());
    let mut receipt = provision::ProvisionReceipt::default();
    receipt.default_told.insert("harbor".to_string());
    provision::receipt::save(&machine.receipt_path(), &receipt).unwrap();
    assert!(!wants());
    assert!(
        provision::wants_engram_skills(&global, &machine.receipt_path(), &claude, &[]),
        "a harness that writes skill files asks, as for an allowed domain"
    );
}
