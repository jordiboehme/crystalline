//! Integration tests for `crystalline provision` / `provision status` /
//! `provision allow` / `provision deny`, spawning the real `crystalline`
//! binary.
//!
//! Mirrors `crates/cli/tests/setup/install.rs`'s isolation technique: `HOME` and
//! the XDG base directories are redirected per child with `assert_cmd`'s
//! `.env`, and a tiny shell shim stands in for the `claude` CLI, logging the
//! arguments it was called with. Provisioning targets a harness's config
//! directory directly (never the index or a daemon), so every test here
//! seeds a fake `installs.json` marking claude-code onboarded rather than
//! running a real `crystalline install`.
//!
//! Unix-only: the isolation and the shim are the same as `install.rs`'s.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::{Value, json};

fn bin() -> Command {
    crate::common::crystalline()
}

/// Isolate into `home` (`crate::common::isolate`: `HOME`, the XDG base
/// directories under it, no `ANTHROPIC_BASE_URL` or `COPILOT_HOME`) and
/// point `PATH` at `bin_dir` alone.
fn provision_cmd(home: &Path, bin_dir: &Path) -> Command {
    let mut cmd = bin();
    crate::common::isolate(&mut cmd, home);
    cmd.env("PATH", bin_dir);
    cmd
}

/// Create an executable `claude` shim in `bin_dir` that appends its
/// arguments to `log` and always exits 0 - provisioning's `SystemMcpRunner`
/// never probes with `mcp get` first, unlike `install`.
fn write_shim(bin_dir: &Path, name: &str, log: &Path) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
        log.display()
    );
    let path = bin_dir.join(name);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Read the shim's argument log, or an empty string when it was never called.
fn read_log(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

/// Write a claude-code install receipt at the isolated home's state
/// directory, marking it onboarded at user scope, so `provision` treats it
/// as an installed harness without a real `crystalline install` run.
fn write_install_receipt(home: &Path) {
    write_install_receipt_for(home, &["claude-code"]);
}

/// The same receipt with one user-scope row per id in `ids`.
fn write_install_receipt_for(home: &Path, ids: &[&str]) {
    let path = home.join("state").join("crystalline").join("installs.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let rows: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!({
                "harness": id,
                "scope": "user",
                "version": "0.0.0",
                "parts": { "mcp": true, "hooks": true, "skills": true },
                "skills": []
            })
        })
        .collect();
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&json!({ "format": 1, "installs": rows })).unwrap(),
    )
    .unwrap();
}

fn write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// Write a harbor-shaped MANIFEST declaring a `## Provisioning` section from
/// `bullets` (already `- `-prefixed lines, one per artifact type) - the same
/// shape `crates/core/tests/it/provision.rs` uses, with the temporal metadata a
/// full `domain add` (not just a bare parse) expects.
fn write_manifest(dir: &Path, bullets: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let source = format!(
        "---\ntype: manifest\ntitle: harbor\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n\
         # harbor\n\n\
         ## Scope\n\n- Coastal navigation knowledge\n\n\
         ## When to Use\n\n- When docking\n\n\
         ## Provisioning\n\n{bullets}\n"
    );
    std::fs::write(dir.join("MANIFEST.md"), source).unwrap();
}

/// Build the harbor domain fixture from `crates/core/tests/it/provision.rs`'s
/// M4 brief: a `tide-tables` skill (`SKILL.md` plus `scripts/chart.sh`), a
/// `charts/plot-route.md` command, a `quartermaster.md` agent and a
/// `lighthouse.json` mcp.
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

/// Register the harbor domain (already written at `harbor_dir`) without
/// indexing it: provisioning only ever reads a domain's `MANIFEST.md` and
/// declared folders straight off disk, never the index.
fn register_harbor(home: &Path, bin_dir: &Path, harbor_dir: &Path) {
    provision_cmd(home, bin_dir)
        .args(["domain", "add", "harbor"])
        .arg(harbor_dir)
        .arg("--no-sync")
        .assert()
        .success();
}

/// Register and immediately opt harbor in, the common setup for every test
/// past the bare-allow one.
fn register_and_allow(home: &Path, bin_dir: &Path, harbor_dir: &Path) {
    register_harbor(home, bin_dir, harbor_dir);
    provision_cmd(home, bin_dir)
        .args(["provision", "allow", "harbor"])
        .assert()
        .success();
}

/// A fresh work/home/bin-dir/harbor-dir tuple with the install receipt and
/// harbor fixture already in place, but the domain not yet registered.
fn setup(tag: &str) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join(format!("home-{tag}"));
    let bin_dir = work.path().join("bin");
    let harbor_dir = work.path().join("kb-harbor");
    write_install_receipt(&home);
    write_harbor(&harbor_dir);
    (work, home, bin_dir, harbor_dir)
}

#[test]
fn allow_installs_all_four_artifact_types_and_records_receipt() {
    let (work, home, bin_dir, harbor_dir) = setup("allow");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_harbor(&home, &bin_dir, &harbor_dir);

    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "allow", "harbor"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "provision allow must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // All four artifact types land under the temp HOME's .claude.
    assert!(
        home.join(".claude/skills/tide-tables/SKILL.md").exists(),
        "skill file installed"
    );
    assert!(
        home.join(".claude/skills/tide-tables/scripts/chart.sh")
            .exists(),
        "nested skill file installed"
    );
    assert!(
        home.join(".claude/commands/charts/plot-route.md").exists(),
        "command installed"
    );
    assert!(
        home.join(".claude/agents/quartermaster.md").exists(),
        "agent installed"
    );

    // provisions.json carries the harness state and source stamps.
    let receipt_path = home.join("state/crystalline/provisions.json");
    let receipt: Value = serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt["format"], 1);
    let claude_files = &receipt["harnesses"]["claude-code"]["files"];
    assert!(
        claude_files["skills/tide-tables/SKILL.md"].is_object(),
        "{receipt}"
    );
    assert!(
        claude_files["commands/charts/plot-route.md"].is_object(),
        "{receipt}"
    );
    assert!(
        claude_files["agents/quartermaster.md"].is_object(),
        "{receipt}"
    );
    assert!(
        receipt["harnesses"]["claude-code"]["mcps"]["lighthouse"].is_object(),
        "{receipt}"
    );
    assert!(
        receipt["sources"]["harbor"]["files"]
            .as_object()
            .is_some_and(|m| !m.is_empty()),
        "source stamps recorded: {receipt}"
    );

    // The shim saw the mcp registration at user scope.
    let logged = read_log(&log);
    assert!(
        logged.contains("mcp add-json lighthouse"),
        "mcp add-json: {logged}"
    );
    assert!(logged.contains("--scope user"), "user scope: {logged}");
}

#[test]
fn edit_then_source_update_writes_bak() {
    let (work, home, bin_dir, harbor_dir) = setup("edit-source");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);

    let agent = home.join(".claude/agents/quartermaster.md");
    std::fs::write(&agent, "my local edit").unwrap();

    // The source changes at the domain.
    write(
        &harbor_dir,
        "agents/quartermaster.md",
        "# Quartermaster\n\nUpdated stores manifest.\n",
    );

    provision_cmd(&home, &bin_dir)
        .args(["provision"])
        .assert()
        .success();

    assert_eq!(
        std::fs::read_to_string(&agent).unwrap(),
        "# Quartermaster\n\nUpdated stores manifest.\n",
        "the file is updated to the new source"
    );
    let bak = agent.with_file_name("quartermaster.md.bak");
    assert_eq!(
        std::fs::read_to_string(&bak).unwrap(),
        "my local edit",
        "the edit survives as a .bak"
    );
}

#[test]
fn rename_at_source_removes_old_target() {
    let (work, home, bin_dir, harbor_dir) = setup("rename-source");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);

    let old_target = home.join(".claude/commands/charts/plot-route.md");
    assert!(old_target.exists(), "old target present before the rename");

    // Rename the command at its source.
    std::fs::remove_file(harbor_dir.join("commands/charts/plot-route.md")).unwrap();
    write(
        &harbor_dir,
        "commands/charts/plot-course.md",
        "Plot a course between two buoys.\n",
    );

    provision_cmd(&home, &bin_dir)
        .args(["provision"])
        .assert()
        .success();

    assert!(!old_target.exists(), "the old target is gone");
    assert!(
        home.join(".claude/commands/charts/plot-course.md").exists(),
        "the new target is present"
    );
}

#[test]
fn deny_cleans_up_and_keeps_edited_as_bak() {
    let (work, home, bin_dir, harbor_dir) = setup("deny");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);

    // A person edits one installed command by hand before the domain is
    // denied.
    let command = home.join(".claude/commands/charts/plot-route.md");
    std::fs::write(&command, "my own notes").unwrap();

    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "deny", "harbor"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "provision deny must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Clean files are removed outright.
    assert!(
        !home.join(".claude/skills/tide-tables/SKILL.md").exists(),
        "clean skill removed"
    );
    assert!(
        !home.join(".claude/agents/quartermaster.md").exists(),
        "clean agent removed"
    );
    // The edited command is retired to a .bak, never destroyed.
    assert!(!command.exists(), "the edited command's plain path is gone");
    let bak = command.with_file_name("plot-route.md.bak");
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), "my own notes");

    // The mcp shim saw a remove for the server it added on allow.
    let logged = read_log(&log);
    assert!(
        logged.contains("mcp remove lighthouse"),
        "mcp remove: {logged}"
    );
}

#[test]
fn foreign_file_is_never_overwritten() {
    let (work, home, bin_dir, harbor_dir) = setup("foreign");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_harbor(&home, &bin_dir, &harbor_dir);

    // A file already sits at the target path before harbor is ever allowed,
    // differing from what harbor would install.
    let target = home.join(".claude/agents/quartermaster.md");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "not crystalline's file").unwrap();

    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "allow", "harbor"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Survives byte for byte.
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "not crystalline's file",
        "a foreign file is never overwritten"
    );

    // The receipt never claims ownership of it.
    let receipt_path = home.join("state/crystalline/provisions.json");
    let receipt: Value = serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    assert!(
        receipt["harnesses"]["claude-code"]["files"]["agents/quartermaster.md"].is_null(),
        "the foreign file is not owned: {receipt}"
    );

    let _ = log; // the shim is still exercised for the mcp artifact
}

#[test]
fn status_reports_pending_and_counts() {
    let (work, home, bin_dir, harbor_dir) = setup("status");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_harbor(&home, &bin_dir, &harbor_dir);

    // Before a decision, harbor shows up as pending with its counts.
    let out = provision_cmd(&home, &bin_dir)
        .args(["--json", "provision", "status"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    let pending = data["pending"].as_array().unwrap();
    let harbor_pending = pending
        .iter()
        .find(|p| p["domain"] == "harbor")
        .unwrap_or_else(|| panic!("harbor pending: {data}"));
    assert_eq!(harbor_pending["counts"]["skills"], 1, "{data}");
    assert_eq!(harbor_pending["counts"]["commands"], 1, "{data}");
    assert_eq!(harbor_pending["counts"]["agents"], 1, "{data}");
    assert_eq!(harbor_pending["counts"]["mcps"], 1, "{data}");

    // Human rendering names the domain and hints at the allow command.
    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "status"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("provision allow harbor"),
        "the hint is printed: {stdout}"
    );

    // After allow, harbor is no longer pending and the harness counts show
    // what is installed.
    provision_cmd(&home, &bin_dir)
        .args(["provision", "allow", "harbor"])
        .assert()
        .success();

    let out = provision_cmd(&home, &bin_dir)
        .args(["--json", "provision", "status"])
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        data["pending"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["domain"] != "harbor"),
        "harbor is no longer pending: {data}"
    );
    let claude_status = data["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "claude-code")
        .unwrap_or_else(|| panic!("claude-code status: {data}"));
    assert_eq!(claude_status["installed_files"], 4, "{data}");
    assert_eq!(claude_status["installed_mcps"], 1, "{data}");
    assert_eq!(claude_status["drift"], 0, "{data}");
    assert_eq!(claude_status["edited"], 0, "{data}");
    assert_eq!(claude_status["orphaned"], 0, "{data}");
    assert_eq!(claude_status["missing"], 0, "{data}");

    // The human rendering matches `crystalline doctor`'s provisioning line
    // wording exactly, so the daemon and read-only surfaces never drift
    // apart on what they report.
    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "status"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(
            "claude-code: 4 files installed, 1 mcp installed, 0 drifted, 0 edited, 0 orphaned, 0 missing"
        ),
        "{stdout}"
    );
}

/// A config registering domains in an order that matches no group and no
/// sort: two allowed, two undecided, two denied, one that declares no
/// provisioning and two virtual ones. Returns the config path.
fn write_mixed_config(work: &Path) -> PathBuf {
    let mut yaml = String::from("domains:\n");
    let mut file_domain = |name: &str, decision: &str, declares: bool| {
        let dir = work.join(format!("kb-{name}"));
        if declares {
            write_manifest(&dir, "- agents: agents\n");
            write(&dir, "agents/scout.md", "# Scout\n\nWatches the coast.\n");
        } else {
            write(
                &dir,
                "MANIFEST.md",
                "---\ntype: manifest\ntitle: quiet\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# quiet\n\n## Scope\n\n- Nothing shipped\n\n## When to Use\n\n- Never\n",
            );
        }
        yaml.push_str(&format!("  {name}:\n    path: {}\n", dir.display()));
        if !decision.is_empty() {
            yaml.push_str(&format!("    provision: {decision}\n"));
        }
    };
    file_domain("Bravo", "false", true);
    file_domain("quiet", "", false);
    file_domain("delta", "", true);
    file_domain("beta", "true", true);
    file_domain("charlie", "", true);
    file_domain("alpha", "false", true);
    file_domain("Alpha", "true", true);
    yaml.push_str("  zeta:\n    kind: virtual\n  Echo:\n    kind: virtual\n");
    let config = work.join("mixed.yaml");
    std::fs::write(&config, yaml).unwrap();
    config
}

#[test]
fn status_text_folds_the_quiet_domains_and_all_lists_them_in_order() {
    let (work, home, bin_dir, _harbor_dir) = setup("status-fold");
    let config = write_mixed_config(work.path());

    let run = |all: bool| {
        let mut cmd = provision_cmd(&home, &bin_dir);
        cmd.args(["provision", "status", "--config"]).arg(&config);
        if all {
            cmd.arg("--all");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let lines_of = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|l| !l.starts_with("Domains awaiting") && !l.starts_with("  "))
            .map(|l| l.to_string())
            .collect()
    };

    // Default: the loud domains one per line, the quiet ones folded.
    let folded = run(false);
    let lines = lines_of(&folded);
    let starts: Vec<&str> = lines.iter().map(|l| l.as_str()).collect();
    assert!(starts[0].starts_with("Alpha: allowed"), "{folded}");
    assert!(starts[1].starts_with("beta: allowed"), "{folded}");
    assert!(starts[2].starts_with("charlie: undecided"), "{folded}");
    assert!(starts[3].starts_with("delta: undecided"), "{folded}");
    assert!(starts[4].starts_with("alpha: denied"), "{folded}");
    assert!(starts[5].starts_with("Bravo: denied"), "{folded}");
    assert_eq!(
        starts[6],
        "1 domain declares no provisioning (run `crystalline provision status --all` to list them)",
        "{folded}"
    );
    assert_eq!(
        starts[7], "2 virtual domains, which never provision artifacts",
        "{folded}"
    );
    assert!(!folded.contains("quiet:"), "{folded}");
    assert!(!folded.contains("Echo:"), "{folded}");
    assert!(!folded.contains("zeta:"), "{folded}");

    // With --all every domain has its own line, in the group order, and no
    // summary line is left.
    let all = run(true);
    let lines = lines_of(&all);
    let names: Vec<&str> = lines
        .iter()
        .take(9)
        .map(|l| l.split(':').next().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "Alpha", "beta", "charlie", "delta", "alpha", "Bravo", "quiet", "Echo", "zeta"
        ],
        "{all}"
    );
    assert!(all.contains("quiet: declares no provisioning"), "{all}");
    assert!(
        all.contains("Echo: virtual, never provisions artifacts"),
        "{all}"
    );
    assert!(
        !all.contains("no provisioning (run") && !all.contains("which never provision artifacts"),
        "with --all no summary line is left: {all}"
    );

    // The awaiting list is in name order too.
    let tail: Vec<&str> = all
        .lines()
        .skip_while(|l| !l.starts_with("Domains awaiting"))
        .skip(1)
        .map(|l| l.trim().split(':').next().unwrap())
        .collect();
    assert_eq!(tail, ["charlie", "delta"], "{all}");
}

#[test]
fn status_json_lists_every_domain_in_the_group_order() {
    let (work, home, bin_dir, _harbor_dir) = setup("status-json-order");
    let config = write_mixed_config(work.path());

    // `--json` ignores `--all` and always carries every domain.
    let out = provision_cmd(&home, &bin_dir)
        .args(["--json", "provision", "status", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    let names: Vec<&str> = data["domains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["domain"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "Alpha", "beta", "charlie", "delta", "alpha", "Bravo", "quiet", "Echo", "zeta"
        ],
        "{data}"
    );
    let pending: Vec<&str> = data["pending"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["domain"].as_str().unwrap())
        .collect();
    assert_eq!(pending, ["charlie", "delta"], "{data}");
}

#[test]
fn read_only_fallback_refuses_allow_and_apply_without_writing() {
    let (_work, home, bin_dir, harbor_dir) = setup("read-only");
    register_harbor(&home, &bin_dir, &harbor_dir);

    provision_cmd(&home, &bin_dir)
        .args(["config", "set", "service.read_only", "true"])
        .assert()
        .success();
    let config_path = home.join("config/crystalline/config.yaml");
    let before = std::fs::read_to_string(&config_path).unwrap();

    // A decision is refused with the standard read-only error, before
    // anything touches the config file or a harness directory.
    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "allow", "harbor"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "read-only must refuse allow");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("read-only"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        before,
        "the config file is untouched"
    );
    assert!(
        !home.join(".claude").exists(),
        "nothing lands in a harness directory"
    );

    // Bare apply is refused the same way.
    let out = provision_cmd(&home, &bin_dir)
        .args(["provision"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "read-only must refuse apply");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("read-only"), "{stderr}");

    // status is still answered, the same carve-out `config show` has.
    provision_cmd(&home, &bin_dir)
        .args(["provision", "status"])
        .assert()
        .success();
}

#[test]
fn env_defined_domain_decisions_get_the_env_message() {
    let (work, home, bin_dir, harbor_dir) = setup("env-domain");
    register_harbor(&home, &bin_dir, &harbor_dir);
    let config_path = home.join("config/crystalline/config.yaml");
    let before = std::fs::read_to_string(&config_path).unwrap();

    // Shadowed: harbor is in the file config AND defined by the environment.
    // The variable is the source of truth (the overlay re-inserts a fresh
    // entry on every read, discarding any provision decision written to the
    // file), so the decision is refused naming the variable.
    let out = provision_cmd(&home, &bin_dir)
        .env("CRYSTALLINE_DOMAIN_HARBOR", &harbor_dir)
        .args(["provision", "allow", "harbor"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "a shadowed domain must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("CRYSTALLINE_DOMAIN_HARBOR"), "{stderr}");
    assert!(stderr.contains("unset it to manage"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        before,
        "the config file is untouched"
    );

    // Env-only: a domain no config file registers still gets the env
    // message, never the unknown-domain error - status lists it, so "not
    // registered" would be a lie.
    let cove_dir = work.path().join("kb-cove");
    std::fs::create_dir_all(&cove_dir).unwrap();
    let out = provision_cmd(&home, &bin_dir)
        .env("CRYSTALLINE_DOMAIN_COVE", &cove_dir)
        .args(["provision", "allow", "cove"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "an env-only domain must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("CRYSTALLINE_DOMAIN_COVE"), "{stderr}");
    assert!(!stderr.contains("not registered"), "{stderr}");
}

#[test]
fn unknown_and_virtual_domain_decisions_error() {
    let (_work, home, bin_dir, harbor_dir) = setup("unknown-virtual");
    register_harbor(&home, &bin_dir, &harbor_dir);

    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "allow", "does-not-exist"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "an unregistered domain must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("does-not-exist"), "{stderr}");
    assert!(stderr.contains("not registered"), "{stderr}");

    provision_cmd(&home, &bin_dir)
        .args(["domain", "add", "notes", "--virtual"])
        .assert()
        .success();

    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "deny", "notes"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "a virtual domain must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("notes"), "{stderr}");
    assert!(stderr.contains("virtual"), "{stderr}");
}

// --- session-start provisioning (`crystalline prompt system`) ---------------

/// Rewrite the install receipt at the current binary version so a `prompt
/// system` run's own auto-update sees nothing to refresh and adds no notice of
/// its own, leaving the session provisioning notices as the only ones on
/// stdout. `setup` seeds an old-version receipt; call this after it.
fn bump_install_receipt_current(home: &Path) {
    let path = home.join("state").join("crystalline").join("installs.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&json!({
            "format": 1,
            "installs": [
                {
                    "harness": "claude-code",
                    "scope": "user",
                    "version": env!("CARGO_PKG_VERSION"),
                    "parts": { "mcp": true, "hooks": true, "skills": true },
                    "skills": []
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
}

/// Run `crystalline prompt system` in the isolated env and return its stdout
/// and stderr separately, asserting a clean exit - the session provisioning
/// path must never break the routing prompt. Session provisioning notices
/// (pending decisions, reconcile summaries, deferred-mcp lines) land on
/// stderr only; stdout carries the routing payload alone, byte for byte
/// what an agent's context receives.
fn prompt_output(home: &Path, bin_dir: &Path) -> (String, String) {
    let out = provision_cmd(home, bin_dir)
        .args(["prompt", "system"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "prompt system must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        String::from_utf8_lossy_owned(out.stdout),
        String::from_utf8_lossy_owned(out.stderr),
    )
}

/// Convenience wrapper for call sites that only need the routing payload.
fn prompt_stdout(home: &Path, bin_dir: &Path) -> String {
    prompt_output(home, bin_dir).0
}

/// The parsed `provisions.json` receipt at the isolated home.
fn read_receipt(home: &Path) -> Value {
    let path = home.join("state/crystalline/provisions.json");
    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
}

#[test]
fn prompt_appends_pending_decision_block() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-pending");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_harbor(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);

    // Undecided: a pending-decision notice naming harbor with its per-type
    // counts and how to decide, on stderr - never mixed into the routing
    // payload on stdout.
    let (undecided_out, undecided_notices) = prompt_output(&home, &bin_dir);
    assert!(
        undecided_notices.contains("provision allow harbor"),
        "the pending block hints at the decision: {undecided_notices}"
    );
    assert!(
        undecided_notices.contains("skills: 1")
            && undecided_notices.contains("commands: 1")
            && undecided_notices.contains("agents: 1")
            && undecided_notices.contains("mcps: 1"),
        "the counts are correct: {undecided_notices}"
    );
    assert!(
        !undecided_out.contains("provision allow harbor"),
        "the pending block never rides on stdout, which an agent reads verbatim: {undecided_out}"
    );

    // Once decided, nothing is pending and the block is gone.
    provision_cmd(&home, &bin_dir)
        .args(["provision", "deny", "harbor"])
        .assert()
        .success();
    let (denied_out, denied_notices) = prompt_output(&home, &bin_dir);
    assert!(
        !denied_notices.contains("provision allow harbor"),
        "no block once the domain is decided: {denied_notices}"
    );

    // The routing payload on stdout is byte-identical regardless of pending
    // decisions - only stderr differs between the two runs.
    assert_eq!(
        undecided_out, denied_out,
        "the routing payload on stdout must be byte-identical\n--- undecided ---\n{undecided_out}\n--- denied ---\n{denied_out}"
    );
}

#[test]
fn prompt_reconciles_after_source_change() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-reconcile");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);

    // Change one source file with new bytes of a different length, so the
    // stat-only prefilter catches it regardless of mtime granularity.
    let new_agent =
        "# Quartermaster\n\nA thoroughly rewritten and noticeably longer stores manifest.\n";
    write(&harbor_dir, "agents/quartermaster.md", new_agent);

    let (out, notices) = prompt_output(&home, &bin_dir);

    let target = home.join(".claude/agents/quartermaster.md");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        new_agent,
        "the target is reconciled to the new source"
    );
    assert!(
        notices.contains("Refreshed") && notices.contains("provisioned artifact"),
        "a change notice is present on stderr: {notices}"
    );
    assert!(
        !notices.contains("MCP server changes are waiting"),
        "the unchanged mcp is not deferred: {notices}"
    );
    assert!(
        !out.contains("Refreshed"),
        "the change notice never rides on stdout: {out}"
    );
}

#[test]
fn prompt_skips_hashing_when_stamps_unchanged() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-skip");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);

    let receipt_path = home.join("state/crystalline/provisions.json");
    let receipt_before = std::fs::read(&receipt_path).unwrap();
    let target = home.join(".claude/skills/tide-tables/SKILL.md");
    let mtime_before = std::fs::metadata(&target).unwrap().modified().unwrap();

    // Two consecutive session runs against an entirely unchanged workspace.
    let _ = prompt_stdout(&home, &bin_dir);
    let _ = prompt_stdout(&home, &bin_dir);

    assert_eq!(
        std::fs::read(&receipt_path).unwrap(),
        receipt_before,
        "the receipt is never rewritten when nothing changed"
    );
    assert_eq!(
        std::fs::metadata(&target).unwrap().modified().unwrap(),
        mtime_before,
        "no provisioned target is rewritten when nothing changed"
    );
}

#[test]
fn prompt_defers_mcp_changes_with_one_line() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-mcp");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);

    let mcp_sha_before =
        read_receipt(&home)["harnesses"]["claude-code"]["mcps"]["lighthouse"]["sha256"]
            .as_str()
            .unwrap()
            .to_string();
    let target = home.join(".claude/skills/tide-tables/SKILL.md");
    let target_mtime_before = std::fs::metadata(&target).unwrap().modified().unwrap();
    let log_before = read_log(&log);

    // Change only the mcp server config at source.
    write(
        &harbor_dir,
        "mcps/lighthouse.json",
        r#"{"name": "lighthouse", "server": {"type": "http", "url": "https://example.test/mcp/v2"}}"#,
    );

    let (out, notices) = prompt_output(&home, &bin_dir);

    // Exactly one deferred-MCP line on stderr, and the hook path never
    // spawned the harness CLI (the shim log did not grow).
    let deferred_lines = notices
        .lines()
        .filter(|l| l.contains("MCP server changes are waiting"))
        .count();
    assert_eq!(
        deferred_lines, 1,
        "exactly one deferred-MCP line: {notices}"
    );
    assert!(
        !out.contains("MCP server changes are waiting"),
        "the deferred-MCP line never rides on stdout: {out}"
    );
    assert_eq!(
        read_log(&log),
        log_before,
        "the session path never spawns the harness CLI"
    );

    // File artifacts are untouched and the recorded mcp entry is left as it was.
    assert_eq!(
        std::fs::metadata(&target).unwrap().modified().unwrap(),
        target_mtime_before,
        "file artifacts are untouched by an mcp-only change"
    );
    let mcp_sha_after =
        read_receipt(&home)["harnesses"]["claude-code"]["mcps"]["lighthouse"]["sha256"]
            .as_str()
            .unwrap()
            .to_string();
    assert_eq!(
        mcp_sha_after, mcp_sha_before,
        "the recorded mcp entry is left as it was, exactly like a deferred change"
    );

    // An explicit provision applies it (the shim sees the add), then the next
    // session is quiet.
    provision_cmd(&home, &bin_dir)
        .args(["provision"])
        .assert()
        .success();
    assert!(
        read_log(&log).contains("mcp add-json lighthouse"),
        "the explicit provision registers the changed mcp: {}",
        read_log(&log)
    );

    let quiet = prompt_output(&home, &bin_dir).1;
    assert!(
        !quiet.contains("MCP server changes are waiting"),
        "the next session is quiet once the mcp is applied: {quiet}"
    );
}

#[test]
fn prompt_survives_corrupt_receipt_with_one_advisory() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-corrupt");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);

    let receipt_path = home.join("state/crystalline/provisions.json");
    std::fs::write(&receipt_path, "{ not json").unwrap();

    let (out, notices) = prompt_output(&home, &bin_dir);

    let advisory_lines = notices
        .lines()
        .filter(|l| l.contains("provisioning memory could not be read"))
        .count();
    assert_eq!(
        advisory_lines, 1,
        "exactly one advisory line on stderr: {notices}"
    );
    assert!(
        !out.contains("provisioning memory could not be read"),
        "the advisory never rides on stdout: {out}"
    );
    assert_eq!(
        std::fs::read_to_string(&receipt_path).unwrap(),
        "{ not json",
        "a hook never regenerates the receipt - that is an explicit apply's job"
    );
}

/// The new-skill notice needs a running daemon's listing. Without one, a
/// session start with a harness says nothing about new skills and records
/// nothing as seen, so a later session with a daemon seeds the list.
#[test]
fn prompt_without_a_daemon_says_nothing_about_new_skills_and_records_nothing() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-seen");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);

    let out = provision_cmd(&home, &bin_dir)
        .args(["prompt", "system", "--harness", "claude-code"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "prompt system must succeed: {stderr}");
    assert!(!stderr.contains("New skill"), "{stderr}");
    assert!(
        !home.join("state/crystalline/skills-seen.json").exists(),
        "no seen list without a daemon's listing"
    );
}

#[test]
fn prompt_json_format_stays_notice_free() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-json");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);

    // A second undecided declaring domain (would raise a pending block in text)
    // and a source change (would raise a reconcile notice in text): json must
    // still carry neither.
    let cove_dir = work.path().join("kb-cove");
    write_harbor(&cove_dir);
    provision_cmd(&home, &bin_dir)
        .args(["domain", "add", "cove"])
        .arg(&cove_dir)
        .arg("--no-sync")
        .assert()
        .success();
    write(
        &harbor_dir,
        "agents/quartermaster.md",
        "# Quartermaster\n\nChanged for this session with a longer body than before.\n",
    );

    let out = provision_cmd(&home, &bin_dir)
        .args(["prompt", "system", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let _: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("the json prompt must parse: {e}\n{stdout}"));
    assert!(
        !stdout.contains("ships artifacts to provision"),
        "no pending block leaks into json: {stdout}"
    );
    assert!(
        !stdout.contains("MCP server changes are waiting"),
        "no deferred-mcp line leaks into json: {stdout}"
    );
    assert!(
        !stdout.contains("Refreshed"),
        "no reconcile summary leaks into json: {stdout}"
    );
    // Not in the payload, and not lost either: a person running the hook by
    // hand is the only reader who can act on a pending decision, and stderr is
    // where they read it.
    assert!(
        stderr.contains("provision allow cove"),
        "the pending decision reaches stderr: {stderr}"
    );
    assert!(
        stderr.contains("Refreshed"),
        "and so does the reconcile summary: {stderr}"
    );
}

/// The same rule for the copilot envelope, which is the format an agent reads
/// most literally: `additionalContext` is the agent's context, so a notice
/// asking a human for a decision must not be inside it. The envelope still
/// has to be the only thing on stdout, so the notices go to stderr rather than
/// beside it.
#[test]
fn prompt_copilot_format_keeps_notices_out_of_the_context() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-copilot-notice");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);

    // The same two notice sources the json case uses: an undecided domain and
    // a changed artifact source.
    let cove_dir = work.path().join("kb-cove");
    write_harbor(&cove_dir);
    provision_cmd(&home, &bin_dir)
        .args(["domain", "add", "cove"])
        .arg(&cove_dir)
        .arg("--no-sync")
        .assert()
        .success();
    write(
        &harbor_dir,
        "agents/quartermaster.md",
        "# Quartermaster\n\nChanged for this session with a longer body than before.\n",
    );

    let out = provision_cmd(&home, &bin_dir)
        .args(["prompt", "system", "--format", "copilot"])
        .write_stdin(r#"{"source":"startup"}"#)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let parsed: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("the copilot envelope must parse: {e}\n{stdout}"));
    let context = parsed["additionalContext"].as_str().unwrap();
    assert!(
        context.contains("CRYSTALLINE KNOWLEDGE ROUTING"),
        "the routing block is still carried: {context}"
    );
    assert!(
        !context.contains("ships artifacts to provision"),
        "no pending block rides in the agent's context: {context}"
    );
    assert!(
        !context.contains("Refreshed"),
        "no reconcile summary rides in the agent's context: {context}"
    );
    assert!(
        stderr.contains("provision allow cove"),
        "the pending decision reaches stderr instead: {stderr}"
    );
    assert!(
        stderr.contains("Refreshed"),
        "and so does the reconcile summary: {stderr}"
    );
}

fn status_of<'a>(data: &'a Value, harness: &str) -> &'a Value {
    data["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == harness)
        .unwrap_or_else(|| panic!("{harness} status: {data}"))
}

fn status_json(home: &Path, bin_dir: &Path) -> Value {
    let out = provision_cmd(home, bin_dir)
        .args(["--json", "provision", "status"])
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn codex_and_gemini_share_one_provisioned_copy_and_one_drift_report() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home-shared");
    let bin_dir = work.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let harbor_dir = work.path().join("kb-harbor");
    write_install_receipt_for(&home, &["codex", "gemini"]);
    write_harbor(&harbor_dir);
    write_shim(&bin_dir, "codex", &work.path().join("codex.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);

    let skill = home.join(".agents/skills/tide-tables/SKILL.md");
    assert!(
        skill.is_file(),
        "the harbor skill landed once in the shared folder"
    );
    let data = status_json(&home, &bin_dir);
    assert_eq!(status_of(&data, "gemini")["covered_by"], "codex", "{data}");
    assert_eq!(status_of(&data, "gemini")["installed_files"], 0, "{data}");
    assert!(
        status_of(&data, "codex")["installed_files"]
            .as_u64()
            .unwrap()
            >= 1,
        "{data}"
    );

    let text = provision_cmd(&home, &bin_dir)
        .args(["provision", "status"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&text.stdout).contains("gemini: covered by codex"),
        "{}",
        String::from_utf8_lossy(&text.stdout)
    );

    std::fs::write(&skill, "edited by hand\n").unwrap();
    let data = status_json(&home, &bin_dir);
    assert_eq!(status_of(&data, "codex")["edited"], 1, "{data}");
    assert_eq!(
        status_of(&data, "gemini")["edited"],
        0,
        "reported once, under the owner: {data}"
    );
}

#[test]
fn when_the_owner_leaves_the_next_harness_adopts_the_identical_files() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home-adopt");
    let bin_dir = work.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let harbor_dir = work.path().join("kb-harbor");
    write_install_receipt_for(&home, &["codex", "gemini"]);
    write_harbor(&harbor_dir);
    write_shim(&bin_dir, "codex", &work.path().join("codex.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);
    let skill = home.join(".agents/skills/tide-tables/SKILL.md");
    let before = std::fs::read(&skill).unwrap();

    write_install_receipt_for(&home, &["gemini"]);
    provision_cmd(&home, &bin_dir)
        .args(["provision", "allow", "harbor"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read(&skill).unwrap(),
        before,
        "adopted, not rewritten"
    );
    let data = status_json(&home, &bin_dir);
    assert!(status_of(&data, "gemini")["covered_by"].is_null(), "{data}");
    assert!(
        status_of(&data, "gemini")["installed_files"]
            .as_u64()
            .unwrap()
            >= 1,
        "{data}"
    );
}

#[test]
fn doctor_prints_covered_by_for_a_harness_that_shares_the_folder() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home-doctor");
    let bin_dir = work.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let harbor_dir = work.path().join("kb-harbor");
    write_install_receipt_for(&home, &["codex", "gemini"]);
    write_harbor(&harbor_dir);
    write_shim(&bin_dir, "codex", &work.path().join("codex.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);

    let out = provision_cmd(&home, &bin_dir)
        .args(["doctor", "--db"])
        .arg(work.path().join("index.db"))
        .output()
        .unwrap();
    let human = String::from_utf8_lossy(&out.stdout);
    assert!(human.contains("  gemini: covered by codex"), "{human}");
    assert!(human.contains("  codex: "), "{human}");
}

#[test]
fn status_and_doctor_mark_a_harness_that_reads_skills_over_mcp() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home-over-mcp");
    let bin_dir = work.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let harbor_dir = work.path().join("kb-harbor");
    write_install_receipt_for(&home, &["claude-code", "cursor"]);
    // Claude Code reads its skills over MCP, as the session step records it.
    let receipt = home.join("state").join("crystalline").join("installs.json");
    let mut installs: Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt).unwrap()).unwrap();
    installs["installs"][0]["skills_delivery"] = json!("mcp");
    std::fs::write(&receipt, serde_json::to_string_pretty(&installs).unwrap()).unwrap();
    write_harbor(&harbor_dir);
    write_shim(&bin_dir, "claude", &work.path().join("claude.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);

    assert!(
        !home.join(".claude/skills/tide-tables").exists(),
        "no skill files for a harness that reads skills over MCP"
    );
    assert!(
        home.join(".agents/skills/tide-tables/SKILL.md").is_file(),
        "Cursor is no longer covered and writes its own copy"
    );

    let data = status_json(&home, &bin_dir);
    assert_eq!(
        status_of(&data, "claude-code")["skills_over_mcp"],
        true,
        "{data}"
    );
    assert_eq!(
        status_of(&data, "cursor")["skills_over_mcp"],
        false,
        "{data}"
    );
    assert!(status_of(&data, "cursor")["covered_by"].is_null(), "{data}");

    let out = provision_cmd(&home, &bin_dir)
        .args(["--json", "doctor", "--db"])
        .arg(work.path().join("index.db"))
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let harness = |id: &str| {
        report["provisioning"]["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["harness"] == id)
            .unwrap_or_else(|| panic!("{id}: {report}"))
            .clone()
    };
    assert_eq!(harness("claude-code")["skills_over_mcp"], true, "{report}");
    assert!(
        harness("cursor").get("skills_over_mcp").is_none(),
        "left out when false: {report}"
    );
}

/// Stamp Claude Code's `skills/list` `secs_ago` seconds back, as its bridge
/// records one.
fn record_claude_list(home: &Path, secs_ago: i64) {
    let at = crystalline_core::time::now()
        .saturating_sub(crystalline_core::time::saturating_seconds(secs_ago));
    assert!(
        crystalline_core::provision::record_skills_list_seen(
            &home.join("state/crystalline/installs.json"),
            crystalline_core::HarnessKind::ClaudeCode,
            at,
        )
        .unwrap()
    );
}

/// One counted Claude Code session start, with `ANTHROPIC_BASE_URL` set
/// when `base_url` is given. Returns stderr.
fn claude_start(home: &Path, bin_dir: &Path, base_url: Option<&str>) -> String {
    let mut cmd = provision_cmd(home, bin_dir);
    if let Some(url) = base_url {
        cmd.env("ANTHROPIC_BASE_URL", url);
    }
    let out = cmd
        .args(["prompt", "system", "--harness", "claude-code"])
        .write_stdin(r#"{"source":"startup","session_id":"s1"}"#)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy_owned(out.stderr);
    assert!(out.status.success(), "prompt system must succeed: {stderr}");
    stderr
}

/// How Claude Code's user row gets its skills.
fn claude_delivery(home: &Path) -> Value {
    let path = home.join("state/crystalline/installs.json");
    let book: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    book["installs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["harness"] == "claude-code" && r["scope"] == "user")
        .map(|r| r["skills_delivery"].clone())
        .unwrap()
}

/// A start whose list came while it was starting keeps the built-in files
/// for one more start. Its bridge hid the skill surface, so the domain skill
/// files stay too: the session must not end up with no skills at all. The
/// next start removes both.
#[test]
fn a_deferred_move_to_mcp_keeps_the_domain_skill_files_for_that_start() {
    let (work, home, bin_dir, harbor_dir) = setup("deferred-move");
    write_shim(&bin_dir, "claude", &work.path().join("claude.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);
    let skill = home.join(".claude/skills/tide-tables/SKILL.md");
    assert!(skill.is_file(), "harbor's skill is provisioned");

    record_claude_list(&home, 30);
    let err = claude_start(&home, &bin_dir, None);
    assert_eq!(claude_delivery(&home), "mcp", "{err}");
    assert!(skill.is_file(), "the file stays for this start: {err}");

    // The list is still under two minutes old, but the row is on MCP now.
    let err = claude_start(&home, &bin_dir, None);
    assert_eq!(claude_delivery(&home), "mcp", "{err}");
    assert!(!skill.exists(), "the next start removes it: {err}");
}

/// A move to MCP in a session with `ANTHROPIC_BASE_URL` set leaves every
/// file: that session reads no MCP skills. The first start without it
/// removes them.
#[test]
fn a_move_to_mcp_under_a_custom_endpoint_keeps_the_domain_skill_files() {
    let (work, home, bin_dir, harbor_dir) = setup("endpoint-move");
    write_shim(&bin_dir, "claude", &work.path().join("claude.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);
    let mut config = std::fs::read_to_string(config_file(&home)).unwrap();
    assert!(!config.contains("skills:"), "{config}");
    config.push_str("skills:\n  mcp:\n    claude-code: on\n");
    std::fs::write(config_file(&home), config).unwrap();
    let skill = home.join(".claude/skills/tide-tables/SKILL.md");
    assert!(skill.is_file(), "harbor's skill is provisioned");

    let err = claude_start(&home, &bin_dir, Some("https://gateway.invalid"));
    assert_eq!(claude_delivery(&home), "mcp", "{err}");
    assert!(skill.is_file(), "the file stays for this start: {err}");

    let err = claude_start(&home, &bin_dir, None);
    assert_eq!(claude_delivery(&home), "mcp", "{err}");
    assert!(!skill.exists(), "the next start removes it: {err}");
}

/// A harness already on MCP whose files are gone gets none back in a
/// session with `ANTHROPIC_BASE_URL` set: it stays on MCP.
#[test]
fn a_custom_endpoint_brings_no_domain_skill_file_back_to_an_mcp_harness() {
    let (work, home, bin_dir, harbor_dir) = setup("endpoint-stays");
    write_shim(&bin_dir, "claude", &work.path().join("claude.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);
    let skill = home.join(".claude/skills/tide-tables/SKILL.md");
    record_claude_list(&home, 300);
    let err = claude_start(&home, &bin_dir, None);
    assert_eq!(claude_delivery(&home), "mcp", "{err}");
    assert!(!skill.exists(), "the move removed it: {err}");

    let err = claude_start(&home, &bin_dir, Some("https://gateway.invalid"));
    assert_eq!(claude_delivery(&home), "mcp", "{err}");
    assert!(!skill.exists(), "nothing comes back: {err}");
}

/// The number in doctor's closing "N problems remaining" line.
fn doctor_problems(human: &str) -> usize {
    human
        .lines()
        .find_map(|l| {
            l.strip_suffix(" problems remaining")
                .or_else(|| l.strip_suffix(" problem remaining"))
        })
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("no problem count: {human}"))
}

#[test]
fn an_uninstalled_covers_skill_is_a_doctor_problem_and_deny_retires_it() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home-stranded");
    let bin_dir = work.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let harbor_dir = work.path().join("kb-harbor");
    let db = work.path().join("index.db");
    write_install_receipt_for(&home, &["claude-code", "cursor"]);
    write_harbor(&harbor_dir);
    write_shim(&bin_dir, "claude", &work.path().join("claude.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);
    let cover = home.join(".claude/skills/tide-tables/SKILL.md");
    assert!(cover.is_file(), "Cursor is covered by Claude Code's copy");

    // `crystalline uninstall claude-code`, as far as provisioning can tell.
    write_install_receipt_for(&home, &["cursor"]);
    let doctor = |json: bool| {
        let mut cmd = provision_cmd(&home, &bin_dir);
        if json {
            cmd.arg("--json");
        }
        cmd.args(["doctor", "--db"]).arg(&db).output().unwrap()
    };
    let data: Value = serde_json::from_slice(&doctor(true).stdout).unwrap();
    let stranded = &data["provisioning"]["stranded"];
    assert_eq!(stranded.as_array().map(Vec::len), Some(1), "{data}");
    assert_eq!(stranded[0]["harness"], "claude-code", "{data}");
    assert_eq!(stranded[0]["read_by"], "cursor", "{data}");
    let before = String::from_utf8_lossy(&doctor(false).stdout).into_owned();
    assert!(
        before.contains("[problem] claude-code: 2 provisioned skill files left in"),
        "{before}"
    );

    provision_cmd(&home, &bin_dir)
        .args(["provision", "deny", "harbor"])
        .assert()
        .success();
    assert!(!cover.exists(), "deny reaches the copy Cursor still reads");
    assert!(!home.join(".agents/skills/tide-tables").exists());

    let data: Value = serde_json::from_slice(&doctor(true).stdout).unwrap();
    assert!(data["provisioning"]["stranded"].is_null(), "{data}");
    let after = String::from_utf8_lossy(&doctor(false).stdout).into_owned();
    assert_eq!(
        doctor_problems(&after) + 1,
        doctor_problems(&before),
        "{before}\n---\n{after}"
    );
}

#[test]
fn an_uninstalled_codex_copy_under_a_covered_cursor_is_a_doctor_problem_and_deny_retires_it() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home-stranded-codex");
    let bin_dir = work.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let harbor_dir = work.path().join("kb-harbor");
    let db = work.path().join("index.db");
    write_install_receipt_for(&home, &["claude-code", "codex", "cursor"]);
    write_harbor(&harbor_dir);
    write_shim(&bin_dir, "claude", &work.path().join("claude.log"));
    write_shim(&bin_dir, "codex", &work.path().join("codex.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);
    let shared = home.join(".agents/skills/tide-tables/SKILL.md");
    assert!(shared.is_file(), "Codex owns the shared folder");

    // `crystalline uninstall codex`: Cursor still writes ~/.agents/skills,
    // but it is covered by Claude Code, so nobody owns that folder now.
    write_install_receipt_for(&home, &["claude-code", "cursor"]);
    let doctor = |json: bool| {
        let mut cmd = provision_cmd(&home, &bin_dir);
        if json {
            cmd.arg("--json");
        }
        cmd.args(["doctor", "--db"]).arg(&db).output().unwrap()
    };
    let data: Value = serde_json::from_slice(&doctor(true).stdout).unwrap();
    let stranded = &data["provisioning"]["stranded"];
    assert_eq!(stranded.as_array().map(Vec::len), Some(1), "{data}");
    assert_eq!(stranded[0]["harness"], "codex", "{data}");
    assert_eq!(stranded[0]["read_by"], "cursor", "{data}");
    let before = String::from_utf8_lossy(&doctor(false).stdout).into_owned();

    provision_cmd(&home, &bin_dir)
        .args(["provision", "deny", "harbor"])
        .assert()
        .success();
    assert!(!home.join(".agents/skills/tide-tables").exists());
    assert!(!home.join(".claude/skills/tide-tables").exists());

    let data: Value = serde_json::from_slice(&doctor(true).stdout).unwrap();
    assert!(data["provisioning"]["stranded"].is_null(), "{data}");
    let after = String::from_utf8_lossy(&doctor(false).stdout).into_owned();
    assert_eq!(
        doctor_problems(&after) + 1,
        doctor_problems(&before),
        "{before}\n---\n{after}"
    );
}

// --- take and skip (0.37.0) ---------------------------------------------------

/// An optional skill beside harbor's tide-tables: the author marks it with
/// `metadata: { provision: optional }`.
fn write_storm_warnings(harbor_dir: &Path) {
    write(
        harbor_dir,
        "skills/storm-warnings/SKILL.md",
        "---\nname: storm-warnings\nmetadata:\n  provision: optional\n---\n\nWarns of storms.\n",
    );
}

/// The isolated home's global config file.
fn config_file(home: &Path) -> PathBuf {
    home.join("config/crystalline/config.yaml")
}

/// Run `provision` with `args` in the isolated home and return its stdout.
fn provision_ok(home: &Path, bin_dir: &Path, args: &[&str]) -> String {
    let out = provision_cmd(home, bin_dir)
        .arg("provision")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "provision {args:?} must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Write a global config registering harbor with `decision` (YAML lines
/// under `provision:`, already indented, or an empty string for none).
fn write_config(home: &Path, harbor_dir: &Path, decision: &str) {
    let path = config_file(home);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        format!(
            "domains:\n  harbor:\n    path: {}\n{decision}",
            harbor_dir.display()
        ),
    )
    .unwrap();
}

#[test]
fn skip_removes_one_skill_and_keeps_the_rest() {
    let (work, home, bin_dir, harbor_dir) = setup("skip-one");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    assert!(home.join(".claude/skills/tide-tables/SKILL.md").exists());

    let out = provision_ok(&home, &bin_dir, &["skip", "harbor", "skills/tide-tables"]);
    assert!(
        out.lines()
            .next()
            .unwrap()
            .starts_with("harbor: allowed, except skills/tide-tables"),
        "the decided line leads the report: {out}"
    );
    assert!(
        out.contains("Older Crystalline versions cannot read the choice"),
        "the older-versions notice is printed: {out}"
    );
    assert!(
        !home.join(".claude/skills/tide-tables").exists(),
        "the skipped skill is gone"
    );
    assert!(home.join(".claude/commands/charts/plot-route.md").exists());
    assert!(home.join(".claude/agents/quartermaster.md").exists());
    let yaml = std::fs::read_to_string(config_file(&home)).unwrap();
    assert!(
        yaml.contains("except:") && yaml.contains("- skills/tide-tables"),
        "{yaml}"
    );
}

#[test]
fn take_installs_an_optional_skill_that_allow_left_out() {
    let (work, home, bin_dir, harbor_dir) = setup("take-optional");
    write_storm_warnings(&harbor_dir);
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    assert!(
        !home.join(".claude/skills/storm-warnings").exists(),
        "allow leaves an optional skill out"
    );

    let out = provision_ok(
        &home,
        &bin_dir,
        &["take", "harbor", "skills/storm-warnings"],
    );
    assert!(
        out.contains("harbor: allowed, also skills/storm-warnings"),
        "{out}"
    );
    assert!(home.join(".claude/skills/storm-warnings/SKILL.md").exists());
    assert!(home.join(".claude/skills/tide-tables/SKILL.md").exists());

    // `allow` keeps what was taken.
    let out = provision_ok(&home, &bin_dir, &["allow", "harbor"]);
    assert!(
        out.contains("harbor: allowed, also skills/storm-warnings"),
        "{out}"
    );
    assert!(home.join(".claude/skills/storm-warnings/SKILL.md").exists());
}

#[test]
fn take_on_an_undecided_domain_installs_only_the_named_artifacts() {
    let (work, home, bin_dir, harbor_dir) = setup("take-undecided");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_harbor(&home, &bin_dir, &harbor_dir);

    let out = provision_ok(
        &home,
        &bin_dir,
        &[
            "take",
            "harbor",
            "skills/tide-tables",
            "agents/quartermaster",
        ],
    );
    assert!(
        out.contains("harbor: only agents/quartermaster, skills/tide-tables"),
        "{out}"
    );
    assert!(home.join(".claude/skills/tide-tables/SKILL.md").exists());
    assert!(home.join(".claude/agents/quartermaster.md").exists());
    assert!(!home.join(".claude/commands").exists());
    assert!(
        !read_log(&log).contains("mcp add-json"),
        "the mcp was not taken"
    );
    let data = status_json(&home, &bin_dir);
    let harbor = data["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["domain"] == "harbor")
        .unwrap();
    assert_eq!(harbor["decision"], "only", "{data}");
}

/// Collapse every run of spaces so a test reads a status line by its words.
fn words(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The one status line naming `key`, with its spaces collapsed.
fn status_words(out: &str, key: &str) -> String {
    let line = out
        .lines()
        .find(|l| l.contains(key))
        .unwrap_or_else(|| panic!("no line for {key}: {out}"));
    words(line)
}

#[test]
fn status_text_lists_each_artifact_on_or_off_with_optional_marks() {
    let (work, home, bin_dir, harbor_dir) = setup("status-artifacts");
    write_storm_warnings(&harbor_dir);
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);

    // Before any pick: the optional skill is off and says why.
    let out = provision_ok(&home, &bin_dir, &["status"]);
    assert_eq!(
        status_words(&out, "skills/storm-warnings"),
        "off skills/storm-warnings optional"
    );
    assert!(
        out.lines().any(|l| l == "  on   skills/tide-tables"),
        "{out}"
    );

    provision_ok(&home, &bin_dir, &["skip", "harbor", "agents/quartermaster"]);
    provision_ok(
        &home,
        &bin_dir,
        &["take", "harbor", "skills/storm-warnings"],
    );
    let out = provision_ok(&home, &bin_dir, &["status"]);
    assert!(out.contains("harbor: allowed, "), "{out}");
    assert_eq!(
        status_words(&out, "agents/quartermaster"),
        "off agents/quartermaster skipped"
    );
    assert_eq!(
        status_words(&out, "skills/storm-warnings"),
        "on skills/storm-warnings optional, taken"
    );
    assert_eq!(
        status_words(&out, "skills/tide-tables"),
        "on skills/tide-tables"
    );
    assert_eq!(status_words(&out, "mcps/lighthouse"), "on mcps/lighthouse");
    // The reason column lines up across the rows that have one.
    let col = |key: &str, word: &str| {
        out.lines()
            .find(|l| l.contains(key))
            .unwrap()
            .find(word)
            .unwrap()
    };
    assert_eq!(
        col("agents/quartermaster", "skipped"),
        col("skills/storm-warnings", "optional, taken")
    );

    // Under `only` an unlisted artifact reads "not taken".
    provision_ok(&home, &bin_dir, &["deny", "harbor"]);
    provision_ok(&home, &bin_dir, &["take", "harbor", "skills/tide-tables"]);
    let out = provision_ok(&home, &bin_dir, &["status"]);
    assert_eq!(
        status_words(&out, "skills/tide-tables"),
        "on skills/tide-tables"
    );
    assert_eq!(
        status_words(&out, "agents/quartermaster"),
        "off agents/quartermaster not taken"
    );
    assert_eq!(
        status_words(&out, "skills/storm-warnings"),
        "off skills/storm-warnings not taken"
    );
}

/// Write a provisioning receipt that records the given skills of `domain`
/// as installed into claude-code, as an earlier `apply` left them.
fn write_installed_skills(home: &Path, domain: &str, skills: &[&str]) {
    let files: serde_json::Map<String, Value> = skills
        .iter()
        .map(|name| {
            (
                format!("skills/{name}/SKILL.md"),
                serde_json::json!({"domain": domain, "sha256": "00"}),
            )
        })
        .collect();
    let path = home.join("state/crystalline/provisions.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        serde_json::to_string_pretty(&serde_json::json!({
            "format": 1,
            "harnesses": {"claude-code": {"files": files}},
        }))
        .unwrap(),
    )
    .unwrap();
}

/// With no daemon nothing reads the index, so a `skills/` name the folders
/// do not ship may be a skill engram and is not called stale, unless the
/// provisioning receipt shows it installed from the domain: only a folder
/// skill is ever installed.
#[test]
fn status_text_names_a_stale_name_with_the_command_to_drop_it() {
    let (work, home, bin_dir, harbor_dir) = setup("status-stale");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    write_config(
        &home,
        &harbor_dir,
        "    provision:\n      except:\n      - skills/old-charts\n      - skills\n      also:\n      - skills/gone-lookout\n      - skills/knot-tying\n",
    );
    write_installed_skills(&home, "harbor", &["old-charts", "gone-lookout"]);

    let out = provision_ok(&home, &bin_dir, &["status"]);
    assert!(
        out.contains(
            "  stale: skills/old-charts is in the decision, but harbor no longer ships it - run `crystalline provision take harbor skills/old-charts` to drop it."
        ),
        "an except name is dropped with take: {out}"
    );
    assert!(
        out.contains(
            "  stale: skills/gone-lookout is in the decision, but harbor no longer ships it - run `crystalline provision skip harbor skills/gone-lookout` to drop it."
        ),
        "an also name is dropped with skip: {out}"
    );
    assert!(!out.contains("stale: skills/knot-tying"), "{out}");
    assert!(
        out.contains("  malformed: skills is not an artifact name; edit `config.yaml` to fix it."),
        "{out}"
    );

    // The command the line names really does drop it.
    provision_ok(&home, &bin_dir, &["take", "harbor", "skills/old-charts"]);
    let out = provision_ok(&home, &bin_dir, &["status"]);
    assert!(!out.contains("skills/old-charts"), "{out}");
}

#[test]
fn skip_json_carries_the_decided_block() {
    let (work, home, bin_dir, harbor_dir) = setup("skip-json");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);

    let out = provision_cmd(&home, &bin_dir)
        .args([
            "--json",
            "provision",
            "skip",
            "harbor",
            "commands/charts/plot-route",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        data["decided"],
        json!({
            "domain": "harbor",
            "decision": "allowed",
            "selection": { "except": ["commands/charts/plot-route"], "also": [] }
        }),
        "{data}"
    );
    assert!(data["harnesses"].is_array(), "{data}");

    let out = provision_cmd(&home, &bin_dir)
        .args([
            "--json",
            "provision",
            "take",
            "harbor",
            "commands/charts/plot-route",
        ])
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        data["decided"],
        json!({ "domain": "harbor", "decision": "allowed", "selection": null }),
        "a pick that normalizes back to true has no selection: {data}"
    );
}

#[test]
fn prompt_skips_hashing_when_stamps_unchanged_with_a_skipped_artifact() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-skip-pick");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    write_config(
        &home,
        &harbor_dir,
        "    provision:\n      except:\n      - mcps/lighthouse\n      - skills/tide-tables\n",
    );
    provision_ok(&home, &bin_dir, &[]);
    bump_install_receipt_current(&home);
    assert!(!home.join(".claude/skills/tide-tables").exists());
    assert!(home.join(".claude/agents/quartermaster.md").exists());

    let receipt_path = home.join("state/crystalline/provisions.json");
    let receipt_before = std::fs::read(&receipt_path).unwrap();
    let target = home.join(".claude/agents/quartermaster.md");
    let mtime_before = std::fs::metadata(&target).unwrap().modified().unwrap();

    let (_, first) = prompt_output(&home, &bin_dir);
    let (_, second) = prompt_output(&home, &bin_dir);

    assert_eq!(
        std::fs::read(&receipt_path).unwrap(),
        receipt_before,
        "the receipt is never rewritten while a skipped artifact stays skipped"
    );
    assert_eq!(
        std::fs::metadata(&target).unwrap().modified().unwrap(),
        mtime_before
    );
    for notices in [&first, &second] {
        assert!(
            !notices.contains("Refreshed") && !notices.contains("MCP server changes"),
            "no session does any work: {notices}"
        );
    }
}

#[test]
fn prompt_reconciles_after_a_hand_edited_except_list() {
    let (work, home, bin_dir, harbor_dir) = setup("prompt-hand-edit");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);
    let target = home.join(".claude/skills/tide-tables/SKILL.md");
    assert!(target.exists());
    // A session with nothing to do leaves the skill alone.
    let _ = prompt_output(&home, &bin_dir);
    assert!(target.exists());

    // The person edits `config.yaml` by hand, with no command involved.
    write_config(
        &home,
        &harbor_dir,
        "    provision:\n      except:\n      - skills/tide-tables\n",
    );
    let (_, notices) = prompt_output(&home, &bin_dir);
    assert!(
        !home.join(".claude/skills/tide-tables").exists(),
        "the next session removes what the list now leaves out: {notices}"
    );
    assert!(home.join(".claude/agents/quartermaster.md").exists());
}

/// A real daemon answers `take` and `skip` over the control socket, and a
/// following `allow` keeps what was taken. No mcp is shipped, so the daemon
/// never runs a harness CLI.
#[test]
fn take_and_skip_go_through_a_running_daemon() {
    let mut env = crate::daemon_env::DaemonEnv::new("pick");
    let harbor_dir = env.dir.join("kb-harbor");
    write_manifest(&harbor_dir, "- skills: skills\n");
    write(
        &harbor_dir,
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\n---\n\nReads the harbor's tide tables.\n",
    );
    write_storm_warnings(&harbor_dir);
    write_install_receipt(&env.dir);
    let config = env.config_path();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!(
            "domains:\n  harbor:\n    path: {}\n    provision: true\nembeddings:\n  provider: openai-compatible\n  model: stub-model\n",
            harbor_dir.display()
        ),
    )
    .unwrap();
    env.serve();
    let claude = env.dir.join(".claude/skills");

    let (ok, out) = env.run(&["provision", "take", "harbor", "skills/storm-warnings"]);
    assert!(ok, "{out}");
    assert!(
        out.contains("harbor: allowed, also skills/storm-warnings"),
        "{out}"
    );
    assert!(claude.join("storm-warnings/SKILL.md").exists());
    assert!(claude.join("tide-tables/SKILL.md").exists());

    let (ok, out) = env.run(&["provision", "skip", "harbor", "skills/tide-tables"]);
    assert!(ok, "{out}");
    assert!(
        out.contains("harbor: allowed, except skills/tide-tables, also skills/storm-warnings"),
        "{out}"
    );
    assert!(!claude.join("tide-tables").exists());
    assert!(claude.join("storm-warnings/SKILL.md").exists());

    let (ok, out) = env.run(&["--json", "provision", "status"]);
    assert!(ok, "{out}");
    let data: Value = serde_json::from_str(&out).unwrap();
    let harbor = data["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["domain"] == "harbor")
        .unwrap();
    assert_eq!(
        harbor["selection"],
        json!({ "except": ["skills/tide-tables"], "also": ["skills/storm-warnings"] }),
        "{data}"
    );

    // A name the domain does not ship is refused, and the daemon wrote nothing.
    let before = std::fs::read(&config).unwrap();
    let (ok, _) = env.run(&["provision", "skip", "harbor", "skills/nope"]);
    assert!(!ok, "an unknown name is refused");
    assert_eq!(std::fs::read(&config).unwrap(), before);

    env.shutdown();
}

/// With no daemon, a take that names a skill engram is checked against the
/// index: the folder listing alone does not ship it, so the command asks a
/// standalone engine, and a name that is neither is refused naming the
/// skill engram among what harbor ships.
#[test]
fn the_fallback_takes_a_skill_engram_the_index_knows() {
    let (work, home, bin_dir, harbor_dir) = setup("take-engram");
    write(
        &harbor_dir,
        "agent-skills/knot-tying.md",
        "---\ntype: skill\ntitle: Knot tying\npermalink: agent-skills/knot-tying\ntags:\n- harbor\nstatus: stable\nrecorded_at: 2026-12-01\nname: knot-tying\ndescription: Ties the harbor's knots.\nversion: 1.0.0\nmetadata:\n  provision: optional\n---\n\nTie the knot.\n",
    );
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    provision_cmd(&home, &bin_dir)
        .args(["domain", "add", "harbor"])
        .arg(&harbor_dir)
        .assert()
        .success();

    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "take", "harbor", "skills/knot-tyng"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("does not ship `skills/knot-tyng`"), "{err}");
    assert!(err.contains("`skills/knot-tying`"), "{err}");

    provision_ok(&home, &bin_dir, &["take", "harbor", "skills/knot-tying"]);
    let yaml = std::fs::read_to_string(config_file(&home)).unwrap();
    assert!(yaml.contains("- skills/knot-tying"), "{yaml}");
}

/// When the index cannot be asked (here: its path is a folder, so it does
/// not open), a misspelt skill name is still refused with what the folders
/// ship, not with an index error.
#[test]
fn a_misspelt_skill_is_refused_by_name_when_the_index_cannot_be_asked() {
    let (work, home, bin_dir, harbor_dir) = setup("take-no-index");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    register_harbor(&home, &bin_dir, &harbor_dir);
    let index = home.join("state/crystalline/index.db");
    let _ = std::fs::remove_file(&index);
    std::fs::create_dir_all(&index).unwrap();

    let out = provision_cmd(&home, &bin_dir)
        .args(["provision", "take", "harbor", "skills/tide-tabels"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("does not ship `skills/tide-tabels`"), "{err}");
    assert!(err.contains("`skills/tide-tables`"), "{err}");
    assert!(
        err.contains("The index could not be opened (")
            && err.contains("so only the skills in the domain's folders were checked."),
        "the answer says the index was not asked: {err}"
    );
}

/// `prompt system --harness <id>` with a running daemon: the first session
/// seeds the seen list silently, a skill that appears later in an allowed
/// domain is named once on stderr, an optional one nobody took is never
/// named, and stdout (what the agent reads) never carries the notice.
#[test]
fn a_new_skill_is_named_once_at_session_start_through_a_running_daemon() {
    let mut env = crate::daemon_env::DaemonEnv::new("seen");
    let harbor_dir = env.dir.join("kb-harbor");
    write_manifest(&harbor_dir, "- skills: skills\n");
    let skill = |name: &str, mark: &str| {
        write(
            &harbor_dir,
            &format!("skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: The {name} skill.\n{mark}---\n\nUse it.\n"),
        );
    };
    skill("tide-tables", "");
    write_install_receipt(&env.dir);
    let config = env.config_path();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!(
            "domains:\n  harbor:\n    path: {}\n    provision: true\nembeddings:\n  provider: openai-compatible\n  model: stub-model\n",
            harbor_dir.display()
        ),
    )
    .unwrap();
    env.serve();
    let prompt = || {
        let mut cmd = crate::common::crystalline_std();
        env.apply(&mut cmd);
        let out = cmd
            .args(["prompt", "system", "--harness", "claude-code"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy_owned(out.stderr);
        assert!(out.status.success(), "{stderr}");
        (String::from_utf8_lossy_owned(out.stdout), stderr)
    };
    let seen_path = env.state_dir().join("skills-seen.json");

    // A prompt that fails after the routing is built (an unknown domain
    // filter) records nothing, so no notice is lost to it.
    let mut cmd = crate::common::crystalline_std();
    env.apply(&mut cmd);
    let failed = cmd
        .args([
            "prompt",
            "system",
            "--harness",
            "claude-code",
            "--domain",
            "nope",
        ])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(!seen_path.exists(), "a failed prompt records nothing");

    let (_, first) = prompt();
    assert!(
        !first.contains("New skill"),
        "the first session seeds silently: {first}"
    );
    let seen: Value = serde_json::from_slice(&std::fs::read(&seen_path).unwrap()).unwrap();
    assert_eq!(
        seen["harnesses"]["claude-code"],
        json!({ "domains": ["harbor"], "skills": ["harbor/tide-tables"] }),
        "{seen}"
    );

    skill("knot-tying", "");
    skill("storm-charts", "metadata:\n  provision: optional\n");
    let (out, second) = prompt();
    let named: Vec<&str> = second.lines().filter(|l| l.contains("New skill")).collect();
    assert_eq!(named, ["New skill `knot-tying` in `harbor`."], "{second}");
    assert!(!out.contains("New skill"), "never on stdout: {out}");

    let (_, third) = prompt();
    assert!(!third.contains("New skill"), "said once: {third}");

    // Taking the optional skill later raises no notice: it was seen.
    let (ok, out) = env.run(&["provision", "take", "harbor", "skills/storm-charts"]);
    assert!(ok, "{out}");
    let (_, fourth) = prompt();
    assert!(!fourth.contains("New skill"), "{fourth}");

    // A domain added and allowed brings its skills in silently: the person
    // knows what they just added. A skill that appears in it later is new.
    let team_dir = env.dir.join("kb-team");
    write_manifest(&team_dir, "- skills: skills\n");
    let team_skill = |name: &str| {
        write(
            &team_dir,
            &format!("skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: The {name} skill.\n---\n\nUse it.\n"),
        );
    };
    team_skill("release-checks");
    team_skill("deploy");
    let (ok, out) = env.run(&["domain", "add", "team", team_dir.to_str().unwrap()]);
    assert!(ok, "{out}");
    let (ok, out) = env.run(&["provision", "allow", "team"]);
    assert!(ok, "{out}");
    let (_, fifth) = prompt();
    assert!(
        !fifth.contains("New skill"),
        "a new domain is seeded silently: {fifth}"
    );
    team_skill("rollback");
    let (_, sixth) = prompt();
    let named: Vec<&str> = sixth.lines().filter(|l| l.contains("New skill")).collect();
    assert_eq!(named, ["New skill `rollback` in `team`."], "{sixth}");

    env.shutdown();
}

/// A daemon that takes the connection and never answers (hung) holds no
/// session start up: the new-skill notice asks it passively, waits a
/// bounded time, says nothing, records nothing and never starts a daemon
/// of its own.
#[test]
fn a_hung_daemon_never_holds_up_the_new_skill_notice_and_none_is_started() {
    // A short base, so the socket path stays inside the platform limit. The
    // folder goes with the guard, also when an assertion fails.
    let guard = tempfile::Builder::new()
        .prefix("cqp-hung-")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = guard.path().to_path_buf();
    let home = dir.join("home");
    let bin_dir = dir.join("bin");
    let harbor_dir = dir.join("kb-harbor");
    write_install_receipt(&home);
    write_harbor(&harbor_dir);
    write_shim(&bin_dir, "claude", &dir.join("claude.log"));
    register_and_allow(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);

    let state = home.join("state/crystalline");
    std::fs::create_dir_all(&state).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(state.join("service.sock")).unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            // Taken, never answered.
            held.push(stream);
        }
    });

    // Its own bound, far below the runner's: a regression that waits on the
    // hung daemon has the child killed and fails here with a message
    // instead of hanging.
    let bound = std::time::Duration::from_secs(15);
    let start = std::time::Instant::now();
    let out = provision_cmd(&home, &bin_dir)
        .args(["prompt", "system", "--harness", "claude-code"])
        .timeout(bound)
        .output()
        .unwrap();
    let elapsed = start.elapsed();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        elapsed < bound,
        "prompt system still waited on a hung daemon after {bound:?}: {stderr}"
    );
    assert!(out.status.success(), "{stderr}");
    assert!(!stderr.contains("New skill"), "{stderr}");
    assert!(
        !state.join("skills-seen.json").exists(),
        "nothing is recorded without an answer"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(6),
        "a hung daemon must not make the person wait: {elapsed:?}"
    );
    assert!(
        !state.join("service.json").exists(),
        "no daemon was started"
    );
    let started = crate::common::processes_under(&dir).expect("the process scan runs");
    assert!(started.is_empty(), "no daemon was started: {started:?}");
}

// --- a domain that allows by default (`provisioning: allow`) ------------------

/// The whole way on a person's machine: registering the domain and starting
/// sessions installs the files and says so once, no session start runs the
/// harness CLI, and the MCP server is registered by an explicit
/// `crystalline provision` alone.
#[test]
fn a_domain_default_registers_its_mcp_server_only_with_an_explicit_run() {
    let (work, home, bin_dir, harbor_dir) = setup("default");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    let manifest = harbor_dir.join("MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        text.replacen("title: harbor\n", "title: harbor\nprovisioning: allow\n", 1),
    )
    .unwrap();
    register_harbor(&home, &bin_dir, &harbor_dir);
    bump_install_receipt_current(&home);
    assert!(!home.join(".claude/agents/quartermaster.md").exists());

    let (_, first) = prompt_output(&home, &bin_dir);
    assert!(home.join(".claude/skills/tide-tables/SKILL.md").exists());
    assert!(home.join(".claude/commands/charts/plot-route.md").exists());
    assert!(home.join(".claude/agents/quartermaster.md").exists());
    assert_eq!(read_log(&log), "", "a session start registers no server");
    assert!(
        first.contains("The `harbor` domain allows what it ships for everybody"),
        "{first}"
    );
    assert!(first.contains("`mcps/lighthouse`"), "{first}");
    assert!(first.contains("MCP server changes are waiting"), "{first}");
    assert!(!first.contains("has no decision yet"), "{first}");
    let (_, second) = prompt_output(&home, &bin_dir);
    assert!(!second.contains("allows what it ships"), "{second}");
    assert_eq!(read_log(&log), "");

    let status = provision_ok(&home, &bin_dir, &["status"]);
    assert!(
        status.contains("harbor: allowed by the domain, "),
        "{status}"
    );
    let harbor = status_json(&home, &bin_dir)["domains"][0].clone();
    assert_eq!(harbor["decision"], "default", "{harbor}");
    assert_eq!(harbor["selection"], Value::Null, "{harbor}");

    provision_ok(&home, &bin_dir, &[]);
    let calls = read_log(&log);
    assert!(calls.contains("mcp add-json"), "{calls}");
    assert!(calls.contains("lighthouse"), "{calls}");
    let config = std::fs::read_to_string(config_file(&home)).unwrap();
    assert!(!config.contains("provision"), "never stored: {config}");

    provision_ok(&home, &bin_dir, &["deny", "harbor"]);
    assert!(!home.join(".claude/skills/tide-tables/SKILL.md").exists());
    assert!(read_log(&log).contains("mcp remove"), "{}", read_log(&log));
}

/// The `release-checks` skill of two domains: `eng` ships a `SKILL.md` alone
/// and `ops` one with a script. Returns the two domain folders.
fn write_clash(root: &Path) -> (PathBuf, PathBuf) {
    let (eng, ops) = (root.join("kb-eng"), root.join("kb-ops"));
    for (dir, who) in [(&eng, "eng"), (&ops, "ops")] {
        write_manifest(dir, "- skills: skills\n");
        write(
            dir,
            "skills/release-checks/SKILL.md",
            &format!(
                "---\nname: release-checks\ndescription: Checks of {who}.\n---\n\nFrom {who}.\n"
            ),
        );
    }
    write(
        &ops,
        "skills/release-checks/scripts/run.sh",
        "#!/bin/sh\necho ops\n",
    );
    (eng, ops)
}

/// Every file below `dir`, by its path, sorted.
fn tree(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(path.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

const BOTH_PREFIXED: [&str; 3] = [
    "eng-release-checks/SKILL.md",
    "ops-release-checks/SKILL.md",
    "ops-release-checks/scripts/run.sh",
];

/// Two domains ship one skill name: two whole folders, the plain name again
/// after a deny, two folders again after an allow. No daemon runs, so every
/// command here works in this process.
#[test]
fn a_skill_name_two_domains_ship_is_copied_once_per_domain() {
    let work = tempfile::tempdir().unwrap();
    let (home, bin_dir) = (work.path().join("home"), work.path().join("bin"));
    write_install_receipt(&home);
    bump_install_receipt_current(&home);
    let (eng, ops) = write_clash(work.path());
    for (name, dir) in [("eng", &eng), ("ops", &ops)] {
        provision_cmd(&home, &bin_dir)
            .args(["domain", "add", name])
            .arg(dir)
            .arg("--no-sync")
            .assert()
            .success();
    }
    let skills = home.join(".claude/skills");

    let out = provision_ok(&home, &bin_dir, &["allow", "eng"]);
    assert!(!out.contains("each ship a skill"), "{out}");
    assert_eq!(tree(&skills), ["release-checks/SKILL.md"]);

    let out = provision_ok(&home, &bin_dir, &["allow", "ops"]);
    assert!(
        out.contains("The domains `eng` and `ops` each ship a skill named `release-checks`."),
        "{out}"
    );
    assert_eq!(tree(&skills), BOTH_PREFIXED);
    let copy = std::fs::read_to_string(skills.join("ops-release-checks/SKILL.md")).unwrap();
    assert!(copy.contains("name: ops-release-checks\n"), "{copy}");
    assert!(copy.contains("From ops."), "{copy}");

    let status = provision_ok(&home, &bin_dir, &["status"]);
    assert!(status.contains("release-checks"), "{status}");
    assert!(!status.contains("eng-release-checks"), "{status}");

    provision_ok(&home, &bin_dir, &["deny", "ops"]);
    assert_eq!(tree(&skills), ["release-checks/SKILL.md"]);
    let copy = std::fs::read_to_string(skills.join("release-checks/SKILL.md")).unwrap();
    assert!(copy.contains("name: release-checks\n"), "{copy}");
    assert!(copy.contains("From eng."), "{copy}");

    provision_ok(&home, &bin_dir, &["allow", "ops"]);
    assert_eq!(tree(&skills), BOTH_PREFIXED);

    let before = read_receipt(&home);
    let (_, notices) = prompt_output(&home, &bin_dir);
    assert!(!notices.contains("installed"), "nothing to do: {notices}");
    assert_eq!(read_receipt(&home), before);
    assert_eq!(tree(&skills), BOTH_PREFIXED);
}

/// The folder 0.38.1 mixed is repaired by the first session start: the
/// receipt and the files here are what that version left.
#[test]
fn the_first_session_start_repairs_a_skill_folder_0_38_1_mixed() {
    let work = tempfile::tempdir().unwrap();
    let (home, bin_dir) = (work.path().join("home"), work.path().join("bin"));
    write_install_receipt(&home);
    bump_install_receipt_current(&home);
    let (eng, ops) = write_clash(work.path());
    write(
        &home,
        "config/crystalline/config.yaml",
        &format!(
            "domains:\n  eng:\n    path: {}\n    provision: true\n  ops:\n    path: {}\n    provision: true\n",
            eng.display(),
            ops.display()
        ),
    );
    let skills = home.join(".claude/skills");
    let (md, run) = (
        "skills/release-checks/SKILL.md",
        "skills/release-checks/scripts/run.sh",
    );
    let mut sources = json!({});
    let mut files = json!({});
    for (domain, dir, keys) in [("eng", &eng, vec![md]), ("ops", &ops, vec![md, run])] {
        sources[domain] = json!({ "files": {} });
        for key in keys {
            use std::os::unix::fs::MetadataExt;
            let bytes = std::fs::read(dir.join(key)).unwrap();
            let sha = crystalline_core::provision::sha256_hex(&bytes);
            let meta = std::fs::metadata(dir.join(key)).unwrap();
            sources[domain]["files"][key] =
                json!({ "mtime": meta.mtime(), "size": meta.len(), "sha256": sha });
            if files.get(key).is_none() {
                let copy = home.join(".claude").join(key);
                std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
                std::fs::write(copy, &bytes).unwrap();
                files[key] = json!({ "domain": domain, "sha256": sha });
            }
        }
    }
    write(
        &home,
        "state/crystalline/provisions.json",
        &json!({
            "format": 1,
            "sources": sources,
            "harnesses": { "claude-code": { "files": files, "mcps": {} } },
        })
        .to_string(),
    );
    assert_eq!(
        tree(&skills),
        ["release-checks/SKILL.md", "release-checks/scripts/run.sh"],
        "one folder with files of two domains"
    );

    let (_, notices) = prompt_output(&home, &bin_dir);
    assert!(notices.contains("each ship a skill named"), "{notices}");
    assert_eq!(tree(&skills), BOTH_PREFIXED);
    let (_, notices) = prompt_output(&home, &bin_dir);
    assert!(!notices.contains("each ship a skill named"), "{notices}");
    assert_eq!(tree(&skills), BOTH_PREFIXED);
}

/// Through a running daemon, with a skill engram in `eng` and a skill folder
/// in `ops`: the same two folders, by `allow`, after a deny and at a session
/// start, and they stay when the daemon is gone.
#[test]
fn a_skill_engram_and_a_folder_of_one_name_are_told_apart_through_a_daemon() {
    let mut env = crate::daemon_env::DaemonEnv::new("clash");
    let (eng, ops) = write_clash(&env.dir);
    std::fs::remove_dir_all(eng.join("skills")).unwrap();
    write_manifest(&eng, "");
    write(
        &eng,
        "agent-skills/release-checks.md",
        "---\ntype: skill\ntitle: Release checks\npermalink: agent-skills/release-checks\ntags:\n- eng\nstatus: stable\nrecorded_at: 2026-12-01\nname: release-checks\ndescription: Checks of eng.\nversion: 1.0.0\n---\n\nFrom eng.\n",
    );
    write_install_receipt(&env.dir);
    bump_install_receipt_current(&env.dir);
    let config = env.config_path();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!(
            "domains:\n  eng:\n    path: {}\n  ops:\n    path: {}\nembeddings:\n  provider: openai-compatible\n  model: stub-model\n",
            eng.display(),
            ops.display()
        ),
    )
    .unwrap();
    let (ok, out) = env.run(&["sync"]);
    assert!(ok, "{out}");
    env.serve();
    let skills = env.dir.join(".claude/skills");

    let (ok, out) = env.run(&["provision", "allow", "eng"]);
    assert!(ok, "{out}");
    assert_eq!(tree(&skills), ["release-checks/SKILL.md"], "{out}");
    let (ok, out) = env.run(&["provision", "allow", "ops"]);
    assert!(ok, "{out}");
    assert!(
        out.contains("The domains `eng` and `ops` each ship a skill named `release-checks`."),
        "{out}"
    );
    assert_eq!(tree(&skills), BOTH_PREFIXED);

    let (ok, out) = env.run(&["provision", "deny", "ops"]);
    assert!(ok, "{out}");
    assert_eq!(tree(&skills), ["release-checks/SKILL.md"], "{out}");
    let copy = std::fs::read_to_string(skills.join("release-checks/SKILL.md")).unwrap();
    assert!(copy.contains("name: release-checks\n"), "{copy}");
    assert!(copy.contains("From eng."), "{copy}");

    // The decision comes in through the file, so the session start does it.
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("provision: false", "provision: true")).unwrap();
    for start in 1..=2 {
        let (ok, out) = env.run(&["prompt", "system", "--harness", "claude-code"]);
        assert!(ok, "{out}");
        assert_eq!(tree(&skills), BOTH_PREFIXED, "start {start}");
    }

    env.shutdown();
    let (ok, out) = env.run(&["prompt", "system", "--harness", "claude-code"]);
    assert!(ok, "{out}");
    assert_eq!(tree(&skills), BOTH_PREFIXED, "without a daemon");
}

// --- settings kept in a database (issue 280) ---------------------------------

/// A machine whose settings are in a database, faked without one: the daemon
/// serves the whole configuration, and the hook reads a `config.yaml` that
/// names a Postgres nobody can reach and knows less. `team` is allowed in
/// both, `harbor` is there without its decision and `cove` is missing.
struct DatabaseSettings {
    env: crate::daemon_env::DaemonEnv,
    hook_config: PathBuf,
}

impl DatabaseSettings {
    fn new(tag: &str) -> DatabaseSettings {
        let env = crate::daemon_env::DaemonEnv::new(tag);
        let mut whole = String::from("domains:\n");
        let mut file = String::from("domains:\n");
        for (domain, skill, decided) in [
            ("team", "release-checks", true),
            ("harbor", "tide-tables", false),
            ("cove", "knot-tying", false),
        ] {
            let dir = env.dir.join(format!("kb-{domain}"));
            write_manifest(
                &dir,
                "- skills: skills\n- commands: commands\n- agents: agents\n",
            );
            write(&dir, &format!("commands/{domain}-go.md"), "Go.\n");
            write(
                &dir,
                &format!("agents/{domain}-mate.md"),
                "---\nname: mate\ndescription: Helps.\n---\n\nHelp.\n",
            );
            write(
                &dir,
                &format!("skills/{skill}/SKILL.md"),
                &format!("---\nname: {skill}\ndescription: The {skill} skill.\n---\n\nUse it.\n"),
            );
            let entry = format!("  {domain}:\n    path: {}\n", dir.display());
            whole.push_str(&format!("{entry}    provision: true\n"));
            if decided {
                file.push_str(&format!("{entry}    provision: true\n"));
            } else if domain == "harbor" {
                file.push_str(&entry);
            }
        }
        whole.push_str("embeddings:\n  provider: openai-compatible\n  model: stub-model\n");
        file.push_str(
            "database:\n  backend: postgres\n  url: postgres://nobody@127.0.0.1:1/none\n",
        );
        let config = env.config_path();
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, whole).unwrap();
        let hook_config = env.dir.join("base.yaml");
        std::fs::write(&hook_config, file).unwrap();
        bump_install_receipt_current(&env.dir);
        DatabaseSettings { env, hook_config }
    }

    fn installed(&self, skill: &str) -> bool {
        self.env
            .dir
            .join(".claude/skills")
            .join(skill)
            .join("SKILL.md")
            .exists()
    }

    fn all_installed(&self) -> bool {
        ["release-checks", "tide-tables", "knot-tying"]
            .iter()
            .all(|skill| self.installed(skill))
    }

    /// The commands and agents of all three domains, which no skill delivery
    /// moves.
    fn commands_and_agents_stay(&self) -> bool {
        ["team", "harbor", "cove"].iter().all(|domain| {
            let claude = self.env.dir.join(".claude");
            claude.join(format!("commands/{domain}-go.md")).is_file()
                && claude.join(format!("agents/{domain}-mate.md")).is_file()
        })
    }

    fn ok(&self, args: &[&str]) {
        let (ok, out) = self.env.run(args);
        assert!(ok, "{args:?}: {out}");
    }

    /// One session start; its stdout and stderr.
    fn session_start(&self) -> (String, String) {
        let mut cmd = Command::from_std(crate::common::crystalline_std());
        let mut std_cmd = crate::common::crystalline_std();
        self.env.apply(&mut std_cmd);
        for (name, value) in std_cmd.get_envs() {
            match value {
                Some(value) => cmd.env(name, value),
                None => cmd.env_remove(name),
            };
        }
        let out = cmd
            .env("CRYSTALLINE_CONFIG", &self.hook_config)
            .args(["prompt", "system", "--harness", "claude-code"])
            .write_stdin(r#"{"hook_event_name":"SessionStart","source":"startup","session_id":"00000000-0000-4000-8000-000000000001","cwd":"."}"#)
            .timeout(std::time::Duration::from_secs(15))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy_owned(out.stderr);
        assert!(out.status.success(), "{stderr}");
        (String::from_utf8_lossy_owned(out.stdout), stderr)
    }
}

/// Session start works with the daemon's configuration: it keeps what a
/// decision in the database installed, brings it back when an older version
/// removed it, and still removes what a deny, a removed domain or a MANIFEST
/// without the skill takes away.
#[test]
fn session_start_reconciles_with_the_settings_in_the_database() {
    let mut m = DatabaseSettings::new("dbset");
    m.env.serve();
    m.ok(&["provision"]);
    assert!(m.all_installed());

    let (block, notices) = m.session_start();
    // No skill list was ever asked for over MCP, so the delivery is on files
    // and explains no removal.
    assert_ne!(claude_delivery(&m.env.dir), "mcp");
    assert!(m.all_installed(), "{notices}");
    assert!(m.commands_and_agents_stay(), "{notices}");
    assert!(!notices.contains("Refreshed"), "{notices}");
    assert!(!notices.contains("provision allow"), "{notices}");
    assert!(
        block.contains("cove"),
        "a domain only the database has: {block}"
    );

    // What the bug left behind: the files and their rows are gone.
    for skill in ["tide-tables", "knot-tying"] {
        std::fs::remove_dir_all(m.env.dir.join(".claude/skills").join(skill)).unwrap();
    }
    let receipt_path = m.env.state_dir().join("provisions.json");
    let mut receipt: Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    for domain in ["harbor", "cove"] {
        receipt["sources"].as_object_mut().unwrap().remove(domain);
        receipt["harnesses"]["claude-code"]["files"]
            .as_object_mut()
            .unwrap()
            .retain(|_, row| row["domain"] != domain);
    }
    std::fs::write(&receipt_path, receipt.to_string()).unwrap();
    let (_, notices) = m.session_start();
    assert!(m.all_installed(), "they come back: {notices}");

    // A MANIFEST that no longer ships the skill.
    std::fs::remove_dir_all(m.env.dir.join("kb-harbor/skills/tide-tables")).unwrap();
    m.session_start();
    assert!(!m.installed("tide-tables"));
    assert!(m.installed("knot-tying") && m.installed("release-checks"));

    // A domain that was removed.
    m.ok(&["domain", "remove", "cove", "--yes"]);
    m.session_start();
    assert!(!m.installed("knot-tying"));

    m.ok(&["provision", "deny", "team"]);
    m.session_start();
    assert!(!m.installed("release-checks"));
}

/// With no daemon to ask, or one that does not answer, session start leaves
/// everything as it is and says nothing about it.
#[test]
fn session_start_changes_nothing_when_the_settings_in_the_database_are_out_of_reach() {
    let mut m = DatabaseSettings::new("dbout");
    m.env.serve();
    m.ok(&["provision"]);
    m.env.shutdown();
    assert!(m.all_installed());
    // The built-in skills' delivery is a setting in the database too.
    let installs = m.env.state_dir().join("installs.json");
    let before = (
        std::fs::read(&installs).unwrap(),
        std::fs::read(m.env.state_dir().join("provisions.json")).unwrap(),
    );
    let unchanged = |notices: &str| {
        assert!(m.all_installed(), "{notices}");
        assert_eq!(notices, "", "nothing is said");
        assert_eq!(before.0, std::fs::read(&installs).unwrap());
        assert_eq!(
            before.1,
            std::fs::read(m.env.state_dir().join("provisions.json")).unwrap()
        );
    };
    unchanged(&m.session_start().1);

    // A daemon that takes the connection and never answers.
    let listener =
        std::os::unix::net::UnixListener::bind(m.env.state_dir().join("service.sock")).unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            held.push(stream);
        }
    });
    let start = std::time::Instant::now();
    let (_, notices) = m.session_start();
    let elapsed = start.elapsed();
    unchanged(&notices);
    assert!(
        elapsed < std::time::Duration::from_secs(6),
        "a hook stays fast: {elapsed:?}"
    );
}

/// A harness that reads its skills over MCP loses the skill files at session
/// start on purpose, also when the decisions are in the database. Its commands
/// and agents stay, and no domain is said to wait for a decision.
#[test]
fn a_move_to_mcp_with_the_settings_in_the_database_takes_the_skill_files_alone() {
    let mut m = DatabaseSettings::new("dbmcp");
    m.env.serve();
    m.ok(&["provision"]);
    assert!(m.all_installed() && m.commands_and_agents_stay());
    record_claude_list(&m.env.dir, 300);

    let (_, notices) = m.session_start();
    assert_eq!(claude_delivery(&m.env.dir), "mcp", "{notices}");
    for skill in ["release-checks", "tide-tables", "knot-tying"] {
        assert!(!m.installed(skill), "{skill}: {notices}");
    }
    assert!(m.commands_and_agents_stay(), "{notices}");
    assert!(!notices.contains("no decision yet"), "{notices}");
}

/// Something at the daemon's socket that gives each ctl command the reply
/// `answer` has for it, and holds the connection without a word when it has
/// none.
fn listen_as_daemon(m: &DatabaseSettings, answer: impl Fn(&str) -> Option<Value> + Send + 'static) {
    use std::io::{BufRead, BufReader, Write};
    let listener =
        std::os::unix::net::UnixListener::bind(m.env.state_dir().join("service.sock")).unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            // The mode line, then the command.
            let request = lines.nth(1).and_then(Result::ok).unwrap_or_default();
            let request: Value = serde_json::from_str(&request).unwrap_or_default();
            if let Some(reply) = answer(request["cmd"].as_str().unwrap_or_default()) {
                let _ = writeln!(stream, "{reply}");
            } else {
                held.push(stream);
            }
        }
    });
}

/// The artifacts are installed and the daemon that knew every decision is
/// gone. The hook's file names no database, as when only the service has the
/// variables of one.
fn installed_with_a_file_that_names_no_database(tag: &str) -> DatabaseSettings {
    let mut m = DatabaseSettings::new(tag);
    m.env.serve();
    m.ok(&["provision"]);
    m.env.shutdown();
    let file = std::fs::read_to_string(&m.hook_config).unwrap();
    let (file, _) = file.split_once("database:").unwrap();
    std::fs::write(&m.hook_config, file).unwrap();
    m
}

/// A session start beside a daemon that listens but answers `reply`: the
/// configuration is not known, so nothing changes and nothing is said.
fn session_start_beside(tag: &str, reply: Option<Value>) {
    let m = installed_with_a_file_that_names_no_database(tag);
    listen_as_daemon(&m, move |_| reply.clone());
    let (_, notices) = m.session_start();
    assert!(m.all_installed(), "{notices}");
    assert!(m.commands_and_agents_stay(), "{notices}");
    assert_eq!(notices, "", "nothing is said");
}

#[test]
fn session_start_changes_nothing_beside_a_silent_daemon() {
    session_start_beside("dbsilent", None);
}

#[test]
fn session_start_changes_nothing_beside_a_daemon_that_refuses() {
    session_start_beside(
        "dbrefuse",
        Some(json!({ "v": 1, "ok": false, "error": "this daemon is a standby" })),
    );
}

#[test]
fn session_start_changes_nothing_beside_a_daemon_that_does_not_name_its_settings_place() {
    let config = crystalline_core::config::GlobalConfig::default();
    session_start_beside(
        "dbolder",
        Some(json!({ "v": 1, "ok": true, "data": { "config": config, "env_domains": [] } })),
    );
}

/// A daemon takes its lock before it listens, and an autostarted one waits
/// for the database in between: the lock alone says somebody is there.
#[test]
fn session_start_changes_nothing_while_a_daemon_starts() {
    let m = installed_with_a_file_that_names_no_database("dbstarting");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(m.env.state_dir().join("service.lock"))
        .unwrap();
    fs4::FileExt::try_lock(&lock).expect("the test holds the service lock");
    let (_, notices) = m.session_start();
    drop(lock);
    assert!(m.all_installed(), "{notices}");
    assert!(m.commands_and_agents_stay(), "{notices}");
    assert_eq!(notices, "", "nothing is said");
}

/// With nobody listening and a file that names no database, the file is the
/// configuration, as ever.
#[test]
fn session_start_goes_by_the_file_when_no_daemon_listens() {
    let m = installed_with_a_file_that_names_no_database("dbnobody");
    let (_, notices) = m.session_start();
    assert!(notices.contains("no decision yet"), "{notices}");
    assert!(m.installed("release-checks") && !m.installed("tide-tables"));
}

/// A virtual domain's routing lines come from the daemon too, and one that
/// stalls on that question must not hold the hook until the harness kills it.
#[test]
fn session_start_does_not_wait_for_the_routing_of_a_virtual_domain() {
    let m = installed_with_a_file_that_names_no_database("dbvirtual");
    let mut config = crystalline_core::config::GlobalConfig::default();
    config.domains.insert(
        "notes".to_string(),
        serde_json::from_value(json!({ "kind": "virtual" })).unwrap(),
    );
    listen_as_daemon(&m, move |cmd| {
        let data = match cmd {
            "routing_config" => json!({
                "config": config, "env_domains": [], "in_database": true
            }),
            "holder" => json!({
                "pid": std::process::id(), "version": env!("CARGO_PKG_VERSION")
            }),
            "routing_bullets" => return None,
            _ => return Some(json!({ "v": 1, "ok": false, "error": "not here" })),
        };
        Some(json!({ "v": 1, "ok": true, "data": data }))
    });
    let start = std::time::Instant::now();
    let (block, _) = m.session_start();
    let elapsed = start.elapsed();
    assert!(block.contains("notes"), "{block}");
    assert!(
        elapsed < std::time::Duration::from_secs(8),
        "a hook stays fast: {elapsed:?}"
    );
}
